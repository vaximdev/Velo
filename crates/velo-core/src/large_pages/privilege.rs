//! The right to lock pages in memory, without which Windows gives out no large pages.

use std::sync::LazyLock;

use super::is_large_page_size;

/// Whether large pages can be had.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrivilegeProbe {
    /// The size of a large page; 0 if the system has none.
    pub large_page_min_bytes: usize,
    pub privilege_granted: bool,
    /// The Win32 error if it was not granted.
    pub last_error: u32,
}

impl PrivilegeProbe {
    pub(super) const NONE: Self = Self {
        large_page_min_bytes: 0,
        privilege_granted: false,
        last_error: 0,
    };
}

/// Judges an attempt to turn the right on. `AdjustTokenPrivileges` succeeds even if the token lacks
/// the right, and tells only by the error it leaves, so both have to be good.
#[inline]
pub fn classify_privilege_outcome(
    adjusted: bool,
    last_error: u32,
    large_page_minimum_bytes: usize,
) -> PrivilegeProbe {
    PrivilegeProbe {
        large_page_min_bytes: large_page_minimum_bytes,
        privilege_granted: adjusted
            && last_error == 0
            && is_large_page_size(large_page_minimum_bytes),
        last_error,
    }
}

/// Turns the right on for this process. The first call decides, the others return its result.
pub fn enable_lock_memory_privilege() -> PrivilegeProbe {
    static PROBE: LazyLock<PrivilegeProbe> = LazyLock::new(sys::enable);
    *PROBE
}

#[cfg(windows)]
mod sys {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LUID, SetLastError};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Memory::GetLargePageMinimum;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use super::super::is_large_page_size;
    use super::{PrivilegeProbe, classify_privilege_outcome};

    /// The token of this process.
    struct Token(HANDLE);

    impl Drop for Token {
        fn drop(&mut self) {
            // SAFETY: opened by `Token::open`, and closed only here.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The error of the call before. Never 0, which would read as a success.
    fn last_error() -> u32 {
        // SAFETY: reads a value of this thread.
        unsafe { GetLastError() }.max(1)
    }

    impl Token {
        fn open() -> Result<Self, u32> {
            let mut token = null_mut();
            let access = TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY;
            // SAFETY: a valid place for the handle.
            let opened = unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut token) };
            if opened == 0 || token.is_null() {
                Err(last_error())
            } else {
                Ok(Self(token))
            }
        }

        /// Turns a right on. Returns whether the call succeeded and the error it left.
        fn enable(&self, right: LUID) -> (bool, u32) {
            let change = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: right,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            // SAFETY: `change` holds the one right it announces, and the old state is not wanted.
            // The error is cleared first, since a success may leave the one from before.
            unsafe {
                SetLastError(0);
                let adjusted =
                    AdjustTokenPrivileges(self.0, 0, &change, 0, null_mut(), null_mut()) != 0;
                (adjusted, GetLastError())
            }
        }
    }

    fn lock_memory_right() -> Result<LUID, u32> {
        let name: Vec<u16> = "SeLockMemoryPrivilege\0".encode_utf16().collect();
        let mut right = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        // SAFETY: `name` ends in a zero, and `right` is a valid place for the result.
        match unsafe { LookupPrivilegeValueW(null(), name.as_ptr(), &mut right) } {
            0 => Err(last_error()),
            _ => Ok(right),
        }
    }

    pub fn enable() -> PrivilegeProbe {
        // SAFETY: takes nothing and returns 0 if there are no large pages.
        let page = unsafe { GetLargePageMinimum() };
        if !is_large_page_size(page) {
            return classify_privilege_outcome(false, 0, page);
        }
        let attempt = || {
            let token = Token::open()?;
            Ok(token.enable(lock_memory_right()?))
        };
        let (adjusted, error) = attempt().unwrap_or_else(|error| (false, error));
        classify_privilege_outcome(adjusted, error, page)
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn enable() -> super::PrivilegeProbe {
        super::PrivilegeProbe::NONE
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DEFAULT_LARGE_PAGE_BYTES as PAGE, ERROR_NOT_ALL_ASSIGNED_CODE};
    use super::*;

    #[test]
    fn a_success_with_an_error_grants_nothing() {
        let granted = |adjusted, error, page| {
            classify_privilege_outcome(adjusted, error, page).privilege_granted
        };
        assert!(granted(true, 0, PAGE));
        assert!(!granted(true, ERROR_NOT_ALL_ASSIGNED_CODE, PAGE));
        assert!(!granted(false, 5, PAGE));
        for page in [0, 4096, 3 << 20] {
            assert!(!granted(true, 0, page), "{page}");
        }
    }

    #[test]
    fn asking_again_gives_the_same_answer() {
        let probe = enable_lock_memory_privilege();
        assert_eq!(probe, enable_lock_memory_privilege());
        if probe.privilege_granted {
            assert!(is_large_page_size(probe.large_page_min_bytes));
            assert_eq!(probe.last_error, 0);
        }
    }
}
