//! The bug bundle's trigger: Ctrl+F12 or the Quick panel's button, never in a bench run.

pub const COOLDOWN_S: f64 = 2.0;
pub const TOAST_S: f64 = 4.5;
pub const GIVE_UP_S: f64 = 20.0;
pub const HOTKEY: &str = "Ctrl+F12";
pub const BUTTON_LABEL: &str = "Save Bug Bundle (Ctrl+F12)";
pub const FOLDER: &str = "bug-reports";

pub const VK_CONTROL: u8 = 0x11;
pub const VK_F12: u8 = 0x7B;
pub const VK_LCONTROL: u8 = 0xA2;
pub const VK_RCONTROL: u8 = 0xA3;

const NAME_MAX: usize = 48;

pub fn is_ctrl(vk: u8) -> bool {
    matches!(vk, VK_CONTROL | VK_LCONTROL | VK_RCONTROL)
}

/// How a requested bundle ended: its file name alone when saved, never a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BundleNotice {
    saved: bool,
    elsewhere: bool,
    name: [u8; NAME_MAX],
    len: u8,
}

impl BundleNotice {
    pub fn saved(file_name: &str) -> Self {
        let base = file_name.rsplit(['/', '\\']).next().unwrap_or("");
        let mut take = base.len().min(NAME_MAX);
        while !base.is_char_boundary(take) {
            take -= 1;
        }
        let mut name = [0; NAME_MAX];
        name[..take].copy_from_slice(&base.as_bytes()[..take]);
        Self {
            saved: true,
            elsewhere: false,
            name,
            len: take as u8,
        }
    }

    pub fn failed() -> Self {
        Self {
            saved: false,
            elsewhere: false,
            name: [0; NAME_MAX],
            len: 0,
        }
    }

    /// The same notice for a bundle saved to a folder set in place of [`FOLDER`].
    pub fn outside_default(self) -> Self {
        Self {
            elsewhere: true,
            ..self
        }
    }

    /// Whether the bundle went to [`FOLDER`].
    pub fn in_default_folder(&self) -> bool {
        !self.elsewhere
    }

    pub fn is_saved(&self) -> bool {
        self.saved
    }

    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..usize::from(self.len)]).unwrap_or("")
    }
}

/// Admits a bundle request: never in a bench run or while one is being made,
/// and not again within [`COOLDOWN_S`] of the last one admitted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Gate {
    last: Option<f64>,
}

impl Gate {
    pub const fn new() -> Self {
        Self { last: None }
    }

    pub fn admit(&mut self, t: f64, bench: bool, busy: bool) -> bool {
        if bench || busy {
            return false;
        }
        if matches!(self.last, Some(last) if (0.0..COOLDOWN_S).contains(&(t - last))) {
            return false;
        }
        self.last = Some(t);
        true
    }
}

/// Ctrl+F12 as a press: F12 going down while either Ctrl is held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Chord {
    f12: bool,
}

impl Chord {
    pub const fn new() -> Self {
        Self { f12: false }
    }

    pub fn pressed(&mut self, f12: bool, control: bool) -> bool {
        let edge = f12 && !self.f12 && control;
        self.f12 = f12;
        edge
    }

    /// Ctrl+F12 out of one poll's held virtual keys.
    pub fn poll(&mut self, retained: impl IntoIterator<Item = u8>) -> bool {
        let (mut f12, mut control) = (false, false);
        for vk in retained {
            f12 |= vk == VK_F12;
            control |= is_ctrl(vk);
        }
        self.pressed(f12, control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_refuses_bench_runs_busy_bundles_and_repeats_within_two_seconds() {
        let mut gate = Gate::default();
        assert!(!gate.admit(10.0, true, false));
        assert!(gate.admit(10.0, false, false));
        assert!(!gate.admit(11.9, false, false));
        assert!(!gate.admit(12.5, false, true));
        assert!(gate.admit(12.0, false, false));
        assert!(!gate.admit(13.0, false, false));
        assert!(gate.admit(14.0, false, false));
    }

    #[test]
    fn a_bench_run_never_admits_however_long_it_waits() {
        let mut gate = Gate::default();
        for item in [0.0, 5.0, 60.0, 3600.0] {
            assert!(!gate.admit(item, true, false));
        }
    }

    #[test]
    fn a_clock_that_steps_back_does_not_lock_the_gate() {
        let mut gate = Gate::default();
        assert!(gate.admit(100.0, false, false));
        assert!(gate.admit(1.0, false, false));
    }

    #[test]
    fn ctrl_f12_fires_once_per_f12_press_and_only_with_ctrl_held() {
        let mut chord = Chord::default();
        assert!(!chord.poll([VK_F12]));
        assert!(!chord.poll([VK_F12, VK_LCONTROL]));
        assert!(!chord.poll([]));
        assert!(chord.poll([VK_RCONTROL, VK_F12]));
        assert!(!chord.poll([VK_RCONTROL, VK_F12]));
        assert!(!chord.poll([VK_RCONTROL]));
        assert!(chord.poll([VK_CONTROL, VK_F12]));
        assert!(!chord.poll([0x7A, VK_CONTROL]));
    }

    #[test]
    fn a_notice_keeps_the_file_name_and_never_a_folder() {
        let saved_result =
            BundleNotice::saved("C:\\Games\\velo\\bug-reports\\bug-repro-20261215-192500.zip");
        assert!(saved_result.is_saved());
        assert_eq!(saved_result.name(), "bug-repro-20261215-192500.zip");
        assert_eq!(
            BundleNotice::saved("bug-reports/bug-repro-20261215-192500-2.zip").name(),
            "bug-repro-20261215-192500-2.zip"
        );
        assert!(!BundleNotice::failed().is_saved());
        assert_eq!(BundleNotice::failed().name(), "");
        assert_eq!(BundleNotice::saved(&"é".repeat(40)).name().len(), 48);
        assert!(saved_result.in_default_folder());
        let moved = saved_result.outside_default();
        assert!(!moved.in_default_folder() && moved.is_saved());
        assert_eq!(moved.name(), saved_result.name());
    }
}
