//! One-click Windows pagefile fix: a fixed-size paging file on the system drive, written to
//! `Session Manager\Memory Management\PagingFiles` by a self-elevated `--fix-pagefile` run.

use anyhow::Result;
use std::iter;

/// Command-line flag of the elevated worker.
pub const CLI_FLAG: &str = "--fix-pagefile";
/// Free space that must remain on the system drive beyond the largest pagefile size.
pub const FREE_SPACE_MARGIN_MIB: u64 = 8_192;
/// Exit code of the elevated worker when the system drive is too full (`ERROR_DISK_FULL`).
pub const EXIT_DISK_FULL: u32 = 112;

const SMALLEST_MIB: u64 = 16_384;
const LARGEST_MIB: u64 = 32_768;
const AUTOMATIC_DRIVE: char = '?';

/// Initial and maximum size of a paging file, in MiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagefileSize {
    pub initial_mib: u64,
    pub max_mib: u64,
}

/// A fixed-size paging file on one drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pagefile {
    pub drive: char,
    pub size: PagefileSize,
}

/// Why the fix was refused before touching the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LowDisk {
    pub drive: char,
    pub free_mib: u64,
    pub needed_mib: u64,
}

/// Result of the one-click fix as seen by the launcher window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixOutcome {
    /// The registry holds the new pagefile; Windows applies it on the next boot.
    Applied(Pagefile),
    /// The system drive is too full; nothing was changed.
    LowDisk(LowDisk),
    /// The user dismissed the UAC prompt; nothing was changed.
    Canceled,
}

/// Sizes the pagefile so RAM plus its initial size reaches 32 GB, never below 16 GB.
pub fn size_for(ram_mib: u64) -> PagefileSize {
    let initial_mib = LARGEST_MIB
        .saturating_sub(ram_mib)
        .clamp(SMALLEST_MIB, LARGEST_MIB);
    PagefileSize {
        initial_mib,
        max_mib: initial_mib.max(LARGEST_MIB),
    }
}

/// Plans the pagefile for `drive`, refusing when it would leave under 8 GB free.
pub fn plan(drive: char, ram_mib: u64, free_mib: u64) -> Result<Pagefile, LowDisk> {
    let size = size_for(ram_mib);
    let needed_mib = size.max_mib + FREE_SPACE_MARGIN_MIB;
    if free_mib < needed_mib {
        return Err(LowDisk {
            drive: drive.to_ascii_uppercase(),
            free_mib,
            needed_mib,
        });
    }
    Ok(Pagefile {
        drive: drive.to_ascii_uppercase(),
        size,
    })
}

/// Splits raw `REG_MULTI_SZ` data into its strings, stopping at the terminating empty string.
pub fn parse_multi_sz(raw_value: &[u16]) -> Vec<Vec<u16>> {
    raw_value
        .split(|&unit| unit == 0)
        .take_while(|record| !record.is_empty())
        .map(<[u16]>::to_vec)
        .collect()
}

/// Encodes strings as `REG_MULTI_SZ` data: each NUL-terminated, the list closed by one more NUL.
pub fn encode_multi_sz(entries: &[Vec<u16>]) -> Vec<u16> {
    let mut raw_value = Vec::new();
    for record in entries.iter().filter(|record| !record.is_empty()) {
        raw_value.extend_from_slice(record);
        raw_value.push(0);
    }
    if raw_value.is_empty() {
        raw_value.push(0);
    }
    raw_value.push(0);
    raw_value
}

fn entry_text(record: &[u16]) -> String {
    String::from_utf16_lossy(record)
}

fn entry_drive(record: &[u16]) -> Option<char> {
    let contents = entry_text(record);
    let file_path = contents.trim_start();
    let file_path = file_path.strip_prefix(r"\??\").unwrap_or(file_path);
    let mut chars = file_path.chars();
    let drive = chars.next()?;
    (chars.next() == Some(':')).then(|| drive.to_ascii_uppercase())
}

fn entry_for(pagefile: Pagefile) -> Vec<u16> {
    format!(
        r"{}:\pagefile.sys {} {}",
        pagefile.drive.to_ascii_uppercase(),
        pagefile.size.initial_mib,
        pagefile.size.max_mib
    )
    .encode_utf16()
    .collect()
}

/// Replaces every entry on the pagefile's drive, and the automatic `?:\pagefile.sys` entry, with
/// the fixed-size one. Entries for other drives are kept as they are.
pub fn merge_entries(existing: &[Vec<u16>], pagefile: Pagefile) -> Vec<Vec<u16>> {
    let drive = pagefile.drive.to_ascii_uppercase();
    let replaced =
        |entry: &[u16]| matches!(entry_drive(entry), Some(d) if d == drive || d == AUTOMATIC_DRIVE);
    iter::once(entry_for(pagefile))
        .chain(existing.iter().filter(|record| !replaced(record)).cloned())
        .collect()
}

/// Reads the fixed-size pagefile configured on `drive`, if the entries hold one.
pub fn configured(entries: &[Vec<u16>], drive: char) -> Option<Pagefile> {
    let drive = drive.to_ascii_uppercase();
    entries
        .iter()
        .filter(|record| entry_drive(record) == Some(drive))
        .find_map(|record| {
            let contents = entry_text(record);
            let mut fields = contents.trim().rsplitn(3, char::is_whitespace);
            let maximum_mib = fields.next()?.parse().ok()?;
            let initial_mib = fields.next()?.parse().ok()?;
            fields.next()?;
            (initial_mib > 0 && maximum_mib >= initial_mib).then_some(Pagefile {
                drive,
                size: PagefileSize {
                    initial_mib,
                    max_mib: maximum_mib,
                },
            })
        })
}

fn gigabytes(mib: u64) -> String {
    if mib % 1024 == 0 {
        (mib / 1024).to_string()
    } else {
        format!("{:.1}", mib as f64 / 1024.)
    }
}

impl Pagefile {
    /// The confirmation shown after the fix and while the reboot is pending.
    pub fn summary(&self) -> String {
        format!(
            "Pagefile set to {}-{} GB on {}: — reboot Windows once to apply",
            gigabytes(self.size.initial_mib),
            gigabytes(self.size.max_mib),
            self.drive
        )
    }
}

impl LowDisk {
    /// The refusal shown instead of changing anything.
    pub fn summary(&self) -> String {
        format!(
            "Pagefile not changed: {}: has {} GB free and the fix needs {} GB. Free up space, or set the pagefile yourself with Manual.",
            self.drive,
            gigabytes(self.free_mib),
            gigabytes(self.needed_mib)
        )
    }
}

/// Describes a nonzero exit code of the elevated worker.
pub fn format_exit_code(code: u32) -> String {
    match code {
        5 => "Access denied (Win32 error 5)".into(),
        EXIT_DISK_FULL => "Not enough free space on the system drive (Win32 error 112)".into(),
        another => format!("Win32 error {another} (0x{another:08X})"),
    }
}

/// The fixed-size pagefile the registry holds for the system drive, read without elevation.
pub fn planned_on_system_drive() -> Option<Pagefile> {
    #[cfg(windows)]
    {
        win::planned_on_system_drive()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Asks for elevation once and sets the system-drive pagefile. Refuses before the UAC prompt when
/// the drive is too full, and reports a dismissed prompt as [`FixOutcome::Canceled`].
#[cfg(windows)]
pub fn fix_for_this_pc() -> Result<FixOutcome> {
    win::fix_for_this_pc()
}

/// Elevated worker entry point of `velo-launcher.exe --fix-pagefile`. Returns `0` on success,
/// [`EXIT_DISK_FULL`] when it refused, or the Win32 error code of the failed call.
pub fn apply_elevated_exit_code() -> u32 {
    #[cfg(windows)]
    {
        win::apply_elevated_exit_code()
    }
    #[cfg(not(windows))]
    {
        50
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use crate::large_pages;
    use anyhow::{Context, bail, ensure};
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA, ERROR_SUCCESS, WIN32_ERROR},
            Storage::FileSystem::GetDiskFreeSpaceExW,
            System::{
                Registry::{
                    HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_MULTI_SZ,
                    REG_SAM_FLAGS, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
                    RegSetValueExW,
                },
                SystemInformation::{
                    GetSystemWindowsDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX,
                },
            },
        },
        core::{HSTRING, PCWSTR, w},
    };

    const MEMORY_MANAGEMENT: PCWSTR =
        w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management");
    const PAGING_FILES: PCWSTR = w!("PagingFiles");

    struct KeyGuard(HKEY);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn checked(status: WIN32_ERROR) -> Result<(), u32> {
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(status.0)
        }
    }

    fn win32_code(error: &windows::core::Error) -> u32 {
        match (error.code().0 as u32) & 0xFFFF {
            0 => ERROR_INVALID_DATA.0,
            code => code,
        }
    }

    fn system_drive() -> Result<char, u32> {
        let mut buffer = [0u16; 260];
        let length = unsafe { GetSystemWindowsDirectoryW(Some(&mut buffer)) } as usize;
        let drive = buffer[..length.min(buffer.len())]
            .first()
            .and_then(|&unit| char::from_u32(u32::from(unit)))
            .filter(char::is_ascii_alphabetic)
            .filter(|_| buffer.get(1) == Some(&u16::from(b':')));
        drive
            .map(|drive| drive.to_ascii_uppercase())
            .ok_or(ERROR_INVALID_DATA.0)
    }

    fn ram_mib() -> Result<u64, u32> {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        unsafe { GlobalMemoryStatusEx(&mut status) }.map_err(|error| win32_code(&error))?;
        Ok(status.ullTotalPhys >> 20)
    }

    fn free_mib(drive: char) -> Result<u64, u32> {
        let root = HSTRING::from(format!(r"{drive}:\"));
        let mut free = 0u64;
        unsafe { GetDiskFreeSpaceExW(&root, None, None, Some(&mut free)) }
            .map_err(|error| win32_code(&error))?;
        Ok(free >> 20)
    }

    fn survey() -> Result<Result<Pagefile, LowDisk>, u32> {
        let drive = system_drive()?;
        Ok(plan(drive, ram_mib()?, free_mib(drive)?))
    }

    fn open(access: REG_SAM_FLAGS) -> Result<KeyGuard, u32> {
        let mut lookup_key = HKEY::default();
        checked(unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                MEMORY_MANAGEMENT,
                Some(0),
                access,
                &mut lookup_key,
            )
        })?;
        Ok(KeyGuard(lookup_key))
    }

    fn read_entries(lookup_key: &KeyGuard) -> Result<Vec<Vec<u16>>, u32> {
        let mut category = REG_VALUE_TYPE::default();
        let mut raw_bytes = 0u32;
        let sized = unsafe {
            RegQueryValueExW(
                lookup_key.0,
                PAGING_FILES,
                None,
                Some(&mut category),
                None,
                Some(&mut raw_bytes),
            )
        };
        if sized == ERROR_FILE_NOT_FOUND {
            return Ok(Vec::new());
        }
        checked(sized)?;
        if category != REG_MULTI_SZ {
            return Err(ERROR_INVALID_DATA.0);
        }
        let mut raw_value = vec![0u16; (raw_bytes as usize).div_ceil(2)];
        let mut capacity = (raw_value.len() * 2) as u32;
        checked(unsafe {
            RegQueryValueExW(
                lookup_key.0,
                PAGING_FILES,
                None,
                Some(&mut category),
                Some(raw_value.as_mut_ptr().cast()),
                Some(&mut capacity),
            )
        })?;
        if category != REG_MULTI_SZ {
            return Err(ERROR_INVALID_DATA.0);
        }
        raw_value.truncate((capacity as usize) / 2);
        Ok(parse_multi_sz(&raw_value))
    }

    fn write_entries(lookup_key: &KeyGuard, entries: &[Vec<u16>]) -> Result<(), u32> {
        let raw_value = encode_multi_sz(entries);
        let raw_bytes: Vec<u8> = raw_value
            .iter()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        checked(unsafe {
            RegSetValueExW(
                lookup_key.0,
                PAGING_FILES,
                Some(0),
                REG_MULTI_SZ,
                Some(&raw_bytes),
            )
        })
    }

    fn apply() -> Result<(), u32> {
        let pagefile = survey()?.map_err(|_| EXIT_DISK_FULL)?;
        let lookup_key = open(KEY_QUERY_VALUE | KEY_SET_VALUE)?;
        let merged = merge_entries(&read_entries(&lookup_key)?, pagefile);
        write_entries(&lookup_key, &merged)
    }

    pub fn apply_elevated_exit_code() -> u32 {
        apply().err().unwrap_or(0)
    }

    pub fn planned_on_system_drive() -> Option<Pagefile> {
        let drive = system_drive().ok()?;
        let lookup_key = open(KEY_QUERY_VALUE).ok()?;
        configured(&read_entries(&lookup_key).ok()?, drive)
    }

    pub fn fix_for_this_pc() -> Result<FixOutcome> {
        let surveyed = survey()
            .map_err(|code| anyhow::anyhow!(format_exit_code(code)))
            .context("Could not read the system drive and memory size")?;
        let pagefile = match surveyed {
            Ok(pagefile) => pagefile,
            Err(low_disk) => return Ok(FixOutcome::LowDisk(low_disk)),
        };
        let Some(exit_code) = large_pages::run_self_elevated(
            CLI_FLAG,
            "Failed to start the elevated pagefile setup",
        )?
        else {
            return Ok(FixOutcome::Canceled);
        };
        if exit_code == EXIT_DISK_FULL {
            let free_mib = free_mib(pagefile.drive).unwrap_or_default();
            return Ok(FixOutcome::LowDisk(LowDisk {
                drive: pagefile.drive,
                free_mib,
                needed_mib: pagefile.size.max_mib + FREE_SPACE_MARGIN_MIB,
            }));
        }
        if exit_code != 0 {
            bail!(
                "Failed to set the Windows pagefile: {}",
                format_exit_code(exit_code)
            );
        }
        let retained = planned_on_system_drive();
        ensure!(
            retained == Some(pagefile),
            "Windows did not keep the new pagefile setting"
        );
        Ok(FixOutcome::Applied(pagefile))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(contents: &str) -> Vec<u16> {
        contents.encode_utf16().collect()
    }

    fn multi_sz(entries: &[&str]) -> Vec<u16> {
        let mut raw_value = Vec::new();
        for record in entries {
            raw_value.extend(record.encode_utf16());
            raw_value.push(0);
        }
        raw_value.push(0);
        raw_value
    }

    fn texts(entries: &[Vec<u16>]) -> Vec<String> {
        entries
            .iter()
            .map(|record| String::from_utf16(record).unwrap())
            .collect()
    }

    fn fixed(drive: char, initial_mib: u64, maximum_mib: u64) -> Pagefile {
        Pagefile {
            drive,
            size: PagefileSize {
                initial_mib,
                max_mib: maximum_mib,
            },
        }
    }

    #[test]
    fn size_tops_ram_up_to_32_gb_and_never_goes_below_16_gb() {
        for (ram_mib, initial_mib) in [
            (0, 32_768),
            (3_950, 28_818),
            (8_192, 24_576),
            (7_990, 24_778),
            (16_384, 16_384),
            (16_300, 16_468),
            (16_385, 16_384),
            (32_768, 16_384),
            (65_536, 16_384),
            (u64::MAX, 16_384),
        ] {
            assert_eq!(
                size_for(ram_mib),
                PagefileSize {
                    initial_mib,
                    max_mib: 32_768
                },
                "{ram_mib}"
            );
        }
        for ram_mib in (0..=70_000).step_by(37) {
            let size = size_for(ram_mib);
            assert!((16_384..=32_768).contains(&size.initial_mib), "{ram_mib}");
            assert_eq!(size.max_mib, 32_768, "{ram_mib}");
            assert!(
                ram_mib + size.initial_mib >= 32_768,
                "{ram_mib} MiB stays under a 32 GB commit limit"
            );
        }
    }

    #[test]
    fn plan_refuses_when_the_drive_would_keep_less_than_8_gb_free() {
        let needed_mib = 32_768 + 8_192;
        for free_mib in [0, 1, 20_000, 32_768, needed_mib - 1] {
            assert_eq!(
                plan('c', 16_384, free_mib),
                Err(LowDisk {
                    drive: 'C',
                    free_mib,
                    needed_mib
                }),
                "{free_mib}"
            );
        }
        for free_mib in [needed_mib, needed_mib + 1, 500_000] {
            assert_eq!(
                plan('c', 16_384, free_mib),
                Ok(fixed('C', 16_384, 32_768)),
                "{free_mib}"
            );
        }
        assert_eq!(plan('D', 8_192, needed_mib), Ok(fixed('D', 24_576, 32_768)));
        assert_eq!(
            LowDisk {
                drive: 'C',
                free_mib: 21_504,
                needed_mib
            }
            .summary(),
            "Pagefile not changed: C: has 21 GB free and the fix needs 40 GB. Free up space, or set the pagefile yourself with Manual."
        );
    }

    #[test]
    fn multi_sz_parsing_stops_at_the_terminator_and_tolerates_malformed_data() {
        assert_eq!(parse_multi_sz(&[]), Vec::<Vec<u16>>::new());
        assert_eq!(parse_multi_sz(&[0]), Vec::<Vec<u16>>::new());
        assert_eq!(parse_multi_sz(&[0, 0]), Vec::<Vec<u16>>::new());
        assert_eq!(
            texts(&parse_multi_sz(&multi_sz(&[r"?:\pagefile.sys"]))),
            [r"?:\pagefile.sys"]
        );
        assert_eq!(
            texts(&parse_multi_sz(&multi_sz(&[
                r"C:\pagefile.sys 0 0",
                r"D:\pagefile.sys 4096 8192"
            ]))),
            [r"C:\pagefile.sys 0 0", r"D:\pagefile.sys 4096 8192"]
        );
        assert_eq!(
            texts(&parse_multi_sz(&wide(r"C:\pagefile.sys 1024 2048"))),
            [r"C:\pagefile.sys 1024 2048"],
            "no terminator at all"
        );
        let mut single_nul = wide(r"C:\pagefile.sys 1024 2048");
        single_nul.push(0);
        assert_eq!(
            texts(&parse_multi_sz(&single_nul)),
            [r"C:\pagefile.sys 1024 2048"]
        );
        let mut trailing_garbage = multi_sz(&[r"C:\pagefile.sys 0 0"]);
        trailing_garbage.extend(wide("left over"));
        assert_eq!(
            texts(&parse_multi_sz(&trailing_garbage)),
            [r"C:\pagefile.sys 0 0"]
        );
    }

    #[test]
    fn multi_sz_encoding_is_double_nul_terminated_and_round_trips() {
        assert_eq!(encode_multi_sz(&[]), [0, 0]);
        assert_eq!(encode_multi_sz(&[Vec::new()]), [0, 0]);
        let single = encode_multi_sz(&[wide(r"C:\pagefile.sys 16384 32768")]);
        assert_eq!(single, multi_sz(&[r"C:\pagefile.sys 16384 32768"]));
        assert_eq!(single[single.len() - 2..], [0, 0]);
        assert_eq!(single.iter().filter(|&&unit| unit == 0).count(), 2);

        let entries = vec![
            wide(r"C:\pagefile.sys 16384 32768"),
            wide(r"D:\Swap Files\pagefile.sys 0 0"),
            wide("E:\\p\u{00e4}ge.sys 512 1024"),
        ];
        let raw_value = encode_multi_sz(&entries);
        assert_eq!(raw_value[raw_value.len() - 2..], [0, 0]);
        assert_eq!(raw_value.iter().filter(|&&unit| unit == 0).count(), 4);
        assert_eq!(parse_multi_sz(&raw_value), entries);
    }

    #[test]
    fn merge_replaces_the_system_drive_and_automatic_entries_and_keeps_other_drives() {
        let ours = fixed('C', 16_384, 32_768);
        let merged = |existing: &[&str]| {
            let existing: Vec<Vec<u16>> = existing.iter().map(|record| wide(record)).collect();
            texts(&merge_entries(&existing, ours))
        };
        let expected = r"C:\pagefile.sys 16384 32768";
        assert_eq!(merged(&[]), [expected]);
        assert_eq!(merged(&[r"?:\pagefile.sys"]), [expected]);
        assert_eq!(merged(&[r"C:\pagefile.sys 0 0"]), [expected]);
        assert_eq!(merged(&[r"c:\pagefile.sys 0 0"]), [expected]);
        assert_eq!(merged(&[r"C:\pagefile.sys 2048 4096"]), [expected]);
        assert_eq!(merged(&[r"\??\C:\pagefile.sys"]), [expected]);
        assert_eq!(merged(&[r"C:\Custom Dir\page.sys 512 512"]), [expected]);
        assert_eq!(
            merged(&[
                r"C:\pagefile.sys 0 0",
                r"c:\pagefile.sys 1 2",
                r"?:\pagefile.sys"
            ]),
            [expected]
        );
        assert_eq!(
            merged(&[
                r"D:\pagefile.sys 4096 8192",
                r"C:\pagefile.sys 0 0",
                r"e:\Swap Files\pagefile.sys 0 0"
            ]),
            [
                expected,
                r"D:\pagefile.sys 4096 8192",
                r"e:\Swap Files\pagefile.sys 0 0"
            ]
        );
        assert_eq!(
            merged(&[r"D:\pagefile.sys 4096 8192", "not a path"]),
            [expected, r"D:\pagefile.sys 4096 8192", "not a path"]
        );

        let on_d = texts(&merge_entries(
            &[wide(r"C:\pagefile.sys 0 0"), wide(r"d:\pagefile.sys 0 0")],
            fixed('d', 24_576, 32_768),
        ));
        assert_eq!(
            on_d,
            [r"D:\pagefile.sys 24576 32768", r"C:\pagefile.sys 0 0"]
        );
    }

    #[test]
    fn merged_entries_survive_a_registry_round_trip_byte_for_byte() {
        let odd = vec![
            0x0044, 0x003a, 0x005c, 0xd800, 0x0020, 0x0031, 0x0020, 0x0032,
        ];
        let existing = vec![wide(r"?:\pagefile.sys"), odd.clone()];
        let merged = merge_entries(&existing, fixed('C', 16_384, 32_768));
        assert_eq!(merged, [wide(r"C:\pagefile.sys 16384 32768"), odd]);
        assert_eq!(parse_multi_sz(&encode_multi_sz(&merged)), merged);
    }

    #[test]
    fn configured_reads_only_a_fixed_size_entry_on_the_asked_drive() {
        let read = |existing: &[&str], drive| {
            let existing: Vec<Vec<u16>> = existing.iter().map(|record| wide(record)).collect();
            configured(&existing, drive)
        };
        assert_eq!(read(&[], 'C'), None);
        assert_eq!(read(&[r"?:\pagefile.sys"], 'C'), None);
        assert_eq!(read(&[r"C:\pagefile.sys"], 'C'), None);
        assert_eq!(read(&[r"C:\pagefile.sys 0 0"], 'C'), None);
        assert_eq!(read(&[r"C:\pagefile.sys 4096 2048"], 'C'), None);
        assert_eq!(read(&[r"D:\pagefile.sys 16384 32768"], 'C'), None);
        assert_eq!(
            read(&[r"c:\pagefile.sys 16384 32768"], 'C'),
            Some(fixed('C', 16_384, 32_768))
        );
        assert_eq!(
            read(
                &[
                    r"D:\pagefile.sys 1 2",
                    r"C:\Swap Files\pagefile.sys 24576 32768"
                ],
                'c'
            ),
            Some(fixed('C', 24_576, 32_768))
        );
        let ours = fixed('C', 16_468, 32_768);
        assert_eq!(
            configured(&merge_entries(&[wide(r"?:\pagefile.sys")], ours), 'C'),
            Some(ours)
        );
    }

    #[test]
    fn summaries_name_the_sizes_the_drive_and_the_reboot() {
        assert_eq!(
            fixed('C', 16_384, 32_768).summary(),
            "Pagefile set to 16-32 GB on C: — reboot Windows once to apply"
        );
        assert_eq!(
            fixed('D', 24_778, 32_768).summary(),
            "Pagefile set to 24.2-32 GB on D: — reboot Windows once to apply"
        );
        assert_eq!(format_exit_code(5), "Access denied (Win32 error 5)");
        assert_eq!(
            format_exit_code(EXIT_DISK_FULL),
            "Not enough free space on the system drive (Win32 error 112)"
        );
        assert_eq!(format_exit_code(1314), "Win32 error 1314 (0x00000522)");
    }

    #[cfg(not(windows))]
    #[test]
    fn the_elevated_worker_is_unsupported_off_windows_and_plans_nothing() {
        assert_eq!(apply_elevated_exit_code(), 50);
        assert_eq!(planned_on_system_drive(), None);
    }
}
