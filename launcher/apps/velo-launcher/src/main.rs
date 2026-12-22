#![cfg_attr(windows, windows_subsystem = "windows")]
mod gui;
#[cfg(windows)]
mod window;
use anyhow::{Context, Result, bail, ensure};
use std::fmt;
use std::fmt::Formatter;
use std::{env, fs, path::Path, process::ExitCode};
use velo_launcher::art;
use velo_launcher::frontier;
use velo_launcher::updater;
use velo_launcher::updater::WinHttpClient;
use velo_launcher::{
    atomic, clean, discover, large_pages, launch, nv_heap, pagefile, report, steam_shortcut, store,
};
use velo_settings::{Map, conflicts::*, legacy, pacing::*, store::Ini};
#[derive(Debug)]
struct GameStart;
impl fmt::Display for GameStart {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("Failed to launch the game process")
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Gui,
    HardwareJson,
    Play {
        hardware: Option<String>,
        profile: Option<String>,
        force_v3: bool,
    },
    SelfTest,
    SteamTest(String),
    ReportTest(String),
    Report,
    AddSteam {
        steam: String,
        account: String,
    },
    GuiSmoke(String),
    Inventory,
    CheckUpdate {
        json: bool,
        channel: Option<String>,
    },
    GrantLargePages {
        sid: String,
    },
    FixPagefile,
}

fn parse_cli_args(arguments: &[&str]) -> Result<CliAction> {
    if arguments.is_empty() {
        return Ok(CliAction::Gui);
    }
    match arguments {
        ["--hardware-json"] => return Ok(CliAction::HardwareJson),
        ["--self-test", "--fixture", "v0.6.0", "--no-spawn"] | ["--self-test"] => {
            return Ok(CliAction::SelfTest);
        }
        ["--steam-test", folder] => return Ok(CliAction::SteamTest((*folder).into())),
        ["--report-test", folder] => return Ok(CliAction::ReportTest((*folder).into())),
        ["--report"] => return Ok(CliAction::Report),
        ["--add-steam", steam, account] => {
            return Ok(CliAction::AddSteam {
                steam: (*steam).into(),
                account: (*account).into(),
            });
        }
        ["--gui-smoke", folder] => return Ok(CliAction::GuiSmoke((*folder).into())),
        ["--inventory"] => return Ok(CliAction::Inventory),
        ["--grant-large-pages", sid] => {
            ensure!(
                large_pages::is_valid_sid(sid),
                "invalid Windows SID for --grant-large-pages"
            );
            return Ok(CliAction::GrantLargePages { sid: (*sid).into() });
        }
        [pagefile::CLI_FLAG] => return Ok(CliAction::FixPagefile),
        _ => {}
    }

    if arguments.first() == Some(&"--check-update") {
        let mut json = false;
        let mut channel = None;
        let mut index = 1;
        while index < arguments.len() {
            match arguments[index] {
                "--json" => {
                    json = true;
                    index += 1;
                }
                "--channel" => {
                    let value = arguments
                        .get(index + 1)
                        .context("expected channel (auto|stable|experimental) after --channel")?;
                    channel = Some((*value).to_string());
                    index += 2;
                }
                another => {
                    bail!(
                        "unexpected argument '{another}' after --check-update; expected [--json] [--channel auto|stable|experimental]"
                    );
                }
            }
        }
        return Ok(CliAction::CheckUpdate { json, channel });
    }

    // Flexible --play parser supporting:
    //   --play
    //   --play --profile "PS5 Pro"
    //   --profile "Series S" --play --force-v3
    //   --play --hardware <json> [--force-v3]
    let mut play = false;
    let mut hardware = None;
    let mut profile = None;
    let mut force_v3 = false;
    let mut i = 0;
    while i < arguments.len() {
        match arguments[i] {
            "--play" => {
                play = true;
                i += 1;
            }
            "--force-v3" => {
                force_v3 = true;
                i += 1;
            }
            "--hardware" => {
                let value = arguments
                    .get(i + 1)
                    .context("expected JSON value after --hardware")?;
                hardware = Some((*value).to_string());
                i += 2;
            }
            "--profile" => {
                let value = arguments
                    .get(i + 1)
                    .context("expected profile name after --profile")?;
                profile = Some((*value).to_string());
                i += 2;
            }
            another => {
                bail!(
                    "unexpected argument '{another}'; expected --play [--profile NAME] [--force-v3], --inventory, --report, --add-steam ROOT ACCOUNT, --self-test, --steam-test DIR, or --report-test DIR"
                );
            }
        }
    }
    if play || force_v3 || profile.is_some() {
        ensure!(play, "--profile / --force-v3 requires --play");
        return Ok(CliAction::Play {
            hardware,
            profile,
            force_v3,
        });
    }
    bail!(
        "expected --play [--profile NAME] [--force-v3], --inventory, --report, --add-steam ROOT ACCOUNT, --self-test, --steam-test DIR, or --report-test DIR"
    )
}

fn self_test() -> Result<()> {
    frontier::matrix()?;
    let load_result = legacy::load()?;
    ensure!(
        load_result.index.files["bin/velo.exe"] == legacy::V06_V3
            && load_result.index.files["bin/velo-znver5.exe"] == legacy::V06_ZEN
    );
    ensure!(legacy::identify(legacy::V06, "velo.exe", "fork").is_none());
    ensure!(
        legacy::check_engine_version("v0.8.0").native_series() == Some((0, 8))
            && legacy::load_for("v1.0.0").is_ok()
            && legacy::load_for("v0.8.0").is_ok()
            && legacy::load_for("v0.7.0").is_ok()
            && legacy::load_for("v0.9.0").is_err()
    );
    let mut this_values = Values::from([
        ("frame_generator".into(), "skodar".into()),
        ("streamline".into(), "on".into()),
    ]);
    let initial = this_values.clone();
    let solve_result = solve(
        &load_result.catalog,
        &load_result.rules,
        &this_values,
        &Map::new(),
        &Default::default(),
    )?;
    solve_result.apply(&mut this_values, false)?;
    ensure!(this_values["streamline"] == "off");
    solve_result.apply(&mut this_values, true)?;
    ensure!(this_values == initial);
    let limit = resolve_cap(
        CapRequest::Auto,
        Some(Display {
            num: 144,
            den: 1,
            vrr_confirmed_or_assumed: true,
        }),
        Some(2),
        Policy::default(),
    )
    .context("cap")?;
    ensure!(limit.interval_us == 14468);
    let scratch = tempfile::tempdir()?;
    let folder = scratch.path();
    let file_path = folder.join("options.ini");
    let raw_value = b"\xef\xbb\xbf; note\r\nframe_cap=auto\r\nvsync=off\r\n";
    atomic(&file_path, raw_value)?;
    let edits = store::archive_legacy(folder)?;
    store::apply(folder, &edits)?;
    ensure!(
        store::archive_legacy(folder)?.is_empty()
            && Ini::decode(&fs::read(&file_path)?)?.values("").len() == 1
    );
    let open =
        || nv_heap::Record::observe(folder, "fixture", "0", "velo.exe", Some(1024), Some(512));
    open()?.decline(folder)?;
    for _ in 0..20 {
        ensure!(open()?.state == nv_heap::State::Declined)
    }
    let arguments = launch::args(
        &folder.join(&load_result.plan.title),
        "series-x",
        &Map::new(),
    )?;
    ensure!(arguments[0] == "run" && arguments[2] == "--execute");
    println!(
        "PASS v1.0.0 runtimes=1.0,0.8,0.7,0.6 semver=unlocked rules={} undo=ok cap144=14468us migration=ok decline=20 matrix=24 spawn=0",
        load_result.rules.rules.len()
    );
    Ok(())
}
fn report_test(root: &Path) -> Result<()> {
    ensure!(root.file_name().is_some_and(|value| value == "fake-root"));
    let logs = root.join("logs");
    clean(&logs)?;
    fs::create_dir_all(&logs)?;
    let join_result = logs.join("play.log");
    if !join_result.try_exists()? {
        atomic(
            &join_result,
            b"fg_boot base=69 path=C:\\Users\\PRIVACY_CANARY\\Game\nexit 0x887A0006\n",
        )?
    }
    let hw = discover::hardware();
    let file_path = report::build(report::ReportPlan {
        include_save: false,
        version: "",
        root,
        canaries: &["PRIVACY_CANARY"],
        hardware: Some(&hw),
    })?;
    let url = report::issue_url("v0.7.0", 0x887a0006)?;
    ensure!(url.len() <= 1800);
    println!(
        "PASS report file={} bytes={} privacy=ok url_bytes={}",
        file_path.file_name().unwrap().to_string_lossy(),
        file_path.metadata()?.len(),
        url.len()
    );
    Ok(())
}
fn run() -> Result<()> {
    let executable = env::current_exe()?;
    let root = executable.parent().context("launcher path")?;
    let owned: Vec<_> = env::args().skip(1).collect();
    let refs: Vec<_> = owned.iter().map(String::as_str).collect();
    #[cfg(windows)]
    if let ["--finish-update", pid] = refs.as_slice() {
        let result = updater::finish_after_exit(root, pid.parse()?);
        if let Err(error) = &result {
            launch::log_failure(root, &format!("Update failed: {error:#}"))?;
        }
        return result;
    }
    let action = parse_cli_args(&refs)?;
    if !matches!(
        action,
        CliAction::GrantLargePages { .. } | CliAction::FixPagefile
    ) && updater::resume_update(root)?
    {
        return Ok(());
    }
    match action {
        CliAction::HardwareJson => {
            println!("{}", serde_json::to_string(&discover::hardware())?);
            Ok(())
        }
        CliAction::Play {
            hardware,
            profile,
            force_v3,
        } => std::process::exit(launch::play_with_options(
            root,
            hardware.as_deref(),
            profile.as_deref(),
            force_v3,
        )?),
        CliAction::SelfTest => self_test(),
        CliAction::SteamTest(folder) => {
            let identifier = steam_shortcut::fixture(&std::path::absolute(folder)?)?;
            println!(
                "PASS steam appid={identifier} options=--play entries=1 slots=5 idempotent=ok"
            );
            Ok(())
        }
        CliAction::ReportTest(folder) => report_test(&std::path::absolute(folder)?),
        CliAction::Report => {
            let runtime = report::runtime_canaries(root, &discover::steam_roots());
            let hw = discover::hardware();
            let build_result = report::build(report::ReportPlan {
                include_save: false,
                version: "",
                root,
                canaries: &runtime.iter().map(String::as_str).collect::<Vec<_>>(),
                hardware: Some(&hw),
            })?;
            println!("{}", build_result.display());
            Ok(())
        }
        CliAction::AddSteam { steam, account } => {
            let launcher = velo_launcher::current_launcher_exe(root);
            ensure!(
                launcher.is_file(),
                "place the Windows launcher beside this tool"
            );
            let game_folder =
                discover::game(root, &discover::steam_roots(), &discover::xbox_roots())
                    .and_then(|value| value.parent().map(Path::to_path_buf));
            let state_art = velo_launcher::state_dir().ok().map(|item| item.join("art"));
            let art = art::search_dirs(root, game_folder.as_deref(), state_art.as_deref());
            let steam = std::path::absolute(steam)?;
            let identifier = steam_shortcut::apply(steam_shortcut::Install {
                steam: &steam,
                account: account.parse()?,
                exe: &launcher,
                art: &art,
                proton: cfg!(target_os = "linux"),
            })?;
            println!("Added {identifier}");
            Ok(())
        }
        CliAction::GuiSmoke(folder) => gui::smoke::run(root, &std::path::absolute(folder)?),
        CliAction::Gui => {
            #[cfg(windows)]
            {
                window::run(root)
            }
            #[cfg(not(windows))]
            {
                self_test()
            }
        }
        CliAction::Inventory => {
            match discover::discover(root) {
                discover::Inventory::Verified(verified) => {
                    println!("Verified {} ({})", verified.version, verified.cpu_variant)
                }
                discover::Inventory::ReadOnly(reason) => println!("Read only: {reason}"),
            };
            println!("{}", serde_json::to_string(&discover::hardware())?);
            Ok(())
        }
        CliAction::CheckUpdate { json, channel } => {
            let output = updater::run_cli_check(root, channel.as_deref(), &WinHttpClient)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&output)?);
            } else {
                match output.status.as_str() {
                    "update_available" => {
                        println!(
                            "Update available: {} -> {} (channel={}, source={}, url={})",
                            output.installed_version,
                            output.latest_tag.as_deref().unwrap_or("unknown"),
                            output.channel,
                            output.source.as_deref().unwrap_or("unknown"),
                            output.release_url.as_deref().unwrap_or(""),
                        );
                    }
                    "up_to_date" => {
                        println!(
                            "Up to date ({}) [channel={}]",
                            output.installed_version, output.channel
                        );
                    }
                    _ => {
                        println!(
                            "Update check skipped ({}) [channel={}]: {}",
                            output.installed_version,
                            output.channel,
                            output.detail.as_deref().unwrap_or(""),
                        );
                    }
                }
            }
            Ok(())
        }
        CliAction::GrantLargePages { sid } => {
            match large_pages::apply_elevated_grant_exit_code(&sid) {
                0 => Ok(()),
                code => std::process::exit(code as i32),
            }
        }
        CliAction::FixPagefile => match pagefile::apply_elevated_exit_code() {
            0 => Ok(()),
            code => std::process::exit(code as i32),
        },
    }
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            if env::args_os().nth(1).is_none_or(|value| value == "--play") {
                let notice = if env::args_os().nth(1).is_some() || error.is::<GameStart>() {
                    format!(
                        "Could not start the game.\n\n{error:#}\n\nSee logs/play.log.err for details."
                    )
                } else {
                    format!("Could not open Velo Launcher.\n\n{error:#}")
                };
                if let Ok(file_path) = env::current_exe()
                    && let Some(root) = file_path.parent()
                {
                    let _ = launch::log_failure(root, &notice);
                }
                #[cfg(windows)]
                if env::var_os("VELO_LAUNCHER_PARENT").is_none() {
                    use windows::{
                        Win32::UI::WindowsAndMessaging::*,
                        core::{HSTRING, w},
                    };
                    unsafe {
                        let _ = MessageBoxW(
                            None,
                            &HSTRING::from(notice),
                            w!("Velo Launcher"),
                            MB_OK | MB_ICONERROR,
                        );
                    }
                }
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn parses_play_profile_and_force_v3() -> Result<()> {
        assert_eq!(
            parse_cli_args(&["--play", "--profile", "PS5 Pro"])?,
            CliAction::Play {
                hardware: None,
                profile: Some("PS5 Pro".into()),
                force_v3: false,
            }
        );
        assert_eq!(
            parse_cli_args(&["--profile", "Series S", "--play", "--force-v3"])?,
            CliAction::Play {
                hardware: None,
                profile: Some("Series S".into()),
                force_v3: true,
            }
        );
        assert_eq!(
            parse_cli_args(&["--play", "--hardware", "{}", "--force-v3"])?,
            CliAction::Play {
                hardware: Some("{}".into()),
                profile: None,
                force_v3: true,
            }
        );
        assert!(parse_cli_args(&["--profile", "PS5 Pro"]).is_err());
        Ok(())
    }

    #[test]
    fn parses_check_update_cli_flags() -> Result<()> {
        assert_eq!(
            parse_cli_args(&["--check-update"])?,
            CliAction::CheckUpdate {
                json: false,
                channel: None,
            }
        );
        assert_eq!(
            parse_cli_args(&["--check-update", "--json"])?,
            CliAction::CheckUpdate {
                json: true,
                channel: None,
            }
        );
        assert_eq!(
            parse_cli_args(&["--check-update", "--channel", "experimental", "--json"])?,
            CliAction::CheckUpdate {
                json: true,
                channel: Some("experimental".into()),
            }
        );
        assert!(parse_cli_args(&["--check-update", "--channel"]).is_err());
        assert!(parse_cli_args(&["--check-update", "--bogus"]).is_err());
        Ok(())
    }

    #[test]
    fn parses_the_fix_pagefile_worker_flag_only_without_arguments() -> Result<()> {
        assert_eq!(pagefile::CLI_FLAG, "--fix-pagefile");
        assert_eq!(parse_cli_args(&["--fix-pagefile"])?, CliAction::FixPagefile);
        assert!(parse_cli_args(&["--fix-pagefile", "D:"]).is_err());
        assert!(parse_cli_args(&["--fix-pagefile", "16384", "32768"]).is_err());
        Ok(())
    }

    #[test]
    fn parses_and_validates_grant_large_pages_cli_flags() -> Result<()> {
        let sid = "S-1-5-21-3623811015-3361044348-30300820-1001";
        assert_eq!(
            parse_cli_args(&["--grant-large-pages", sid])?,
            CliAction::GrantLargePages { sid: sid.into() }
        );
        assert!(parse_cli_args(&["--grant-large-pages", "S-1-5-21;evil"]).is_err());
        assert!(
            parse_cli_args(&["--grant-large-pages", sid, "--backup-dir", r"C:\tmp\lp"]).is_err()
        );
        Ok(())
    }
}
