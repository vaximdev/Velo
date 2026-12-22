//! Windows 2 MB Large Pages (`SeLockMemoryPrivilege`) detection and opt-in
//! Win32 LSA grant (`LsaOpenPolicy` + `LsaAddAccountRights`) via UAC.

use anyhow::{Context, Result, ensure};

/// Windows privilege name required for `VirtualAlloc(..., MEM_LARGE_PAGES)` and
/// mimalloc large OS pages.
pub const PRIVILEGE_NAME: &str = "SeLockMemoryPrivilege";

/// Environment variable consumed by mimalloc v3 before `main()` to enable
/// 2 MiB OS large pages for the Rust heap (silently falls back to 4 KiB if the
/// process token lacks `SeLockMemoryPrivilege`).
pub const ENV_MIMALLOC_LARGE_PAGES: &str = "MIMALLOC_ALLOW_LARGE_OS_PAGES";

/// Read-only status of `SeLockMemoryPrivilege` on the current process token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LargePageStatus {
    /// Current process token holds `SeLockMemoryPrivilege` (present in
    /// `TokenPrivileges`; `velo.exe` / mimalloc can enable it at runtime).
    Available,
    /// Current process is running under a UAC-filtered local Administrator
    /// token (`TokenElevationTypeLimited`), which strips `SeLockMemoryPrivilege`
    /// even after the right is granted and Windows has rebooted.
    FilteredAdminToken,
    /// Current process token does not hold `SeLockMemoryPrivilege`.
    NeedsPrivilege,
    /// Status could not be queried (non-Windows host or Win32 query error).
    Unknown,
}

/// Outcome of the opt-in UAC action to grant `SeLockMemoryPrivilege`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnableOutcome {
    /// Local Security Policy was updated; user must sign out or reboot once.
    EnabledNeedsSignOut,
    /// Local Security Policy was updated for a UAC-filtered local Administrator
    /// account; user must sign out/reboot once and launch as Administrator (or
    /// use a standard Windows user account for automatic 2 MB pages without UAC).
    GrantedRebootAndRunAsAdmin,
    /// Privilege was already present on the current process token.
    AlreadyAvailable,
    /// User canceled the UAC prompt; no system changes were made.
    Canceled,
}

/// Strictly validate a Windows SID string matching `^S-1-[0-9]+(-[0-9]+)*$`.
///
/// Rejects empty strings, non-ASCII characters, leading `*`, quotes, commas,
/// whitespace, newlines, and overly long inputs so no command-line or SID
/// injection is possible.
pub fn is_valid_sid(sid: &str) -> bool {
    if sid.len() > 184 {
        return false;
    }
    let Some(remainder) = sid.strip_prefix("S-1-") else {
        return false;
    };
    let mut pieces = remainder.split('-');
    let Some(first) = pieces.next() else {
        return false;
    };
    if first.is_empty() || !first.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    for piece in pieces {
        if piece.is_empty() || !piece.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
    }
    true
}

/// Classify `LargePageStatus` from `TokenPrivileges` presence and whether the
/// process holds a UAC-filtered Administrator token (`TokenElevationTypeLimited`).
pub fn classify_token_status(
    has_lock_memory_priv: bool,
    is_limited_admin_token: bool,
) -> LargePageStatus {
    if has_lock_memory_priv {
        LargePageStatus::Available
    } else if is_limited_admin_token {
        LargePageStatus::FilteredAdminToken
    } else {
        LargePageStatus::NeedsPrivilege
    }
}

/// Map a successful LSA grant to the honest post-UAC outcome based on the
/// caller's pre-UAC token status.
pub fn outcome_for_grant_success(pre_uac_status: LargePageStatus) -> EnableOutcome {
    match pre_uac_status {
        LargePageStatus::FilteredAdminToken => EnableOutcome::GrantedRebootAndRunAsAdmin,
        _ => EnableOutcome::EnabledNeedsSignOut,
    }
}

/// Build safe, injection-proof CLI arguments for self-elevated
/// `velo-launcher.exe --grant-large-pages <SID>`.
pub fn format_runas_params(sid: &str) -> Result<String> {
    ensure!(is_valid_sid(sid), "Invalid Windows SID: {sid}");
    Ok(format!("--grant-large-pages {sid}"))
}

/// Encode a Windows privilege name for `LSA_UNICODE_STRING`.
///
/// Returns `(utf16_with_nul, length_bytes, max_length_bytes)` where
/// `length_bytes` excludes the terminating NUL and `max_length_bytes` includes
/// it, matching the Win32 `LSA_UNICODE_STRING` contract.
pub fn encode_lsa_privilege_utf16(name: &str) -> Result<(Vec<u16>, u16, u16)> {
    ensure!(
        !name.is_empty() && !name.contains('\0'),
        "Invalid LSA privilege name"
    );
    let mut wide: Vec<u16> = name.encode_utf16().collect();
    let byte_length = wide
        .len()
        .checked_mul(2)
        .and_then(|value| u16::try_from(value).ok())
        .context("LSA privilege name exceeds u16 byte length")?;
    wide.push(0);
    let maximum_byte_length = wide
        .len()
        .checked_mul(2)
        .and_then(|value| u16::try_from(value).ok())
        .context("LSA privilege name exceeds u16 maximum byte length")?;
    Ok((wide, byte_length, maximum_byte_length))
}

/// Format a nonzero Win32 error code returned from the elevated LSA worker.
pub fn format_win32_error_code(code: u32) -> String {
    match code {
        5 => "Access denied (Win32 error 5)".into(),
        87 => "Invalid parameter (Win32 error 87)".into(),
        1317 => "Account does not exist (Win32 error 1317)".into(),
        1337 => "Invalid Windows SID (Win32 error 1337)".into(),
        another => format!("Win32 error {another} (0x{another:08X})"),
    }
}

/// Query whether the current process token holds `SeLockMemoryPrivilege` or is
/// a UAC-filtered Administrator token (`TokenElevationTypeLimited`).
pub fn detect_status() -> LargePageStatus {
    #[cfg(windows)]
    {
        win::detect_status()
    }
    #[cfg(not(windows))]
    {
        LargePageStatus::Unknown
    }
}

/// Resolve the current process user's SID string (e.g., `S-1-5-21-...-1001`).
#[cfg(windows)]
pub fn current_user_sid() -> Result<String> {
    win::current_user_sid()
}

/// Trigger opt-in UAC elevation to grant `SeLockMemoryPrivilege` to the
/// **current non-elevated user's SID** via direct Win32 LSA APIs.
#[cfg(windows)]
pub fn enable_for_current_user() -> Result<EnableOutcome> {
    win::enable_for_current_user()
}

/// Runs this launcher elevated with `params` through one UAC prompt and waits for it. Returns the
/// worker's exit code, or `None` when the user dismissed the prompt.
#[cfg(windows)]
pub fn run_self_elevated(parameters: &str, start_failure: &'static str) -> Result<Option<u32>> {
    win::run_self_elevated(parameters, start_failure)
}

/// Elevated worker entry point invoked via
/// `velo-launcher.exe --grant-large-pages <SID>`.
///
/// Returns `0` on success or the exact Win32 error code (`LsaNtStatusToWinError`
/// / `GetLastError`) on failure so the parent process can report it cleanly
/// without any temp files or file-based error channels.
#[cfg(windows)]
pub fn apply_elevated_grant_exit_code(sid: &str) -> u32 {
    win::apply_elevated_grant_exit_code(sid)
}

#[cfg(not(windows))]
pub fn apply_elevated_grant_exit_code(sid: &str) -> u32 {
    if !is_valid_sid(sid) {
        return 87;
    }
    50 // ERROR_NOT_SUPPORTED
}

#[cfg(windows)]
mod win {
    use super::*;
    use anyhow::bail;
    use core::ffi::c_void;
    use std::env;
    use std::io;
    use std::io::ErrorKind;
    use std::slice;
    use windows::{
        Win32::{
            Foundation::{
                CloseHandle, ERROR_CANCELLED, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER,
                HANDLE, HLOCAL, LUID, LocalFree, RPC_E_CHANGED_MODE, WAIT_OBJECT_0, WAIT_TIMEOUT,
            },
            Security::{
                Authentication::Identity::{
                    LSA_HANDLE, LSA_OBJECT_ATTRIBUTES, LSA_UNICODE_STRING, LsaAddAccountRights,
                    LsaClose, LsaNtStatusToWinError, LsaOpenPolicy, POLICY_CREATE_ACCOUNT,
                    POLICY_LOOKUP_NAMES,
                },
                Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW},
                GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, PSID,
                SE_LOCK_MEMORY_NAME, TOKEN_ELEVATION_TYPE, TOKEN_PRIVILEGES, TOKEN_QUERY,
                TOKEN_USER, TokenElevationType, TokenElevationTypeLimited, TokenPrivileges,
                TokenUser,
            },
            System::{
                Com::{
                    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
                    CoUninitialize,
                },
                Threading::{
                    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject,
                },
            },
            UI::{
                Shell::{
                    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
                },
                WindowsAndMessaging::SW_SHOWNORMAL,
            },
        },
        core::{HSTRING, PCWSTR, PWSTR, w},
    };

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct LocalMemGuard(*mut c_void);
    impl Drop for LocalMemGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(self.0)));
                }
            }
        }
    }

    struct LsaPolicyGuard(LSA_HANDLE);
    impl Drop for LsaPolicyGuard {
        fn drop(&mut self) {
            if self.0.0 != 0 {
                unsafe {
                    let _ = LsaClose(self.0);
                }
            }
        }
    }

    struct ComApartmentGuard {
        uninit: bool,
    }
    impl ComApartmentGuard {
        fn init() -> Result<Self> {
            let status_code =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if status_code.is_ok() {
                Ok(Self { uninit: true })
            } else if status_code == RPC_E_CHANGED_MODE {
                Ok(Self { uninit: false })
            } else {
                Err(windows::core::Error::from_hresult(status_code))
                    .context("CoInitializeEx failed before ShellExecuteExW")
            }
        }
    }
    impl Drop for ComApartmentGuard {
        fn drop(&mut self) {
            if self.uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn open_current_token() -> Result<HandleGuard> {
        let mut token = HANDLE::default();
        unsafe {
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
                .context("OpenProcessToken failed")?;
        }
        Ok(HandleGuard(token))
    }

    pub fn detect_status() -> LargePageStatus {
        match detect_status_inner() {
            Ok(status) => status,
            Err(_) => LargePageStatus::Unknown,
        }
    }

    fn detect_status_inner() -> Result<LargePageStatus> {
        let token = open_current_token()?;
        let mut target_luid = LUID::default();
        unsafe {
            LookupPrivilegeValueW(None, SE_LOCK_MEMORY_NAME, &mut target_luid)
                .context("LookupPrivilegeValueW(SeLockMemoryPrivilege) failed")?;
        }

        let mut needed = 0u32;
        let probe = unsafe { GetTokenInformation(token.0, TokenPrivileges, None, 0, &mut needed) };
        if probe.is_ok() || needed == 0 {
            return Ok(LargePageStatus::Unknown);
        }
        if let Err(error) = probe
            && error.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult()
        {
            return Err(error.into());
        }

        let data_words = (needed as usize).div_ceil(size_of::<u64>());
        let mut buffer = vec![0u64; data_words];
        unsafe {
            GetTokenInformation(
                token.0,
                TokenPrivileges,
                Some(buffer.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
            .context("GetTokenInformation(TokenPrivileges) failed")?;
        }

        let header_offset = std::mem::offset_of!(TOKEN_PRIVILEGES, Privileges);
        ensure!(
            (needed as usize) >= header_offset,
            "Truncated TOKEN_PRIVILEGES buffer"
        );
        let tp = unsafe { &*(buffer.as_ptr().cast::<TOKEN_PRIVILEGES>()) };
        let total = tp.PrivilegeCount as usize;
        let maximum_entries = (needed as usize - header_offset) / size_of::<LUID_AND_ATTRIBUTES>();
        ensure!(total <= maximum_entries, "Invalid TOKEN_PRIVILEGES count");

        let entries_pointer = unsafe {
            buffer
                .as_ptr()
                .cast::<u8>()
                .add(header_offset)
                .cast::<LUID_AND_ATTRIBUTES>()
        };
        let entries = unsafe { slice::from_raw_parts(entries_pointer, total) };
        let has_priv = entries.iter().any(|record| {
            record.Luid.LowPart == target_luid.LowPart
                && record.Luid.HighPart == target_luid.HighPart
        });
        if has_priv {
            return Ok(classify_token_status(true, false));
        }

        // Check whether Windows UAC filtered this local Administrator token
        // (TokenElevationTypeLimited strips SeLockMemoryPrivilege even after
        // grant + reboot unless launched elevated).
        let mut elev_type = TOKEN_ELEVATION_TYPE::default();
        let mut elev_length = 0u32;
        let elev_ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenElevationType,
                Some((&mut elev_type as *mut TOKEN_ELEVATION_TYPE).cast()),
                size_of::<TOKEN_ELEVATION_TYPE>() as u32,
                &mut elev_length,
            )
            .is_ok()
        };
        let is_limited = elev_ok
            && (elev_length as usize) >= size_of::<TOKEN_ELEVATION_TYPE>()
            && elev_type == TokenElevationTypeLimited;
        Ok(classify_token_status(false, is_limited))
    }

    pub fn current_user_sid() -> Result<String> {
        let token = open_current_token()?;
        let mut needed = 0u32;
        let probe = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut needed) };
        if let Err(error) = probe
            && error.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult()
        {
            return Err(error).context("GetTokenInformation(TokenUser) size query failed");
        }
        ensure!(
            needed as usize >= size_of::<TOKEN_USER>(),
            "Invalid TokenUser buffer size"
        );
        let data_words = (needed as usize).div_ceil(size_of::<u64>());
        let mut buffer = vec![0u64; data_words];
        unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
            .context("GetTokenInformation(TokenUser) failed")?;
        }
        let user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
        let mut raw_sid = PWSTR::null();
        unsafe {
            ConvertSidToStringSidW(user.User.Sid, &mut raw_sid)
                .context("ConvertSidToStringSidW failed")?;
        }
        let _guard = LocalMemGuard(raw_sid.0.cast());
        let sid = unsafe { raw_sid.to_string() }.context("Invalid UTF-16 SID string")?;
        ensure!(is_valid_sid(&sid), "Resolved invalid Windows SID: {sid}");
        Ok(sid)
    }

    /// Grant `SeLockMemoryPrivilege` directly through Win32 LSA APIs on the
    /// validated SID. Zero temp files, zero `secedit`, additive by construction.
    pub fn apply_elevated_grant_exit_code(sid: &str) -> u32 {
        if !is_valid_sid(sid) {
            return ERROR_INVALID_PARAMETER.0;
        }
        let sid_h = HSTRING::from(sid);
        let mut psid = PSID::default();
        if let Err(error) = unsafe { ConvertStringSidToSidW(&sid_h, &mut psid) } {
            let code = (error.code().0 as u32) & 0xFFFF;
            return if code != 0 {
                code
            } else {
                ERROR_INVALID_PARAMETER.0
            };
        }
        let _sid_guard = LocalMemGuard(psid.0);

        let attributes = LSA_OBJECT_ATTRIBUTES {
            Length: size_of::<LSA_OBJECT_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        let desired = (POLICY_CREATE_ACCOUNT | POLICY_LOOKUP_NAMES) as u32;
        let mut policy = LSA_HANDLE::default();
        let open_status = unsafe { LsaOpenPolicy(None, &attributes, desired, &mut policy) };
        let open_error = unsafe { LsaNtStatusToWinError(open_status) };
        if open_error != 0 {
            return open_error;
        }
        let policy_guard = LsaPolicyGuard(policy);

        let Ok((mut wide, byte_length, maximum_byte_length)) =
            encode_lsa_privilege_utf16(PRIVILEGE_NAME)
        else {
            return ERROR_INVALID_PARAMETER.0;
        };
        let right = LSA_UNICODE_STRING {
            Length: byte_length,
            MaximumLength: maximum_byte_length,
            Buffer: PWSTR(wide.as_mut_ptr()),
        };
        let add_status = unsafe { LsaAddAccountRights(policy_guard.0, psid, &[right]) };
        unsafe { LsaNtStatusToWinError(add_status) }
    }

    pub fn enable_for_current_user() -> Result<EnableOutcome> {
        let pre_status = detect_status();
        if pre_status == LargePageStatus::Available {
            return Ok(EnableOutcome::AlreadyAvailable);
        }
        // CRITICAL: Resolve the real (non-elevated) user's SID BEFORE UAC so
        // elevating via a separate admin account still grants to this user.
        let sid = current_user_sid()?;
        let parameters = format_runas_params(&sid)?;
        let Some(exit_code) =
            run_self_elevated(&parameters, "Failed to start elevated Large Pages setup")?
        else {
            return Ok(EnableOutcome::Canceled);
        };
        if exit_code != 0 {
            bail!(
                "Failed to grant SeLockMemoryPrivilege: {}",
                format_win32_error_code(exit_code)
            );
        }
        Ok(outcome_for_grant_success(pre_status))
    }

    pub fn run_self_elevated(parameters: &str, start_failure: &'static str) -> Result<Option<u32>> {
        let executable = env::current_exe().context("Cannot locate launcher executable")?;
        let file_h = HSTRING::from(executable.as_path());
        let parameters_h = HSTRING::from(parameters);

        let _com = ComApartmentGuard::init()?;

        let mut shellexecuteinfow = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file_h.as_ptr()),
            lpParameters: PCWSTR(parameters_h.as_ptr()),
            lpDirectory: PCWSTR::null(),
            // Use SW_SHOWNORMAL (never SW_HIDE) on elevated runas to avoid AV/EDR heuristics.
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };

        let launch_resource = unsafe { ShellExecuteExW(&mut shellexecuteinfow) };
        if let Err(error) = launch_resource {
            if error.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(error).context(start_failure);
        }

        let proc_guard = HandleGuard(shellexecuteinfow.hProcess);
        let wait = unsafe { WaitForSingleObject(proc_guard.0, 120_000) };
        if wait == WAIT_TIMEOUT {
            return Err(io::Error::from(ErrorKind::TimedOut).into());
        }
        ensure!(wait == WAIT_OBJECT_0, "Elevated setup wait failed");

        let mut exit_code = 1u32;
        unsafe {
            GetExitCodeProcess(proc_guard.0, &mut exit_code)
                .context("GetExitCodeProcess failed")?;
        }
        Ok(Some(exit_code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SID: &str = "S-1-5-21-3623811015-3361044348-30300820-1001";
    const ADMIN_SID: &str = "S-1-5-32-544";

    #[test]
    fn sid_validator_accepts_valid_and_rejects_injections() {
        for good in [
            TEST_SID,
            ADMIN_SID,
            "S-1-1-0",
            "S-1-5-18",
            "S-1-5-21-0-0-0-500",
        ] {
            assert!(is_valid_sid(good), "expected valid SID: {good}");
        }
        for bad in [
            "",
            "S-1-",
            "S-1-5-",
            "S-1--5",
            "S-2-5-21-1001",
            "s-1-5-21-1001",
            "*S-1-5-21-1001",
            "S-1-5-21-1001 ",
            " S-1-5-21-1001",
            "S-1-5-21-1001,BUILTIN\\Users",
            "S-1-5-21-1001; calc.exe",
            "S-1-5-21-1001\r\nSeDebugPrivilege = *S-1-1-0",
            "S-1-5-21-abc",
            "Administrators",
        ] {
            assert!(!is_valid_sid(bad), "expected invalid SID: {bad:?}");
        }
    }

    #[test]
    fn classify_token_status_distinguishes_active_filtered_admin_and_needs_privilege() {
        assert_eq!(
            classify_token_status(true, false),
            LargePageStatus::Available
        );
        assert_eq!(
            classify_token_status(true, true),
            LargePageStatus::Available
        );
        assert_eq!(
            classify_token_status(false, true),
            LargePageStatus::FilteredAdminToken
        );
        assert_eq!(
            classify_token_status(false, false),
            LargePageStatus::NeedsPrivilege
        );
    }

    #[test]
    fn outcome_for_grant_success_handles_filtered_admin_vs_standard_user() {
        assert_eq!(
            outcome_for_grant_success(LargePageStatus::FilteredAdminToken),
            EnableOutcome::GrantedRebootAndRunAsAdmin
        );
        assert_eq!(
            outcome_for_grant_success(LargePageStatus::NeedsPrivilege),
            EnableOutcome::EnabledNeedsSignOut
        );
        assert_eq!(
            outcome_for_grant_success(LargePageStatus::Unknown),
            EnableOutcome::EnabledNeedsSignOut
        );
    }

    #[test]
    fn encode_lsa_privilege_utf16_matches_win32_unicode_string_contract() -> Result<()> {
        let (wide, length_bytes, maximum_bytes) = encode_lsa_privilege_utf16(PRIVILEGE_NAME)?;
        assert_eq!(PRIVILEGE_NAME.len(), 21);
        assert_eq!(length_bytes, 42);
        assert_eq!(maximum_bytes, 44);
        assert_eq!(wide.len(), 22);
        assert_eq!(*wide.last().unwrap(), 0);
        assert_eq!(String::from_utf16(&wide[..21])?, PRIVILEGE_NAME);

        assert!(encode_lsa_privilege_utf16("").is_err());
        assert!(encode_lsa_privilege_utf16("SeLock\0Memory").is_err());
        Ok(())
    }

    #[test]
    fn format_runas_params_accepts_only_valid_sids_without_path_staging() -> Result<()> {
        let parameters = format_runas_params(TEST_SID)?;
        assert_eq!(parameters, format!("--grant-large-pages {TEST_SID}"));
        assert!(!parameters.contains("--backup-dir"));
        assert!(format_runas_params("bad-sid").is_err());
        assert!(format_runas_params("S-1-5-21-1001 --other").is_err());
        Ok(())
    }

    #[test]
    fn format_win32_error_code_formats_known_and_unknown_codes() {
        assert!(format_win32_error_code(5).contains("Access denied"));
        assert!(format_win32_error_code(87).contains("Invalid parameter"));
        assert!(format_win32_error_code(1317).contains("Account does not exist"));
        assert!(format_win32_error_code(1337).contains("Invalid Windows SID"));
        assert_eq!(
            format_win32_error_code(1722),
            "Win32 error 1722 (0x000006BA)"
        );
    }
}
