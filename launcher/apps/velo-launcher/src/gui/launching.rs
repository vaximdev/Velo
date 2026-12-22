use anyhow::Result;
use std::process::Child;
use std::{fs, path::Path, time::Instant};
use velo_launcher::{
    launch::PrewarmProgress,
    preflight::{self, CrashAction, CrashDiagnosis},
};

pub(crate) trait GameProcess {
    fn try_wait(&mut self) -> Result<Option<i32>>;
    fn kill(&mut self) -> Result<()>;
}

impl GameProcess for Child {
    fn try_wait(&mut self) -> Result<Option<i32>> {
        Ok(Child::try_wait(self)?.map(|item| item.code().unwrap_or(1)))
    }
    fn kill(&mut self) -> Result<()> {
        Ok(Child::kill(self)?)
    }
}

pub(crate) struct Launch {
    pub process: Box<dyn GameProcess>,
    pub started: i64,
    pub progress: Option<PrewarmProgress>,
    pub next_read: Instant,
    pub hidden: bool,
    pub canceled: bool,
}

impl Launch {
    pub fn new(process: Box<dyn GameProcess>, started: i64) -> Self {
        Self {
            process,
            started,
            progress: None,
            next_read: Instant::now(),
            hidden: false,
            canceled: false,
        }
    }
    pub fn fraction(&self) -> Option<f32> {
        self.progress
            .as_ref()
            .filter(|this_progress| this_progress.total > 0)
            .map(|this_progress| {
                (this_progress.done as f32 / this_progress.total as f32).clamp(0., 1.)
            })
    }
    pub fn phase(&self) -> String {
        match self
            .progress
            .as_ref()
            .map(|this_progress| this_progress.phase.as_str())
        {
            None | Some("") => "Starting the game".into(),
            Some("window_ready") => "Game window open".into(),
            Some(another) => {
                let data_words = another.replace(['_', '-'], " ");
                let mut chars = data_words.chars();
                chars
                    .next()
                    .map(|char| char.to_uppercase().chain(chars).collect())
                    .unwrap_or_default()
            }
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    Success,
    Canceled,
    Crash(CrashDiagnosis),
    Failed(String),
}

pub(crate) fn outcome(root: &Path, code: i32, started: i64, canceled: bool) -> Outcome {
    if code == 0 {
        return Outcome::Success;
    }
    if canceled {
        return Outcome::Canceled;
    }
    let session = fs::read(root.join("logs/session.json"))
        .ok()
        .and_then(|value| serde_json::from_slice::<serde_json::Value>(&value).ok());
    let game_exited = session.as_ref().is_some_and(|this_session| {
        this_session["start"]
            .as_i64()
            .is_some_and(|this_i64| this_i64 >= started - 2)
            && this_session["exit_code"].as_i64() == Some(code as i64)
            && !this_session["spawn_failed"].as_bool().unwrap_or(false)
    });
    if game_exited {
        return Outcome::Crash(preflight::decode_crash(code, root));
    }
    let reason = fs::read_to_string(root.join("logs/play.log.err"))
        .ok()
        .and_then(|log| {
            log.lines()
                .rev()
                .map(str::trim)
                .find(|item| !item.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| format!("The launcher exited with code {code}"));
    Outcome::Failed(reason)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Fix {
    CleanLaunch,
    Heap,
    Skip(Vec<String>),
    V3,
    ClearCache,
    Restore,
    Report,
    Dismiss,
}

impl Fix {
    pub fn label(&self) -> &'static str {
        match self {
            Fix::CleanLaunch => "Relaunch Without Mods",
            Fix::Heap => "Fix NVIDIA Shader Heap",
            Fix::Skip(_) => "Skip Faulting Shader(s)",
            Fix::V3 => "Switch to x86-64-v3",
            Fix::ClearCache => "Clear Shader Cache",
            Fix::Restore => "Restore Last Working Settings",
            Fix::Report => "Create Bug Report Zip",
            Fix::Dismiss => "Dismiss",
        }
    }
    pub fn recommended(&self, diagnostics: &CrashDiagnosis) -> bool {
        diagnostics.actions.iter().any(|a| {
            matches!(
                (a, self),
                (CrashAction::CleanLaunchMods, Fix::CleanLaunch)
                    | (CrashAction::FixNvidiaHeap, Fix::Heap)
                    | (CrashAction::SkipFaultingShaders(_), Fix::Skip(_))
                    | (CrashAction::SwitchToV3Cpu, Fix::V3)
                    | (CrashAction::ClearShaderCache, Fix::ClearCache)
                    | (CrashAction::RestoreLastSettings, Fix::Restore)
                    | (CrashAction::CreateBugReport, Fix::Report)
            )
        })
    }
}

pub(crate) fn fixes(diagnostics: &CrashDiagnosis, nvidia: bool) -> Vec<Fix> {
    let mut output = vec![];
    if diagnostics.mods_active {
        output.push(Fix::CleanLaunch);
    }
    if nvidia {
        output.push(Fix::Heap);
    }
    if !diagnostics.faulting_pipelines.is_empty() {
        output.push(Fix::Skip(diagnostics.faulting_pipelines.clone()));
    }
    output.extend([
        Fix::V3,
        Fix::ClearCache,
        Fix::Restore,
        Fix::Report,
        Fix::Dismiss,
    ]);
    output
}
