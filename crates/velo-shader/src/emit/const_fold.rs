use super::translate;
use std::cell::RefCell;

use super::{HostShader, ShaderError};

/// Where an assumed constant lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConstKind {
    /// A root-constant dword: `table_slot` is the root parameter, `byte_off` the dword index.
    Ud,
    /// A dword of a table constant buffer: entry `entry_idx` of root table `table_slot`, at `byte_off`.
    Cbv,
}

/// One word the translation may treat as the constant `value`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConstAssumption {
    pub kind: ConstKind,
    pub table_slot: u8,
    pub ud_index: u8,
    pub entry_idx: u16,
    pub byte_off: u32,
    pub value: u32,
}

impl ConstAssumption {
    fn at(&self, category: ConstKind, table_slot: u8, entry_index: u16, byte_off: u32) -> bool {
        self.kind == category
            && self.table_slot == table_slot
            && self.entry_idx == entry_index
            && self.byte_off == byte_off
    }
}

/// The sorted assumptions one program is specialized to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ConstAssumptions(Vec<ConstAssumption>);

impl ConstAssumptions {
    pub fn new(mut const_assumptions: Vec<ConstAssumption>) -> Self {
        const_assumptions.sort_unstable();
        const_assumptions.dedup();
        ConstAssumptions(const_assumptions)
    }

    /// The assumed value of dword `byte_off` of entry `entry_idx` of root table `table_slot`.
    fn cbv(&self, table_slot: u8, entry_index: u16, byte_off: u32) -> Option<u32> {
        self.0
            .iter()
            .find(|item| item.at(ConstKind::Cbv, table_slot, entry_index, byte_off))
            .map(|item| item.value)
    }

    /// The assumed value of root-constant dword `dword` of root parameter `table_slot`.
    fn ud(&self, table_slot: u8, dword: u32) -> Option<u32> {
        self.0
            .iter()
            .find(|item| item.at(ConstKind::Ud, table_slot, 0, dword))
            .map(|item| item.value)
    }
}

#[derive(Default)]
struct Scope {
    assumptions: ConstAssumptions,
    hits: u32,
}

thread_local! {
    static LOWERING: RefCell<Option<Scope>> = const { RefCell::new(None) };
}

pub(super) fn active() -> bool {
    LOWERING.with(|scope| scope.borrow().is_some())
}

fn lookup(value: impl FnOnce(&ConstAssumptions) -> Option<u32>) -> Option<u32> {
    LOWERING.with(|slot| {
        let mut slot = slot.borrow_mut();
        let scope = slot.as_mut()?;
        let value = value(&scope.assumptions)?;
        scope.hits = scope.hits.saturating_add(1);
        Some(value)
    })
}

pub(super) fn cbv_value(table_slot: u8, entry_index: u16, byte_off: u32) -> Option<u32> {
    lookup(|a| a.cbv(table_slot, entry_index, byte_off))
}

pub(super) fn ud_value(table_slot: u8, dword: u32) -> Option<u32> {
    lookup(|a| a.ud(table_slot, dword))
}

/// Translates one guarded twin. The caller must validate its ABI and guard
/// every assumption at execution. Ordinary translations never install a scope.
pub fn translate_with_const_assumptions(
    container: &[u8],
    assumptions: &ConstAssumptions,
) -> (Result<HostShader, ShaderError>, u32) {
    struct Restore(Option<Scope>);
    impl Drop for Restore {
        fn drop(&mut self) {
            LOWERING.with(|slot| slot.replace(self.0.take()));
        }
    }
    let _restore = Restore(LOWERING.with(|slot| {
        slot.replace(Some(Scope {
            assumptions: assumptions.clone(),
            hits: 0,
        }))
    }));
    let code = translate(container);
    let hits = LOWERING.with(|slot| slot.borrow().as_ref().map_or(0, |scope| scope.hits));
    (code, hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assumptions_match_exact_slot_entry_and_word() {
        let assumptions = ConstAssumptions::new(vec![ConstAssumption {
            kind: ConstKind::Cbv,
            table_slot: 2,
            ud_index: 0,
            entry_idx: 4,
            byte_off: 16,
            value: 23,
        }]);
        assert_eq!(assumptions.cbv(2, 4, 16), Some(23));
        assert_eq!(assumptions.cbv(2, 4, 12), None);
        assert_eq!(assumptions.cbv(2, 5, 16), None);
        assert_eq!(assumptions.ud(2, 16), None);
        assert_eq!(cbv_value(2, 4, 16), None);
    }
}
