#![allow(dead_code)]
use super::super::Block;
use super::gfx_flow::Flow;
use super::*;

const MOST_TRIALS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fit {
    Prefix,
    Skip,
}

struct Mark {
    blocks: Vec<Block>,
    insts: Vec<Inst>,
    consts: usize,
    types: usize,
}

impl Module {
    fn mark(&self) -> Mark {
        Mark {
            blocks: self.blocks.clone(),
            insts: self.insts.clone(),
            consts: self.consts.len(),
            types: self.types.len(),
        }
    }

    fn return_to(&mut self, mark: &Mark) {
        self.blocks.clone_from(&mark.blocks);
        self.insts.clone_from(&mark.insts);
        for constant in self.consts.drain(mark.consts..) {
            self.const_ids.remove(&constant);
        }
        for definition in self.types.drain(mark.types..) {
            self.type_ids.remove(&definition);
        }
        for cached in [
            &mut self.ty_void,
            &mut self.ty_i1,
            &mut self.ty_i8,
            &mut self.ty_i32,
            &mut self.ty_f32,
        ] {
            *cached = cached.filter(|this_cached| (this_cached.0 as usize) < mark.types);
        }
    }

    /// These late rewrites may allocate instructions, constants and types
    /// but never declare functions or resources. Reject malformed SSA in
    /// release builds too. Keep the speculative copy off the default path.
    pub(crate) fn checked_rewrite(&mut self, apply: impl FnOnce(&mut Self) -> bool) -> bool {
        let mark = self.mark();
        if apply(self) && self.well_formed().is_ok() {
            return true;
        }
        self.return_to(&mark);
        false
    }

    pub(super) fn register_peak(&self) -> usize {
        Flow::new(self).map_or(0, |flow| flow.peak(self))
    }

    pub(super) fn apply_fitting(
        &mut self,
        offered: usize,
        fit: Fit,
        fits: impl Fn(usize) -> bool,
        apply: impl Fn(&mut Self, &[usize]),
    ) -> (Vec<usize>, Option<usize>) {
        let mark = self.mark();
        let (mut claimed, mut peak) = (Vec::new(), None);
        let mut waiting = vec![0..offered];
        let mut rejected = Vec::new();
        for _ in 0..MOST_TRIALS {
            let Some(following) = waiting.pop().filter(|following| !following.is_empty()) else {
                break;
            };
            let mut tried = claimed.clone();
            tried.extend(following.clone());
            let later = (tried != rejected).then(|| {
                apply(self, &tried);
                self.register_peak()
            });
            if let Some(later) = later.filter(|&later| fits(later)) {
                (claimed, peak) = (tried, Some(later));
                if waiting.is_empty() {
                    return (claimed, peak);
                }
            } else if following.len() > 1 {
                rejected = tried;
                let half = following.start + following.len() / 2;
                waiting.push(half..following.end);
                waiting.push(following.start..half);
            } else if fit == Fit::Prefix {
                waiting.clear();
            }
            if later.is_some() {
                self.return_to(&mark);
            }
        }
        if !claimed.is_empty() {
            apply(self, &claimed);
        }
        (claimed, peak)
    }
}
