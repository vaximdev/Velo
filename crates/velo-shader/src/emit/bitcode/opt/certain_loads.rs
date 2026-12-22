use super::{Module, Op, V, for_each_operand};
use std::mem;

impl Module {
    pub(super) fn sinking_narrows(
        &self,
        load: u32,
        freed: usize,
        target: usize,
        use_sites: &[Vec<(u32, usize)>],
        idom: &[usize],
    ) -> bool {
        let mut stretched: Vec<u32> = Vec::new();
        for_each_operand(&self.insts[load as usize].op, |v| {
            if let V::Inst(source) = v
                && !stretched.contains(&source)
                && !use_sites[source as usize].iter().any(|&(user, location)| {
                    user != load && Self::dominates(idom, target, location)
                })
            {
                stretched.push(source);
            }
        });
        freed > stretched.len()
    }
}

impl Module {
    pub(super) fn local_loads(&mut self, padding: usize) {
        self.schedule_local(padding, false);
    }

    pub(super) fn local_arithmetic(&mut self, padding: usize) {
        self.schedule_local(padding, true);
    }

    // Walk backwards to schedule each movable definition no later than
    // its first rescheduled use or the next write. External uses (including
    // successor PHI edges) need the value at block end. Stable ties retain
    // SSA order. The padding is scheduling slack for memory latency.
    fn schedule_local(&mut self, padding: usize, arithmetic: bool) {
        let effects = self.effects();
        let mut earliest = vec![usize::MAX; self.insts.len()];
        let mut slot = vec![0; self.insts.len()];
        for index in 0..self.blocks.len() {
            let mut content = mem::take(&mut self.blocks[index].body);
            if content.len() >= 64 {
                for &identifier in &content {
                    earliest[identifier as usize] = content.len();
                }
                let mut fence = content.len();
                let mut modified = false;
                for (position, &identifier) in content.iter().enumerate().rev() {
                    let i = identifier as usize;
                    let op = &self.insts[i].op;
                    let delay = if self.has_effect(&effects, identifier) {
                        fence = position;
                        None
                    } else if arithmetic {
                        // Moving only SSA expressions preserves memory and wave operation order.
                        matches!(
                            op,
                            Op::Bin(..)
                                | Op::Cast(..)
                                | Op::Cmp(..)
                                | Op::Select(..)
                                | Op::Extract(..)
                        )
                        .then_some(padding)
                    } else if matches!(op, Op::Extract(..)) || self.is_handle_call_inst(identifier)
                    {
                        Some(0)
                    } else if let Op::Call(f, arguments) = op
                        && (self.funcs[*f as usize]
                            .name
                            .starts_with("dx.op.cbufferLoadLegacy.")
                            || (self.funcs[*f as usize]
                                .name
                                .starts_with("dx.op.rawBufferLoad.")
                                && arguments
                                    .get(1)
                                    .is_some_and(|&argument| self.is_ro_handle(argument))))
                    {
                        Some(padding)
                    } else {
                        None
                    };
                    slot[i] = if let Some(delay) = delay {
                        earliest[i].saturating_sub(delay).min(fence).max(position)
                    } else {
                        position
                    };
                    modified |= slot[i] != position;
                    for_each_operand(op, |v| {
                        if let V::Inst(instruction) = v {
                            earliest[instruction as usize] =
                                earliest[instruction as usize].min(slot[i]);
                        }
                    });
                }
                if modified {
                    content.sort_by_key(|&identifier| slot[identifier as usize]);
                }
            }
            self.blocks[index].body = content;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::super::{ALL, Attr, OptContext, PassConfig, Term, pred};
    use super::*;
    use crate::emit::shader::{SLOT_TABLES, Shader};

    struct Lab {
        s: Shader,
        zero: V,
        undef: V,
        mask: V,
        align: V,
    }

    fn lab() -> Lab {
        let mut shader = Shader::new(false);
        let zero = shader.m.i32(0);
        let undef = shader.m.undef(shader.t.i32);
        let bit_mask = shader.m.i8(1);
        let alignment = shader.m.i32(4);
        Lab {
            s: shader,
            zero,
            undef,
            mask: bit_mask,
            align: alignment,
        }
    }

    impl Lab {
        fn load(&mut self, block: usize, index: V) -> V {
            let raw_handle = self.s.root_srv_handle(SLOT_TABLES);
            let arguments = [raw_handle, index, self.undef, self.mask, self.align];
            self.s.op(
                block,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                139,
                &arguments,
            )
        }

        fn fields(&mut self, block: usize, load: V, total: u32) -> Vec<V> {
            (0..total)
                .map(|field| self.s.m.extract(block, load, field))
                .collect()
        }

        fn store(&mut self, block: usize, values: &[V]) {
            let raw_handle = self.s.root_uav_handle(0);
            let mut arguments = vec![raw_handle, self.zero, self.undef];
            arguments.extend((0..4).map(|lane| values.get(lane).copied().unwrap_or(self.undef)));
            arguments.extend([self.mask, self.align]);
            self.s.op(
                block,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                self.s.t.void,
                140,
                &arguments,
            );
        }

        fn magnitude(&mut self, block: usize, value: V) -> V {
            self.s.op(
                block,
                "unary.f32",
                Attr::ReadNone,
                self.s.t.f32,
                6,
                &[value],
            )
        }

        fn thread(&mut self, block: usize) -> V {
            self.s.op(
                block,
                "flattenedThreadIdInGroup.i32",
                Attr::ReadNone,
                self.s.t.i32,
                96,
                &[],
            )
        }

        fn split(&mut self, block: usize, claimed: usize, another: usize) {
            let thread = self.thread(block);
            let condition = self.s.m.cmp(block, pred::NE, thread, self.zero);
            self.s
                .m
                .terminate(block, Term::CondBr(condition, claimed, another));
        }

        fn diamond(&mut self) -> [usize; 3] {
            let record = self.s.entry;
            let blocks = [
                self.s.m.new_block(),
                self.s.m.new_block(),
                self.s.m.new_block(),
            ];
            self.split(record, blocks[0], blocks[1]);
            self.s.m.terminate(blocks[0], Term::Br(blocks[2]));
            self.s.m.terminate(blocks[1], Term::Br(blocks[2]));
            blocks
        }

        fn holds(&self, block: usize, v: V) -> bool {
            let V::Inst(instruction) = v else {
                return false;
            };
            self.s.m.blocks[block].body.contains(&instruction)
        }

        fn sink(&mut self, exit_paths: bool, certain: bool) -> bool {
            let moved = self.s.m.sink_loads(ALL, exit_paths, certain);
            assert!(self.s.m.well_formed().is_ok());
            moved
        }
    }

    fn loads_in(m: &Module, block: usize) -> usize {
        m.blocks[block]
            .body
            .iter()
            .filter(|&&id| {
                matches!(&m.insts[id as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name.contains("rawBufferLoad"))
            })
            .count()
    }

    #[test]
    fn a_load_that_always_runs_sinks_to_the_join_that_reads_it() {
        let mut lab = lab();
        let record = lab.s.entry;
        let load = lab.load(record, lab.zero);
        let fields = lab.fields(record, load, 3);
        let [_, _, join] = lab.diamond();
        lab.store(join, &fields);
        lab.s.m.terminate(join, Term::Ret);

        assert!(lab.sink(false, true));
        assert!(!lab.holds(record, load));
        assert!(lab.holds(join, load));
        assert!(fields.iter().all(|&field| lab.holds(join, field)));
        assert!(!lab.sink(false, true));
    }

    #[test]
    fn the_sink_is_off_unless_asked_for() {
        let mut lab = lab();
        let record = lab.s.entry;
        let load = lab.load(record, lab.zero);
        let fields = lab.fields(record, load, 3);
        let [_, _, join] = lab.diamond();
        lab.store(join, &fields);
        lab.s.m.terminate(join, Term::Ret);

        assert!(!lab.sink(true, false));
        assert!(lab.holds(record, load));
    }

    #[test]
    fn a_load_whose_operands_would_stay_live_instead_is_left_alone() {
        let mut lab = lab();
        let record = lab.s.entry;
        let index = lab.thread(record);
        let load = lab.load(record, index);
        let fields = lab.fields(record, load, 1);
        let [_, _, join] = lab.diamond();
        lab.store(join, &fields);
        lab.s.m.terminate(join, Term::Ret);

        assert!(!lab.sink(false, true));
        assert!(lab.holds(record, load));
    }

    #[test]
    fn a_load_never_sinks_into_a_loop_that_always_runs() {
        let mut lab = lab();
        let record = lab.s.entry;
        let load = lab.load(record, lab.zero);
        let fields = lab.fields(record, load, 3);
        let (content, exit) = (lab.s.m.new_block(), lab.s.m.new_block());
        lab.s.m.terminate(record, Term::Br(content));
        for &field in &fields {
            lab.magnitude(content, field);
        }
        lab.split(content, content, exit);
        lab.s.m.terminate(exit, Term::Ret);

        assert!(!lab.sink(true, true));
        assert!(lab.holds(record, load));
    }

    #[test]
    fn a_write_on_the_way_keeps_the_load_where_it_is() {
        let mut lab = lab();
        let record = lab.s.entry;
        let load = lab.load(record, lab.zero);
        let fields = lab.fields(record, load, 3);
        let [arm, _, join] = lab.diamond();
        lab.store(arm, &[]);
        lab.store(join, &fields);
        lab.s.m.terminate(join, Term::Ret);

        assert!(!lab.sink(true, true));
        assert!(lab.holds(record, load));
    }

    #[test]
    fn a_reader_on_one_branch_only_waits_for_the_exit_path_mode() {
        let mut lab = lab();
        let record = lab.s.entry;
        let load = lab.load(record, lab.zero);
        let fields = lab.fields(record, load, 3);
        let (reader, exit) = (lab.s.m.new_block(), lab.s.m.new_block());
        lab.split(record, reader, exit);
        lab.store(reader, &fields);
        lab.s.m.terminate(reader, Term::Ret);
        lab.s.m.terminate(exit, Term::Ret);

        assert!(!lab.sink(false, true));
        assert!(lab.holds(record, load));
        assert!(lab.sink(true, false));
        assert!(lab.holds(reader, load));
    }

    fn piped(mesh: bool, certain: bool) -> usize {
        let mut lab = lab();
        let record = lab.s.entry;
        let load = lab.load(record, lab.zero);
        let fields = lab.fields(record, load, 3);
        let [left, right, join] = lab.diamond();
        let (near, far) = (lab.s.m.i32(4096), lab.s.m.i32(8192));
        let from_left = lab.load(left, near);
        let from_left = lab.fields(left, from_left, 1)[0];
        let from_right = lab.load(right, far);
        let from_right = lab.fields(right, from_right, 1)[0];
        let merged = lab.s.m.phi(join, lab.s.t.f32);
        lab.s
            .m
            .set_phi(merged, vec![(from_left, left), (from_right, right)]);
        lab.store(join, &[fields[0], fields[1], fields[2], merged]);
        lab.s.m.terminate(join, Term::Ret);
        let context = OptContext {
            is_mesh: mesh,
            host_wave: 32,
            ..OptContext::default()
        };
        let config = PassConfig {
            certain_sink: certain,
            ..PassConfig::resolve(ALL)
        };
        lab.s.m.run_passes(&config, &context);
        assert!(lab.s.m.verify().is_ok());
        loads_in(&lab.s.m, 0)
    }

    #[test]
    fn the_pipeline_sinks_certain_loads_only_for_a_mesh_shader_that_asks() {
        assert_eq!(piped(true, true), 0);
        assert_eq!(piped(false, true), 1);
        assert_eq!(piped(true, false), 1);
    }

    fn position(module: &Module, number: usize, v: V) -> usize {
        module.blocks[number]
            .body
            .iter()
            .position(|&identifier| V::Inst(identifier) == v)
            .unwrap()
    }

    #[test]
    fn share_only_matching_backedge_operands() {
        use super::super::{Bin, hot4k::XorPlacement};
        for another in [true, false] {
            let mut lab = lab();
            let [record, header, content, latch, exit] = [
                lab.s.entry,
                lab.s.m.new_block(),
                lab.s.m.new_block(),
                lab.s.m.new_block(),
                lab.s.m.new_block(),
            ];
            let x = lab.thread(header);
            let y = lab.thread(header);
            let m = &mut lab.s.m;
            let test = m.cmp(content, pred::EQ, x, y);
            let xor = m.bin(latch, Bin::Xor, if another { lab.zero } else { y }, x);
            m.terminate(record, Term::Br(header));
            m.terminate(header, Term::Br(content));
            m.terminate(content, Term::CondBr(test, exit, latch));
            m.terminate(latch, Term::Br(header));
            m.terminate(exit, Term::Ret);
            assert_eq!(m.share_latch_xor(XorPlacement::End), !another);
            assert!(m.well_formed().is_ok());
            if another {
                assert!(
                    matches!(m.op_of(test), Some(Op::Cmp(pred::EQ, a, b)) if (*a, *b) == (x, y))
                );
            } else {
                assert!(position(m, header, xor) > position(m, header, y));
                assert!(
                    matches!(m.op_of(test), Some(Op::Cmp(pred::EQ, a, b)) if *a == xor && *b == lab.zero)
                );
            }
        }
    }

    #[test]
    fn local_arithmetic_respects_effects_and_preserves_order_at_a_shared_use() {
        use super::super::Bin;

        let mut lab = lab();
        let this_entry = lab.s.entry;
        let load = lab.load(this_entry, lab.zero);
        let field = lab.fields(this_entry, load, 1)[0];
        let neg_zero = lab.s.m.f32(0x8000_0000);
        let nan = lab.s.m.f32(0x7fc0_1234);
        let x = lab.s.m.bin(this_entry, Bin::Add, field, neg_zero);
        let y = lab.s.m.bin(this_entry, Bin::Mul, x, nan);
        let marker = lab.thread(this_entry);
        lab.store(this_entry, &[field]);
        let write = V::Inst(*lab.s.m.blocks[this_entry].body.last().unwrap());
        let following = lab.load(this_entry, lab.zero);
        for _ in 0..80 {
            lab.thread(this_entry);
        }
        let consumer = lab.magnitude(this_entry, y);
        lab.store(this_entry, &[consumer]);
        lab.s.m.terminate(this_entry, Term::Ret);
        let m = &mut lab.s.m;
        m.local_arithmetic(0);
        assert!(m.well_formed().is_ok());
        let order = [load, marker, field, x, y, write, following, consumer];
        assert!(
            order
                .windows(2)
                .all(|pair| position(m, this_entry, pair[0]) < position(m, this_entry, pair[1]))
        );
        assert!(
            matches!(m.op_of(x), Some(Op::Bin(Bin::Add, a, k, 0)) if *a == field && *k == neg_zero)
        );
        assert!(matches!(m.op_of(y), Some(Op::Bin(Bin::Mul, a, k, 0)) if *a == x && *k == nan));
    }

    #[test]
    fn local_loads_stop_at_the_first_consumer_and_keep_their_address() {
        for padding in [0, 8, 48, usize::MAX] {
            let mut lab = lab();
            let this_entry = lab.s.entry;
            let address = lab.thread(this_entry);
            let load = lab.load(this_entry, address);
            let field = lab.fields(this_entry, load, 1)[0];
            for _ in 0..80 {
                lab.thread(this_entry);
            }
            let first = lab.magnitude(this_entry, field);
            let latest = lab.magnitude(this_entry, field);
            lab.store(this_entry, &[first, latest]);
            lab.s.m.terminate(this_entry, Term::Ret);
            let earlier = position(&lab.s.m, this_entry, load);
            lab.s.m.local_loads(padding);
            let m = &lab.s.m;
            assert!(m.well_formed().is_ok());
            let later = position(m, this_entry, load);
            assert!(position(m, this_entry, address) < later);
            assert!(later < position(m, this_entry, field));
            assert!(position(m, this_entry, field) < position(m, this_entry, first));
            if padding == usize::MAX {
                assert_eq!(later, earlier);
            } else {
                assert!(later > earlier);
            }
        }
    }

    #[test]
    fn local_loads_cannot_cross_writes_or_escape_a_small_block() {
        for total in [0, 80] {
            let mut lab = lab();
            let this_entry = lab.s.entry;
            let load = lab.load(this_entry, lab.zero);
            let field = lab.fields(this_entry, load, 1)[0];
            let marker = lab.thread(this_entry);
            let fill = lab.s.m.f32(1.0f32.to_bits());
            lab.store(this_entry, &[fill]);
            let write = V::Inst(*lab.s.m.blocks[this_entry].body.last().unwrap());
            for _ in 0..total {
                lab.thread(this_entry);
            }
            lab.store(this_entry, &[field]);
            lab.s.m.terminate(this_entry, Term::Ret);
            let earlier = lab.s.m.blocks[this_entry].body.clone();
            lab.s.m.local_loads(0);
            let m = &lab.s.m;
            assert!(m.well_formed().is_ok());
            assert!(position(m, this_entry, load) < position(m, this_entry, write));
            if total == 0 {
                assert_eq!(earlier, m.blocks[this_entry].body);
            } else {
                assert!(position(m, this_entry, marker) < position(m, this_entry, load));
            }
        }
    }
}
