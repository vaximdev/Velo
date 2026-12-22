use crate::*;
use std::collections::BTreeSet;
#[derive(Default)]
pub struct RestartState {
    pub boot: Map<Value>,
    pub applied: Map<Value>,
    pub draft: Map<Value>,
    pub saved: Map<Value>,
    pub start: BTreeSet<String>,
    pub later_hash: Option<String>,
    arm: Option<(String, u64)>,
}
impl RestartState {
    pub fn pending(&self) -> Map<Option<&Value>> {
        self.start
            .iter()
            .filter(|this_start| self.draft.get(*this_start) != self.boot.get(*this_start))
            .map(|this_start| (this_start.clone(), self.draft.get(this_start)))
            .collect()
    }
    pub fn pending_hash(&self) -> Option<String> {
        let pending_result = self.pending();
        (!pending_result.is_empty()).then(|| digest(&canonical(&pending_result).unwrap()))
    }
    pub fn later(&mut self) {
        self.later_hash = self.pending_hash()
    }
    pub fn prompt(&self) -> bool {
        self.pending_hash()
            .is_some_and(|value| Some(value) != self.later_hash)
    }
    pub fn cancel(&mut self) {
        self.arm = None
    }
    pub fn press(&mut self, action: &str, now_millis: u64, repeat: bool) -> bool {
        if repeat {
            return false;
        }
        if self.arm.take().is_some_and(|(a, t)| {
            a == action
                && now_millis
                    .checked_sub(t)
                    .is_some_and(|value| value > 0 && value < 10000)
        }) {
            return true;
        }
        self.arm = Some((action.to_string(), now_millis));
        false
    }
}
#[test]
fn later_exact() {
    let mut restart_state = RestartState::default();
    restart_state.start.insert("fg".into());
    restart_state.boot.insert("fg".into(), 1.into());
    restart_state.draft = restart_state.boot.clone();
    assert!(!restart_state.prompt());
    restart_state.draft.insert("fg".into(), 2.into());
    assert!(restart_state.prompt());
    restart_state.later();
    assert!(!restart_state.prompt());
    restart_state.draft.insert("fg".into(), 3.into());
    assert!(restart_state.prompt());
    restart_state.draft = restart_state.boot.clone();
    assert!(restart_state.pending().is_empty());
    assert!(!restart_state.prompt())
}
#[test]
fn two_press() {
    let mut restart_state = RestartState::default();
    assert!(!restart_state.press("quit", 1, false));
    assert!(!restart_state.press("quit", 2, true));
    assert!(!restart_state.press("quit", 10001, false));
    restart_state.cancel();
    assert!(!restart_state.press("quit", 10002, false));
    assert!(restart_state.press("quit", 10003, false))
}
