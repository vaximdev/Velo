use crate::emit;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::mem;
use std::sync::OnceLock;

use crate::det::{HashMap, HashSet};

use super::cbv_remat::{can_revisit_without, is_immutable_host_cbv_handle};
use super::pressure::{HALF_REG, Pressure, natural_loops};
use super::*;

mod measured;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecomputeConfig {
    pub loads: bool,
    pub max_nodes: usize,
    pub max_sites: usize,
    pub min_cross: usize,
    pub hot: usize,
}

impl RecomputeConfig {
    pub(crate) fn parse(contents: &str) -> Option<Self> {
        let mut it = contents
            .trim()
            .split(':')
            .map(|item| item.trim().parse::<usize>());
        let mut following = || it.next()?.ok();
        let config = Self {
            loads: following()? != 0,
            max_nodes: following()?,
            max_sites: following()?,
            min_cross: following()?,
            hot: following()?,
        };
        (config.max_nodes != 0 && config.max_sites != 0 && config.min_cross != 0).then_some(config)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    Tables,
    TablesWide,
    Lanes,
    LanesWide,
    LanesFar,
    LanesPeak,
}

impl Reach {
    pub(crate) const fn config(self) -> RecomputeConfig {
        let (loads, maximum_nodes, maximum_sites, minimum_cross, hot) = match self {
            Self::Tables => (false, 12, 8, 4, 96),
            Self::TablesWide => (false, 12, 32, 2, 64),
            Self::Lanes => (true, 12, 8, 4, 64),
            Self::LanesWide => (true, 16, 32, 2, 64),
            Self::LanesFar => (true, 32, 64, 1, 48),
            Self::LanesPeak => (true, 8, 4, 8, 128),
        };
        RecomputeConfig {
            loads,
            max_nodes: maximum_nodes,
            max_sites: maximum_sites,
            min_cross: minimum_cross,
            hot,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecomputeSwitch {
    Off,
    Measured,
    Everywhere(RecomputeConfig),
}

impl RecomputeSwitch {
    pub(crate) fn parse(contents: Option<&str>) -> Self {
        let Some(raw_value) = contents.map(str::trim) else {
            return Self::Measured;
        };
        match raw_value.to_ascii_lowercase().as_str() {
            "" | "auto" | "1" | "on" => Self::Measured,
            _ => RecomputeConfig::parse(raw_value).map_or(Self::Off, Self::Everywhere),
        }
    }

    pub(crate) fn resolve(self, blackwell: bool, digest: u64) -> Option<RecomputeConfig> {
        match self {
            Self::Off => None,
            Self::Measured if blackwell => measured_reach(digest).map(Reach::config),
            Self::Measured => None,
            Self::Everywhere(cfg) => Some(cfg),
        }
    }
}

fn measured_reach(digest: u64) -> Option<Reach> {
    let location = measured::MEASURED
        .binary_search_by_key(&digest, |&(listed, _)| listed)
        .ok()?;
    Some(measured::MEASURED[location].1)
}

pub(crate) fn recompute_config(digest: u64) -> Option<RecomputeConfig> {
    static SWITCH: OnceLock<RecomputeSwitch> = OnceLock::new();
    SWITCH
        .get_or_init(|| RecomputeSwitch::parse(env::var("VELO_USE_RECOMPUTE").ok().as_deref()))
        .resolve(emit::host_blackwell(), digest)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Fixed,
    Alu,
    Handle,
    StaticHandle,
    TableLoad,
    BufferLoad,
    Lane,
}

impl Kind {
    fn aggregate(self) -> bool {
        matches!(self, Self::TableLoad | Self::BufferLoad)
    }
}

struct Plan {
    roots: HashSet<(usize, u32)>,
    clones: HashSet<(usize, u32)>,
}

impl Module {
    fn stores_to_no_resource(&self, effects: &[Effect]) -> bool {
        let reached = self.reached();
        self.blocks
            .iter()
            .enumerate()
            .filter(|&(index, _)| reached[index])
            .all(|(_, block)| {
                block
                    .body
                    .iter()
                    .all(|&this_body| match &self.insts[this_body as usize].op {
                        Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
                        Op::Call(f, _) if effects[*f as usize] == Effect::Writes => matches!(
                            write_kind(&self.funcs[*f as usize]),
                            WriteKind::OutputOnly | WriteKind::Barrier
                        ),
                        _ => true,
                    })
            })
    }

    fn recompute_kinds(&self, pressure: &Pressure, loads: bool) -> Vec<Kind> {
        let mut kinds = vec![Kind::Fixed; self.insts.len()];
        for &item in &pressure.tree.order {
            for &identifier in &self.blocks[item].body {
                kinds[identifier as usize] = self.recompute_kind(identifier, &kinds, loads);
            }
        }
        kinds
    }

    fn recompute_kind(&self, identifier: u32, kinds: &[Kind], loads: bool) -> Kind {
        let instruction = &self.insts[identifier as usize];
        let of = |v: V| match v {
            V::Inst(this_instruction) => Some(kinds[this_instruction as usize]),
            _ => None,
        };
        match &instruction.op {
            Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, ..) => Kind::Fixed,
            Op::Bin(..) if self.int_bits(instruction.ty).is_some() => Kind::Alu,
            Op::Cmp(_, a, _) if self.int_bits(self.type_of(*a)).is_some() => Kind::Alu,
            Op::Select(..) => Kind::Alu,
            Op::Cast(Cast::Trunc | Cast::ZExt | Cast::SExt | Cast::Bitcast, _) => Kind::Alu,
            Op::Extract(agg, _) if of(*agg).is_some_and(Kind::aggregate) => Kind::Lane,
            Op::Call(f, arguments) => {
                let function = &self.funcs[*f as usize];
                let name = function.name.strip_prefix("dx.op.").unwrap_or("");
                let constant = |v: &V| !matches!(v, V::Inst(_));
                match name {
                    "createHandleFromBinding" if arguments.iter().all(constant) => {
                        Kind::StaticHandle
                    }
                    "createHandleFromHeap" if arguments.iter().all(constant) => Kind::StaticHandle,
                    "createHandleFromHeap" => Kind::Handle,
                    "annotateHandle" if !self.store_handles.contains_key(&V::Inst(identifier)) => {
                        match arguments.get(1).copied().and_then(of) {
                            Some(k @ (Kind::StaticHandle | Kind::Handle)) => k,
                            _ => Kind::Fixed,
                        }
                    }
                    _ if name.starts_with("cbufferLoadLegacy.") => {
                        if arguments
                            .get(1)
                            .is_some_and(|&argument| is_immutable_host_cbv_handle(self, argument))
                        {
                            Kind::TableLoad
                        } else {
                            Kind::Fixed
                        }
                    }
                    _ if name.starts_with("rawBufferLoad.") || name.starts_with("bufferLoad.") => {
                        let read_only = arguments
                            .get(1)
                            .and_then(|&argument| self.handle_annotation(argument))
                            .is_some_and(|(props, _)| {
                                props & 0x1000 == 0 && matches!(props & 0xff, 10..=12)
                            });
                        if loads && read_only && function.attr == Some(Attr::ReadOnly) {
                            Kind::BufferLoad
                        } else {
                            Kind::Fixed
                        }
                    }
                    _ if function.attr == Some(Attr::ReadNone)
                        && self.int_bits(instruction.ty).is_some()
                        && ["binary.", "tertiary.", "unaryBits."]
                            .iter()
                            .any(|item| name.starts_with(item)) =>
                    {
                        Kind::Alu
                    }
                    _ => Kind::Fixed,
                }
            }
            _ => Kind::Fixed,
        }
    }

    pub(super) fn split_recomputable(&mut self, config: RecomputeConfig) -> bool {
        if self.blocks.len() < 2 {
            return false;
        }
        let Some(pressure) = Pressure::new(self) else {
            return false;
        };
        let hot = config.hot * HALF_REG;
        let effects = self.effects();
        let kinds = self.recompute_kinds(
            &pressure,
            config.loads && self.stores_to_no_resource(&effects),
        );
        let chosen_plan = self.plan_recompute(&pressure, &kinds, config, hot);
        if chosen_plan.roots.is_empty() {
            return false;
        }
        self.apply_recompute(&chosen_plan);
        self.drop_dead_insts();
        true
    }

    fn plan_recompute(
        &self,
        pressure: &Pressure,
        kinds: &[Kind],
        config: RecomputeConfig,
        hot: usize,
    ) -> Plan {
        let instruction_count = self.insts.len();
        let loops = natural_loops(&pressure.tree);
        let loops_of: Vec<Vec<usize>> = (0..self.blocks.len())
            .map(|index| {
                (0..loops.len())
                    .filter(|&this_index| loops[this_index][index])
                    .collect()
            })
            .collect();
        let mut revisit: HashMap<(usize, usize), bool> = HashMap::default();
        let mut as_often = |definition_b: usize, use_b: usize| -> bool {
            loops_of[use_b]
                .iter()
                .all(|item| loops_of[definition_b].binary_search(item).is_ok())
                && !*revisit
                    .entry((use_b, definition_b))
                    .or_insert_with(|| can_revisit_without(self, use_b, definition_b))
        };

        let mut crossed = vec![0usize; instruction_count];
        for &item in &pressure.tree.order {
            if pressure.peaks[item] >= hot {
                for &this_item in &pressure.live_in[item] {
                    crossed[this_item as usize] += 1;
                }
            }
        }

        let mut closed = vec![false; instruction_count];
        for &item in &pressure.tree.order {
            for &id in &self.blocks[item].body {
                if matches!(kinds[id as usize], Kind::Fixed) {
                    continue;
                }
                let mut everything = true;
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(this_instruction) = v {
                        everything &= closed[this_instruction as usize];
                    }
                });
                closed[id as usize] = everything;
            }
        }

        let mut chosen_plan = Plan {
            roots: HashSet::default(),
            clones: HashSet::default(),
        };
        for &definition_b in &pressure.tree.order {
            for &root in &self.blocks[definition_b].body {
                let kind = kinds[root as usize];
                if matches!(kind, Kind::Fixed | Kind::StaticHandle)
                    || kind.aggregate()
                    || crossed[root as usize] < config.min_cross
                {
                    continue;
                }
                let sites: BTreeSet<usize> = pressure.uses[root as usize]
                    .iter()
                    .filter(|item| item.instruction.is_some() && item.block != definition_b)
                    .map(|item| item.block)
                    .collect();
                if sites.is_empty() || sites.len() > config.max_sites {
                    continue;
                }
                for use_b in sites {
                    if !as_often(definition_b, use_b) {
                        continue;
                    }
                    let mut nodes = Vec::new();
                    if self.plan_chain(
                        pressure,
                        kinds,
                        &closed,
                        config,
                        &chosen_plan,
                        &mut as_often,
                        root,
                        use_b,
                        &mut nodes,
                    ) {
                        chosen_plan.roots.insert((use_b, root));
                        chosen_plan
                            .clones
                            .extend(nodes.into_iter().map(|node| (use_b, node)));
                    }
                }
            }
        }
        chosen_plan
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_chain(
        &self,
        pressure: &Pressure,
        kinds: &[Kind],
        closed: &[bool],
        config: RecomputeConfig,
        chosen_plan: &Plan,
        as_often: &mut impl FnMut(usize, usize) -> bool,
        x: u32,
        use_b: usize,
        nodes: &mut Vec<u32>,
    ) -> bool {
        if nodes.contains(&x) || chosen_plan.clones.contains(&(use_b, x)) {
            return true;
        }
        if nodes.len() >= config.max_nodes {
            return false;
        }
        nodes.push(x);
        let mut operands = Vec::new();
        for_each_operand(&self.insts[x as usize].op, |v| {
            if let V::Inst(instruction) = v
                && !operands.contains(&instruction)
            {
                operands.push(instruction);
            }
        });
        for operand in operands {
            let category = kinds[operand as usize];
            if category == Kind::StaticHandle {
                continue;
            }
            let alive = pressure.live_in[use_b].contains(&operand);
            let prefers_clone = category.aggregate() || closed[operand as usize] || !alive;
            if category != Kind::Fixed
                && prefers_clone
                && as_often(pressure.defs[operand as usize], use_b)
            {
                let mark = nodes.len();
                if self.plan_chain(
                    pressure,
                    kinds,
                    closed,
                    config,
                    chosen_plan,
                    as_often,
                    operand,
                    use_b,
                    nodes,
                ) {
                    continue;
                }
                nodes.truncate(mark);
            }
            if !alive || category.aggregate() {
                return false;
            }
        }
        true
    }

    fn apply_recompute(&mut self, chosen_plan: &Plan) {
        let blocks: BTreeSet<usize> = chosen_plan.roots.iter().map(|&(item, _)| item).collect();
        for use_b in blocks {
            let previous = mem::take(&mut self.blocks[use_b].body);
            let mut content = Vec::with_capacity(previous.len() + 16);
            let mut created: BTreeMap<u32, u32> = BTreeMap::new();
            for identifier in previous {
                let mut desired = Vec::new();
                for_each_operand(&self.insts[identifier as usize].op, |v| {
                    if let V::Inst(instruction) = v
                        && chosen_plan.roots.contains(&(use_b, instruction))
                    {
                        desired.push(instruction);
                    }
                });
                for item in desired {
                    self.recompute_here(chosen_plan, use_b, item, &mut created, &mut content);
                }
                map_operands(&mut self.insts[identifier as usize].op, |v| match v {
                    V::Inst(instruction) if chosen_plan.roots.contains(&(use_b, instruction)) => {
                        V::Inst(created[&instruction])
                    }
                    _ => v,
                });
                content.push(identifier);
            }
            self.blocks[use_b].body = content;
        }
    }

    fn recompute_here(
        &mut self,
        chosen_plan: &Plan,
        use_b: usize,
        x: u32,
        created: &mut BTreeMap<u32, u32>,
        content: &mut Vec<u32>,
    ) -> u32 {
        if let Some(&duplicate) = created.get(&x) {
            return duplicate;
        }
        let mut instruction = self.insts[x as usize].clone();
        let mut inputs = Vec::new();
        for_each_operand(&instruction.op, |v| {
            if let V::Inst(this_instruction) = v
                && chosen_plan.clones.contains(&(use_b, this_instruction))
            {
                inputs.push(this_instruction);
            }
        });
        for input in inputs {
            self.recompute_here(chosen_plan, use_b, input, created, content);
        }
        map_operands(&mut instruction.op, |v| match v {
            V::Inst(this_instruction)
                if chosen_plan.clones.contains(&(use_b, this_instruction)) =>
            {
                V::Inst(created[&this_instruction])
            }
            _ => v,
        });
        let duplicate = self.insts.len() as u32;
        self.insts.push(instruction);
        content.push(duplicate);
        created.insert(x, duplicate);
        duplicate
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;

    const EVERYWHERE: RecomputeConfig = RecomputeConfig {
        loads: true,
        max_nodes: 16,
        max_sites: 8,
        min_cross: 1,
        hot: 0,
    };

    fn calls(m: &Module, block: usize, name: &str) -> usize {
        m.blocks[block]
            .body
            .iter()
            .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == name))
            .count()
    }

    fn bins(m: &Module, block: usize, op: Bin) -> usize {
        m.blocks[block]
            .body
            .iter()
            .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Bin(o, ..) if *o == op))
            .count()
    }

    fn table_word(shader: &mut Shader, block: usize, table: V, lane: u32) -> V {
        let table_row = shader.m.i32(1);
        let data_words = shader.op(
            block,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            shader.t.cbuf_ret,
            59,
            &[table, table_row],
        );
        shader.m.extract(block, data_words, lane)
    }

    fn buffer_word(shader: &mut Shader, block: usize, buffer: V, byte: V) -> V {
        let undef = shader.m.undef(shader.t.i32);
        let bit_mask = shader.m.i8(1);
        let alignment = shader.m.i32(4);
        let result = shader
            .m
            .named_struct("dx.types.ResRet.i32", vec![shader.t.i32; 5]);
        let raw_value = shader.op(
            block,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            result,
            139,
            &[buffer, byte, undef, bit_mask, alignment],
        );
        shader.m.extract(block, raw_value, 0)
    }

    fn buffer_store(shader: &mut Shader, block: usize, buffer: V, data_word: V) {
        let zero = shader.m.i32(0);
        let undef = shader.m.undef(shader.t.i32);
        let bit_mask = shader.m.i8(1);
        let alignment = shader.m.i32(4);
        shader.op(
            block,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            shader.t.void,
            140,
            &[
                buffer, zero, undef, data_word, undef, undef, undef, bit_mask, alignment,
            ],
        );
    }

    fn output(shader: &mut Shader, block: usize, data_word: V) {
        let zero = shader.m.i32(0);
        let column = shader.m.i8(0);
        shader.op(
            block,
            "storeOutput.i32",
            Attr::NoUnwind,
            shader.t.void,
            5,
            &[zero, zero, column, data_word],
        );
    }

    fn thread(shader: &mut Shader, block: usize) -> V {
        let zero = shader.m.i32(0);
        shader.op(
            block,
            "threadId.i32",
            Attr::ReadNone,
            shader.t.i32,
            93,
            &[zero],
        )
    }

    fn table_indexed_buffer(shader: &mut Shader, block: usize, table: V) -> V {
        let data_word = table_word(shader, block, table, 2);
        let bit_mask = shader.m.i32(0x1fff_ffff);
        let index = shader.m.bin(block, Bin::And, data_word, bit_mask);
        shader.heap_handle(block, index, false, false, (11, 0))
    }

    #[test]
    fn parses_the_five_fields_and_rejects_empty_budgets() {
        assert_eq!(
            RecomputeConfig::parse("1:16:32:2:64"),
            Some(RecomputeConfig {
                loads: true,
                max_nodes: 16,
                max_sites: 32,
                min_cross: 2,
                hot: 64
            })
        );
        assert_eq!(
            RecomputeConfig::parse("0:12:8:4:96").map(|c| c.loads),
            Some(false)
        );
        assert_eq!(RecomputeConfig::parse("1:0:8:4:96"), None);
        assert_eq!(RecomputeConfig::parse("1:12:0:4:96"), None);
        assert_eq!(RecomputeConfig::parse("1:12:8:0:96"), None);
        assert_eq!(RecomputeConfig::parse("1:12:8:4"), None);
        assert_eq!(RecomputeConfig::parse("on"), None);
    }

    #[test]
    fn switch_defaults_to_the_measured_table_and_takes_one_setting_for_every_program() {
        for unset in [None, Some(""), Some("auto"), Some("1"), Some(" ON ")] {
            assert_eq!(
                RecomputeSwitch::parse(unset),
                RecomputeSwitch::Measured,
                "{unset:?}"
            );
        }
        for off in ["0", "off", "false", "no", "1:2"] {
            assert_eq!(
                RecomputeSwitch::parse(Some(off)),
                RecomputeSwitch::Off,
                "{off}"
            );
        }
        assert_eq!(
            RecomputeSwitch::parse(Some("1:16:32:2:64")),
            RecomputeSwitch::Everywhere(Reach::LanesWide.config())
        );
    }

    #[test]
    fn measured_table_is_strictly_ascending() {
        assert!(!measured::MEASURED.is_empty());
        assert!(
            measured::MEASURED
                .windows(2)
                .all(|pair| pair[0].0 < pair[1].0)
        );
    }

    #[test]
    fn measured_programs_get_their_reach_on_blackwell() {
        for &(digest, reach) in measured::MEASURED {
            assert_eq!(
                RecomputeSwitch::Measured.resolve(true, digest),
                Some(reach.config()),
                "{digest:#018x}"
            );
        }
    }

    #[test]
    fn unmeasured_programs_keep_their_lowering_on_blackwell() {
        let listed = |digest| measured::MEASURED.iter().any(|&(item, _)| item == digest);
        for digest in [0, u64::MAX, measured::MEASURED[0].0 + 1] {
            assert!(!listed(digest));
            assert_eq!(
                RecomputeSwitch::Measured.resolve(true, digest),
                None,
                "{digest:#018x}"
            );
        }
    }

    #[test]
    fn measured_programs_keep_their_lowering_away_from_blackwell() {
        for &(digest, _) in measured::MEASURED {
            assert_eq!(
                RecomputeSwitch::Measured.resolve(false, digest),
                None,
                "{digest:#018x}"
            );
        }
    }

    #[test]
    fn off_switch_overrides_the_measured_table() {
        let (digest, _) = measured::MEASURED[0];
        assert_eq!(RecomputeSwitch::Off.resolve(true, digest), None);
    }

    #[test]
    fn one_setting_reaches_unmeasured_programs_on_any_host() {
        let cfg = Reach::Tables.config();
        for blackwell in [false, true] {
            assert_eq!(
                RecomputeSwitch::Everywhere(cfg).resolve(blackwell, 0),
                Some(cfg)
            );
        }
    }

    #[test]
    fn rebuilds_a_table_word_heap_handle_at_its_far_use() {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let far = shader.m.new_block();
        let table = shader.flat_table_handle(0, 4);
        let buffer = table_indexed_buffer(&mut shader, record, table);
        shader.m.terminate(record, Term::Br(far));
        let zero = shader.m.i32(0);
        let data_word = buffer_word(&mut shader, far, buffer, zero);
        output(&mut shader, far, data_word);
        shader.m.terminate(far, Term::Ret);

        assert!(shader.m.split_recomputable(EVERYWHERE));
        assert!(shader.m.well_formed().is_ok());
        for name in ["dx.op.createHandleFromHeap", "dx.op.cbufferLoadLegacy.i32"] {
            assert_eq!(calls(&shader.m, record, name), 0, "{name}");
            assert_eq!(calls(&shader.m, far, name), 1, "{name}");
        }
        assert_eq!(
            (
                bins(&shader.m, record, Bin::And),
                bins(&shader.m, far, Bin::And)
            ),
            (0, 1)
        );
    }

    #[test]
    fn shares_one_rebuilt_chain_between_the_users_of_a_block() {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let far = shader.m.new_block();
        let table = shader.flat_table_handle(0, 4);
        let buffer = table_indexed_buffer(&mut shader, record, table);
        shader.m.terminate(record, Term::Br(far));
        let zero = shader.m.i32(0);
        let four = shader.m.i32(4);
        let first = buffer_word(&mut shader, far, buffer, zero);
        let second = buffer_word(&mut shader, far, buffer, four);
        let both = shader.m.bin(far, Bin::Xor, first, second);
        output(&mut shader, far, both);
        shader.m.terminate(far, Term::Ret);

        assert!(shader.m.split_recomputable(EVERYWHERE));
        assert!(shader.m.well_formed().is_ok());
        assert_eq!(calls(&shader.m, far, "dx.op.createHandleFromHeap"), 1);
        assert_eq!(calls(&shader.m, far, "dx.op.rawBufferLoad.i32"), 2);
    }

    #[test]
    fn leaves_a_guest_constant_buffer_word_where_it_was_read() {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let far = shader.m.new_block();
        let guest = shader.root_cbv_handle(0);
        let data_word = table_word(&mut shader, record, guest, 2);
        let bit_mask = shader.m.i32(0x1fff_ffff);
        let index = shader.m.bin(record, Bin::And, data_word, bit_mask);
        shader.m.terminate(record, Term::Br(far));
        let mixed = shader.m.bin(far, Bin::Xor, index, data_word);
        output(&mut shader, far, mixed);
        shader.m.terminate(far, Term::Ret);

        assert!(shader.m.split_recomputable(EVERYWHERE));
        assert!(shader.m.well_formed().is_ok());
        let load = "dx.op.cbufferLoadLegacy.i32";
        assert_eq!(
            (calls(&shader.m, record, load), calls(&shader.m, far, load)),
            (1, 0)
        );
        assert_eq!(
            (
                bins(&shader.m, record, Bin::And),
                bins(&shader.m, far, Bin::And)
            ),
            (0, 1)
        );
    }

    #[test]
    fn keeps_a_chain_out_of_a_loop_its_definition_is_not_in() {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let [header, exit] = std::array::from_fn(|_| shader.m.new_block());
        let table = shader.flat_table_handle(0, 4);
        let buffer = table_indexed_buffer(&mut shader, record, table);
        shader.m.terminate(record, Term::Br(header));
        let zero = shader.m.i32(0);
        let four = shader.m.i32(4);
        let finish = shader.m.i32(64);
        let location = shader.m.phi(header, shader.t.i32);
        let data_word = buffer_word(&mut shader, header, buffer, location);
        output(&mut shader, header, data_word);
        let following = shader.m.bin(header, Bin::Add, location, four);
        shader
            .m
            .set_phi(location, vec![(zero, record), (following, header)]);
        let more = shader.m.cmp(header, pred::IULT, following, finish);
        shader.m.terminate(header, Term::CondBr(more, header, exit));
        shader.m.terminate(exit, Term::Ret);

        assert!(!shader.m.split_recomputable(EVERYWHERE));
        assert_eq!(calls(&shader.m, record, "dx.op.createHandleFromHeap"), 1);
    }

    fn far_buffer_lane(reads: bool, stores: bool, writable_source: bool) -> (Shader, usize, usize) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let far = shader.m.new_block();
        let source = if writable_source {
            shader.root_uav_handle(2)
        } else {
            shader.root_srv_handle(1)
        };
        let zero = shader.m.i32(0);
        let lane = buffer_word(&mut shader, record, source, zero);
        shader.m.terminate(record, Term::Br(far));
        let four = shader.m.i32(4);
        let near = buffer_word(&mut shader, far, source, four);
        let running_sum = shader.m.bin(far, Bin::Add, lane, near);
        if stores {
            let target = shader.root_uav_handle(3);
            buffer_store(&mut shader, far, target, running_sum);
        } else {
            output(&mut shader, far, running_sum);
        }
        shader.m.terminate(far, Term::Ret);
        let modified = shader.m.split_recomputable(RecomputeConfig {
            loads: reads,
            ..EVERYWHERE
        });
        assert!(shader.m.well_formed().is_ok());
        let load = "dx.op.rawBufferLoad.i32";
        assert_eq!(calls(&shader.m, record, load), usize::from(!modified));
        assert_eq!(calls(&shader.m, far, load), 1 + usize::from(modified));
        (shader, record, far)
    }

    #[test]
    fn reads_a_buffer_lane_again_at_its_far_use_in_a_program_without_stores() {
        let (s, record, far) = far_buffer_lane(true, false, false);
        assert_eq!(calls(&s.m, far, "dx.op.rawBufferLoad.i32"), 2);
        assert_eq!(calls(&s.m, record, "dx.op.rawBufferLoad.i32"), 0);
    }

    #[test]
    fn keeps_buffer_lanes_when_the_program_stores_to_a_resource() {
        let (s, record, _) = far_buffer_lane(true, true, false);
        assert_eq!(calls(&s.m, record, "dx.op.rawBufferLoad.i32"), 1);
    }

    #[test]
    fn keeps_buffer_lanes_read_through_a_writable_view() {
        let (s, record, _) = far_buffer_lane(true, false, true);
        assert_eq!(calls(&s.m, record, "dx.op.rawBufferLoad.i32"), 1);
    }

    #[test]
    fn keeps_buffer_lanes_when_reads_are_not_asked_for() {
        let (s, record, _) = far_buffer_lane(false, false, false);
        assert_eq!(calls(&s.m, record, "dx.op.rawBufferLoad.i32"), 1);
    }

    #[test]
    fn never_copies_float_arithmetic() {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let far = shader.m.new_block();
        let single = shader.m.f32(1.0f32.to_bits());
        let root = shader.op(
            record,
            "unary.f32",
            Attr::ReadNone,
            shader.t.f32,
            24,
            &[single],
        );
        let running_sum = shader.m.bin(record, Bin::Add, root, root);
        shader.m.terminate(record, Term::Br(far));
        let product = shader.m.bin(far, Bin::Mul, running_sum, root);
        let zero = shader.m.i32(0);
        let column = shader.m.i8(0);
        shader.op(
            far,
            "storeOutput.f32",
            Attr::NoUnwind,
            shader.t.void,
            5,
            &[zero, zero, column, product],
        );
        shader.m.terminate(far, Term::Ret);

        assert!(!shader.m.split_recomputable(EVERYWHERE));
        assert_eq!(
            (
                bins(&shader.m, record, Bin::Add),
                bins(&shader.m, far, Bin::Add)
            ),
            (1, 0)
        );
    }

    fn far_masked_thread(leaf_used_far: bool) -> (Shader, usize, usize, bool) {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let far = shader.m.new_block();
        let leaf = thread(&mut shader, record);
        let bit_mask = shader.m.i32(0xff);
        let masked = shader.m.bin(record, Bin::And, leaf, bit_mask);
        shader.m.terminate(record, Term::Br(far));
        let data_word = if leaf_used_far {
            shader.m.bin(far, Bin::Xor, masked, leaf)
        } else {
            shader.m.bin(far, Bin::Xor, masked, bit_mask)
        };
        output(&mut shader, far, data_word);
        shader.m.terminate(far, Term::Ret);
        let modified = shader.m.split_recomputable(EVERYWHERE);
        assert!(shader.m.well_formed().is_ok());
        (shader, record, far, modified)
    }

    #[test]
    fn recomputes_integer_math_from_a_leaf_already_live_at_the_use() {
        let (s, record, far, modified) = far_masked_thread(true);
        assert!(modified);
        assert_eq!(
            (bins(&s.m, record, Bin::And), bins(&s.m, far, Bin::And)),
            (0, 1)
        );
    }

    #[test]
    fn never_stretches_a_leaf_to_reach_the_use() {
        let (s, record, far, modified) = far_masked_thread(false);
        assert!(!modified);
        assert_eq!(
            (bins(&s.m, record, Bin::And), bins(&s.m, far, Bin::And)),
            (1, 0)
        );
    }

    #[test]
    fn keeps_the_original_for_a_merge_and_recomputes_for_the_far_block() {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let [far, join] = std::array::from_fn(|_| shader.m.new_block());
        let leaf = thread(&mut shader, record);
        let bit_mask = shader.m.i32(0xff);
        let masked = shader.m.bin(record, Bin::And, leaf, bit_mask);
        let odd = shader.m.cmp(record, pred::IULT, leaf, bit_mask);
        shader.m.terminate(record, Term::CondBr(odd, far, join));
        let mixed = shader.m.bin(far, Bin::Xor, masked, leaf);
        shader.m.terminate(far, Term::Br(join));
        let merged = shader.m.phi(join, shader.t.i32);
        shader
            .m
            .set_phi(merged, vec![(masked, record), (mixed, far)]);
        output(&mut shader, join, merged);
        shader.m.terminate(join, Term::Ret);

        assert!(shader.m.split_recomputable(EVERYWHERE));
        assert!(shader.m.well_formed().is_ok());
        assert_eq!(
            (
                bins(&shader.m, record, Bin::And),
                bins(&shader.m, far, Bin::And)
            ),
            (1, 1)
        );
    }

    #[test]
    fn keeps_a_handle_that_carries_store_provenance() {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let far = shader.m.new_block();
        let table = shader.flat_table_handle(0, 4);
        let data_word = table_word(&mut shader, record, table, 2);
        let target = shader.heap_handle(record, data_word, false, false, (11 | 0x1000, 0));
        shader
            .m
            .note_store_handle(target, crate::emit::StoreProvenance::no_stores());
        let value = thread(&mut shader, record);
        shader.m.terminate(record, Term::Br(far));
        buffer_store(&mut shader, far, target, value);
        shader.m.terminate(far, Term::Ret);

        assert!(!shader.m.split_recomputable(EVERYWHERE));
        assert_eq!(calls(&shader.m, record, "dx.op.annotateHandle"), 2);
    }

    #[test]
    fn stays_idle_below_the_pressure_floor() {
        let mut shader = Shader::new(false);
        let record = shader.entry;
        let far = shader.m.new_block();
        let table = shader.flat_table_handle(0, 4);
        let buffer = table_indexed_buffer(&mut shader, record, table);
        shader.m.terminate(record, Term::Br(far));
        let zero = shader.m.i32(0);
        let data_word = buffer_word(&mut shader, far, buffer, zero);
        output(&mut shader, far, data_word);
        shader.m.terminate(far, Term::Ret);

        assert!(!shader.m.split_recomputable(RecomputeConfig {
            hot: 64,
            ..EVERYWHERE
        }));
        assert_eq!(calls(&shader.m, record, "dx.op.createHandleFromHeap"), 1);
    }

    #[test]
    fn leaves_a_value_used_in_more_far_blocks_than_the_site_budget() {
        let build = |maximum_sites| {
            let mut shader = Shader::new(false);
            let record = shader.entry;
            let [left, right] = std::array::from_fn(|_| shader.m.new_block());
            let leaf = thread(&mut shader, record);
            let bit_mask = shader.m.i32(0xff);
            let masked = shader.m.bin(record, Bin::And, leaf, bit_mask);
            let low = shader.m.cmp(record, pred::IULT, leaf, bit_mask);
            shader.m.terminate(record, Term::CondBr(low, left, right));
            for side in [left, right] {
                let mixed = shader.m.bin(side, Bin::Xor, masked, leaf);
                output(&mut shader, side, mixed);
                shader.m.terminate(side, Term::Ret);
            }
            let modified = shader.m.split_recomputable(RecomputeConfig {
                max_sites: maximum_sites,
                ..EVERYWHERE
            });
            assert!(shader.m.well_formed().is_ok());
            (modified, bins(&shader.m, record, Bin::And))
        };
        assert_eq!(build(2), (true, 0));
        assert_eq!(build(1), (false, 1));
    }

    #[test]
    fn gives_up_on_a_chain_longer_than_the_node_budget() {
        let build = |maximum_nodes| {
            let mut shader = Shader::new(false);
            let record = shader.entry;
            let far = shader.m.new_block();
            let table = shader.flat_table_handle(0, 4);
            let data_word = table_word(&mut shader, record, table, 2);
            shader.m.terminate(record, Term::Br(far));
            let single = shader.m.i32(1);
            let following = shader.m.bin(far, Bin::Add, data_word, single);
            output(&mut shader, far, following);
            shader.m.terminate(far, Term::Ret);
            let modified = shader.m.split_recomputable(RecomputeConfig {
                max_nodes: maximum_nodes,
                ..EVERYWHERE
            });
            assert!(shader.m.well_formed().is_ok());
            (
                modified,
                calls(&shader.m, record, "dx.op.cbufferLoadLegacy.i32"),
            )
        };
        assert_eq!(build(2), (true, 0));
        assert_eq!(build(1), (false, 1));
    }
}
