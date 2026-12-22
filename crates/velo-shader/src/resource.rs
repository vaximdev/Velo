//! Resource tracking (decision 0003): where each descriptor a program uses
//! comes from, in terms of the root signature.
//!
//! Root parameters arrive in user SGPRs ([`RootParam`]): a descriptor table
//! as the 32-bit heap address of its range (the code sets the high half to
//! 0), a root descriptor as a 64-bit buffer address, root constants as
//! themselves. A root signature with dynamic resources (SM 6.6) adds the
//! 32-bit base addresses of both heaps; a descriptor is then loaded from
//! one of them at an index the code computes (from a root constant, say). The code loads table descriptors from heap memory with
//! `s_load_dword*`, and builds a buffer descriptor around a root
//! descriptor's address itself. Each descriptor operand and each scalar
//! memory address is traced through the SSA values back to those
//! parameters, by data flow: copies, phis that agree, and additions.

use crate::ShaderError;
use crate::bvh::DESCRIPTOR_TYPE;
use crate::emit::sites;
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir;
use crate::ir::{EXEC, Exit, Inst, Program, Reg, Value};
use crate::native::{HwStage, RootParam, RootType};
use crate::structure::{Bool, LaneExit, Meets, Structured};
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::iter;
use std::mem;

/// An instruction: block and index in [`crate::ir::Block::insts`].
pub type Site = (usize, usize);

/// A byte address: a root parameter's, plus a constant and at most one
/// value the program computes (an index times a stride, say).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    /// Index into the layout, or [`CODE`].
    pub param: usize,
    /// Added modulo 2^32 (with carry into the high half of a root
    /// descriptor's address).
    pub offset: u32,
    pub dynamic: Option<Value>,
}

/// [`Address::param`] of the program's own code: a constant table the
/// compiler appends after the code and reads through `s_getpc_b64`; the
/// offset is then the byte offset in the code.
pub const CODE: usize = usize::MAX;

/// [`Address::param`] of title memory at an address no root parameter
/// gives: one the code computes from root constants, reads out of a
/// descriptor or loads from other memory (compute programs only: the
/// ray-tracing structure builder and the programs that walk its
/// structures). Offset and computed term are not used: lowering takes the
/// 64-bit address from the instruction's operands.
pub const MEMORY: usize = usize::MAX - 1;

/// The reasons an address traces to no root parameter for which the
/// address is then taken as it stands ([`MEMORY`]).
const RAW: [&str; 5] = [
    "an address not from a root parameter",
    "an address from a root parameter that is no address",
    "an address in an SGPR that is no root parameter",
    "an address loaded from memory",
    "an address from a phi",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Dwords `first..` of what the scalar load at `load` reads (see
    /// [`Resources::scalar`] for its address).
    Loaded { load: Site, first: u8 },
    /// A buffer descriptor built around an address: `bits` OR-ed into
    /// dword 1 (stride, swizzle), dwords 2 and 3 as given.
    Built {
        address: Address,
        bits: u32,
        words: [u32; 2],
    },
    /// Fixed in the code (an immediate sampler, say).
    Constant(Vec<u32>),
    /// Chosen by control flow: one source per predecessor of `block`, in
    /// [`crate::ir::Block::preds`] order.
    Phi { block: usize, args: Vec<Source> },
    /// Chosen by SCC (`scc`, the value an `s_cselect` or `s_cmov` of each
    /// dword reads): the source when it is set, then when it is clear.
    Select { scc: Value, args: Vec<Source> },
    /// Dwords `first..` of what the vector load at `load` (`global_load_*`)
    /// reads, each lane at its own address (see [`Resources::scalar`]); the
    /// dwords past that load come from loads of the bytes that follow. A
    /// descriptor that differs between lanes.
    Fetched { load: Site, first: u8 },
    /// Picked per lane by `v_cndmask_b32` reading the lane mask whose low
    /// dword is `mask`: the source where the lane's bit is set, then where it
    /// is clear.
    Lanes { mask: Value, args: Vec<Source> },
    /// Per-lane dwords chosen by control flow (VGPRs joined where lanes
    /// that took different paths meet): one source per predecessor of
    /// `block`, in [`crate::ir::Block::preds`] order, `None` on an edge no
    /// lane that accesses the descriptor takes. A descriptor that differs
    /// between lanes.
    LanePhi {
        block: usize,
        args: Vec<Option<Source>>,
    },
}

impl Source {
    /// The sources this one picks from (itself unless a phi).
    pub fn leaves(&self) -> Vec<&Source> {
        match self {
            Source::Phi {
                args: arguments, ..
            }
            | Source::Select {
                args: arguments, ..
            }
            | Source::Lanes {
                args: arguments, ..
            } => arguments.iter().flat_map(Source::leaves).collect(),
            Source::LanePhi {
                args: arguments, ..
            } => arguments
                .iter()
                .flatten()
                .flat_map(Source::leaves)
                .collect(),
            s => vec![s],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Image, buffer or `s_buffer_load` resource.
    Resource,
    Sampler,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptor {
    pub site: Site,
    pub role: Role,
    pub source: Source,
}

/// A view-heap descriptor whose byte address can be evaluated when binding
/// the draw, using a table base and a root constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootIndexedView {
    pub table_slot: u8,
    pub constant_slot: u8,
    pub constant_dword: u32,
    pub byte_offset: u32,
    pub shift: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resources {
    /// Every scalar memory access by address (`s_load_*`, `s_store_*`), and
    /// every global memory access (`global_*`, the dynamic term per lane).
    pub scalar: Vec<(Site, Address)>,
    pub descriptors: Vec<Descriptor>,
    /// Direct descriptor sources with a draw-evaluable index.
    pub root_indexed_views: Vec<RootIndexedView>,
    pub(crate) root_indexed_sites: Vec<Site>,
    /// User SGPRs holding root parameters: value on entry, layout index,
    /// dword within the parameter.
    pub params: Vec<(Value, usize, u32)>,
    /// Scalar loads of one descriptor the code keeps per lane in VGPRs
    /// ([`Tracer::lane_copies`]): they read one address, so their dwords
    /// stand in for each other.
    pub lane_copied: Vec<Site>,
    pub waterfall: Waterfall,
    /// Every `image_bvh_intersect_ray` and `image_bvh64_intersect_ray`: where
    /// its nodes are.
    pub bvh: Vec<(Site, BvhNodes)>,
}

/// Where a ray-tracing node test ([`crate::bvh`]) reads its nodes. Its
/// descriptor operand names a range of memory, not a texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BvhNodes {
    /// A buffer of the host: the descriptor is loaded from a table (it is
    /// among [`Resources::descriptors`]), and node pointers count from the
    /// buffer's start. Its flags are not known to the shader: boxes are
    /// sorted and triangles return barycentrics, as every descriptor
    /// the title builds asks.
    Resource,
    /// Title memory by address: the code makes the descriptor from numbers
    /// (the title: the whole address space, or one structure's address in
    /// dword 0). Dwords 1 and 3, which hold its flags.
    Memory { word1: u32, word3: u32 },
}

/// Waterfall loops over descriptors that differ between lanes: each pass
/// reads the first active lane's descriptor with `v_readfirstlane_b32`,
/// compares it with every lane's own (`v_cmp_eq`), and runs the access with
/// the lanes that match. Their accesses take each lane's own descriptor
/// ([`Source::Fetched`], [`Source::Lanes`]), so the first lane's dwords are
/// each lane's own too: the compares hold in every lane and one pass serves
/// all lanes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Waterfall {
    /// The compares, true in every lane.
    pub compares: Vec<Site>,
    /// The `v_readfirstlane_b32` results they compare, each the lane's own
    /// source dword.
    pub reads: Vec<Value>,
    /// Descriptor loads at a table offset among `reads` (the console
    /// compiler's form): each lane loads its own entry.
    pub loads: Vec<Site>,
}

/// Traces every descriptor and scalar address of `p`, which runs as
/// `stage`, to the root parameters in `layout`. Fails on the first one it
/// cannot trace. `lanes`, `p` as one lane runs it, tells which paths the
/// lanes that access a per-lane descriptor took and which writes they ran;
/// without it, per-lane descriptors chosen by control flow are refused and
/// per-lane writes are taken to run in every lane.
pub fn track(
    program: &Program,
    layout: &[RootParam],
    stage: HwStage,
    lanes: Option<&Structured>,
) -> Result<Resources, ShaderError> {
    let _zone = velo_tracy::zone!("shader: resource tracking");
    let tracer = Tracer::new(program, layout, stage, lanes)?;
    let mut resources = Resources {
        params: program
            .inputs
            .iter()
            .filter_map(|&(register, item)| {
                let (parameter, dword) = tracer.param_of(register)?;
                Some((item, parameter, dword))
            })
            .collect(),
        ..Resources::default()
    };
    // Group accesses in the same loop so a shared mask can select several
    // descriptors together.
    let mut first_lane_at = BTreeMap::<usize, (Vec<usize>, Vec<Value>)>::new();
    let mut copied_samplers = Vec::new();
    // The console compiler's waterfall reads the first lane's table offset
    // and loads that entry: accesses, offset reads and loads by block.
    let mut offset_at = BTreeMap::<usize, (Vec<usize>, Vec<Value>, Vec<Site>)>::new();
    for (index, block) in program.blocks.iter().enumerate() {
        tracer.at.set(Some(index));
        for (this_index, instruction) in block.insts.iter().enumerate() {
            let site = (index, this_index);
            let fail = |subject| ShaderError::Unsupported {
                offset: instruction.machine.offset,
                what: subject,
            };
            let mut first_lane = Vec::new();
            let mut displacement = Vec::new();
            let mut descriptor = |operand: &Operand, role| -> Result<(), ShaderError> {
                let source = tracer
                    .descriptor(instruction, operand, site)
                    .map_err(fail)?;
                if let Some(reads) = tracer.first_lane_words(instruction, operand) {
                    if !tracer.kept_per_lane(instruction, operand) {
                        first_lane.extend(reads);
                    } else if role == Role::Sampler && reads.len() == 4 {
                        // The sampler handle comes from the already resolved load,
                        // but its four machine dwords may still steer a waterfall.
                        copied_samplers.push((site, reads));
                    }
                }
                if let Source::Loaded { load, .. } = source
                    && resources
                        .scalar
                        .iter()
                        .any(|this_scalar| this_scalar.0 == load)
                    && let Some(v) = tracer.first_lane_offset(load)
                {
                    displacement.push((v, load));
                }
                resources
                    .descriptors
                    .push(Descriptor { site, role, source });
                Ok(())
            };
            match &instruction.fields {
                Fields::Image { rsrc, .. } if instruction.name().starts_with("image_bvh") => {
                    // The ray and node test names no texture. A descriptor
                    // whose flag dwords the code sets as numbers and whose
                    // type is a ray-tracing structure is a range of title
                    // memory (the title: all of it, or from one structure's
                    // address on), and the node's address is among the
                    // operands; any other descriptor must be a resource of
                    // the host.
                    let data_word = |number: u8| match *rsrc {
                        Operand::Scalar { code, dwords } if number < dwords => instruction
                            .read(Reg::S(code + number))
                            .map(|this_instruction| tracer.origin(this_instruction)),
                        _ => None,
                    };
                    match (data_word(1), data_word(3)) {
                        (Some(Term::Const(word1)), Some(Term::Const(word3)))
                            if word3 >> 28 == DESCRIPTOR_TYPE =>
                        {
                            resources
                                .bvh
                                .push((site, BvhNodes::Memory { word1, word3 }));
                        }
                        _ => {
                            descriptor(rsrc, Role::Resource)?;
                            resources.bvh.push((site, BvhNodes::Resource));
                        }
                    }
                }
                Fields::Image { rsrc, sampler, .. } => {
                    descriptor(rsrc, Role::Resource)?;
                    if let Some(this_sampler) = sampler {
                        descriptor(this_sampler, Role::Sampler)?;
                    }
                }
                // Cache invalidations name a buffer's address space but do
                // not read its descriptor; the host has no cache to drop.
                Fields::Buffer { rsrc, .. } if !instruction.name().ends_with("_inv") => {
                    descriptor(rsrc, Role::Resource)?
                }
                Fields::Buffer { .. } => {}
                Fields::Smem { base, .. } if instruction.name().starts_with("s_buffer_") => {
                    descriptor(base, Role::Resource)?;
                }
                Fields::Smem {
                    base,
                    offset: displacement,
                    soffset,
                    ..
                } if instruction.name().contains("_load_")
                    || instruction.name().contains("_store_") =>
                {
                    let address = tracer
                        .smem_address(instruction, base, *displacement, soffset)
                        .or_else(|reason| tracer.by_address(reason))
                        .map_err(fail)?;
                    resources.scalar.push((site, address));
                }
                Fields::Flat {
                    addr,
                    saddr,
                    offset: displacement,
                    ..
                } if instruction.name().starts_with("global_") => {
                    let address = tracer
                        .flat_address(instruction, addr.as_ref(), saddr.as_ref(), *displacement)
                        .or_else(|reason| tracer.by_address(reason))
                        .map_err(fail)?;
                    resources.scalar.push((site, address));
                }
                _ => {}
            }
            if !first_lane.is_empty() {
                let (accesses, reads) = first_lane_at.entry(index).or_default();
                accesses.push(this_index);
                reads.extend(first_lane);
            }
            if !displacement.is_empty() {
                let (accesses, reads, loads) = offset_at.entry(index).or_default();
                accesses.push(this_index);
                for (v, load) in displacement {
                    reads.push(v);
                    loads.push(load);
                }
            }
        }
    }
    // What follows traces no access of one block.
    tracer.at.set(None);
    // The proof needs the per-lane form. Without it nothing is emitted, and
    // its failure is the one to report, so the reads stay unproven here.
    if tracer.lanes.is_none() {
        return Ok(resources);
    }
    for ((block, access), reads) in copied_samplers {
        if let Ok(proof) = tracer.waterfall(block, &[access], &reads)
            && tracer.sampler_waterfall_is_dead(block, access, &proof, &resources.scalar)
        {
            resources.waterfall.compares.extend(proof.compares);
            resources.waterfall.reads.extend(proof.reads);
        }
    }
    for (block, (accesses, mut reads)) in first_lane_at {
        reads.sort_unstable();
        reads.dedup();
        let proof = tracer
            .waterfall(block, &accesses, &reads)
            .map_err(|error| ShaderError::Unsupported {
                offset: tracer.inst((block, accesses[0])).machine.offset,
                what: error,
            })?;
        resources.waterfall.compares.extend(proof.compares);
        resources.waterfall.reads.extend(proof.reads);
    }
    // Outside a proven waterfall, an offset stays wave-uniform unless the RT
    // site checker proved these descriptor picks can be read per lane.
    let rt_site = (!offset_at.is_empty())
        .then(|| sites::first_synthetic(program))
        .flatten();
    for (block, (accesses, mut reads, loads)) in offset_at {
        reads.sort_unstable();
        reads.dedup();
        if let Ok(proof) = tracer.waterfall(block, &accesses, &reads) {
            resources.waterfall.compares.extend(proof.compares);
            resources.waterfall.reads.extend(proof.reads);
            resources.waterfall.loads.extend(loads);
        } else if rt_site.is_some_and(|site| {
            reads.iter().all(|&this_read| {
                tracer.defs[this_read.0 as usize].is_some_and(|definition| {
                    let read = tracer.inst(definition);
                    read.name() == "v_readfirstlane_b32"
                        && sites::own_lane_read(site, read.machine.offset)
                })
            })
        }) {
            resources.waterfall.reads.extend(reads);
            resources.waterfall.loads.extend(loads);
        }
    }
    resources.lane_copied = tracer.lane_copied.take();
    resources.lane_copied.sort_unstable();
    resources.lane_copied.dedup();
    for this_descriptor in &resources.descriptors {
        if let Some(resource_view) = tracer.root_indexed_view(this_descriptor, &resources.scalar) {
            resources.root_indexed_views.push(resource_view);
            resources.root_indexed_sites.push(this_descriptor.site);
        }
    }
    resources.root_indexed_sites.sort_unstable();
    Ok(resources)
}

/// A dword after copy propagation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Term {
    Const(u32),
    Value(Value),
}

/// A 32-bit sum: optional root parameter (as its first dword), constant,
/// optional computed term.
struct Sum {
    base: Option<Value>,
    offset: u32,
    dynamic: Option<Value>,
}

struct Tracer<'a> {
    p: &'a Program,
    layout: &'a [RootParam],
    stage: HwStage,
    /// Defining instruction per value (phis and inputs have none).
    defs: Vec<Option<Site>>,
    /// Block and index of each phi value.
    phis: Vec<Option<(usize, usize)>>,
    /// Register per input value.
    inputs: Vec<Option<Reg>>,
    origin: Vec<Term>,
    /// See [`Resources::lane_copied`].
    lane_copied: RefCell<Vec<Site>>,
    lanes: Option<&'a Structured>,
    /// While set, [`Self::sum`] keeps the first-lane read of an index as
    /// the computed term instead of what the lanes hold.
    read_first_lane: Cell<bool>,
    /// What the conditions asked of `lanes` so far came down to: the proofs
    /// of one program ask about the same blocks and masks again and again.
    meets: RefCell<Meets>,
    /// Reverse-postorder index per block.
    rpo: Vec<usize>,
    /// The block of the access being traced ([`Self::live`]).
    at: Cell<Option<usize>>,
    /// The guard of the access whose descriptor is being traced, where it has one: the lanes
    /// in EXEC there ([`Self::only_edge_in_exec`]).
    exec: Cell<Option<Bool>>,
}

/// What lanes are known to satisfy: each [`Bool`] where its flag is set,
/// its negation where not.
type Known = Vec<(Bool, bool)>;

const MAX_ROUNDS: usize = 64;
const MAX_JOINS: usize = 8;
/// VGPR values followed for one dword of a descriptor kept per lane.
const MAX_COPIES: usize = 64;

impl<'a> Tracer<'a> {
    fn new(
        program: &'a Program,
        layout: &'a [RootParam],
        stage: HwStage,
        lanes: Option<&'a Structured>,
    ) -> Result<Self, ShaderError> {
        let everything = || {
            program
                .inputs
                .iter()
                .map(|input| input.1)
                .chain(program.blocks.iter().flat_map(|this_block| {
                    this_block.phis.iter().map(|phi| phi.value).chain(
                        this_block
                            .insts
                            .iter()
                            .flat_map(|instruction| instruction.writes.iter().map(|write| write.1)),
                    )
                }))
        };
        let n = everything()
            .map(|item| item.0 as usize + 1)
            .max()
            .unwrap_or(0);
        let mut definitions = vec![None; n];
        let mut phis = vec![None; n];
        let mut inputs = vec![None; n];
        for &(register, item) in &program.inputs {
            inputs[item.0 as usize] = Some(register);
        }
        for (index, block) in program.blocks.iter().enumerate() {
            for (this_index, phi) in block.phis.iter().enumerate() {
                phis[phi.value.0 as usize] = Some((index, this_index));
            }
            for (this_index, instruction) in block.insts.iter().enumerate() {
                for &(_, item) in &instruction.writes {
                    definitions[item.0 as usize] = Some((index, this_index));
                }
            }
        }
        let mut rpo = vec![usize::MAX; program.blocks.len()];
        for (index, second) in ir::reverse_postorder(&program.blocks)
            .into_iter()
            .enumerate()
        {
            rpo[second] = index;
        }
        let mut tracer = Tracer {
            p: program,
            layout,
            stage,
            defs: definitions,
            phis,
            inputs,
            origin: Vec::new(),
            lane_copied: Default::default(),
            lanes,
            read_first_lane: Default::default(),
            meets: Default::default(),
            rpo,
            at: Default::default(),
            exec: Default::default(),
        };
        tracer.origin = tracer.propagate_copies(n)?;
        Ok(tracer)
    }

    /// Optimistic copy propagation: a move's result is its source's
    /// origin, a phi's the one origin its arguments agree on.
    fn propagate_copies(&self, number: usize) -> Result<Vec<Term>, ShaderError> {
        let mut terms: Vec<Option<Term>> = vec![None; number];
        for &(_, item) in &self.p.inputs {
            terms[item.0 as usize] = Some(Term::Value(item));
        }
        let order = ir::reverse_postorder(&self.p.blocks);
        for _ in 0..MAX_ROUNDS {
            let mut modified = false;
            for &item in &order {
                let block = &self.p.blocks[item];
                for phi in &block.phis {
                    let owned = Term::Value(phi.value);
                    let mut arguments = phi
                        .args
                        .iter()
                        .filter_map(|argument| terms[argument.0 as usize])
                        .filter(|&this_item| this_item != owned);
                    let updated = arguments.next().map(|first| {
                        if arguments.all(|argument| argument == first) {
                            first
                        } else {
                            owned
                        }
                    });
                    if updated.is_some() && updated != terms[phi.value.0 as usize] {
                        terms[phi.value.0 as usize] = updated;
                        modified = true;
                    }
                }
                for instruction in &block.insts {
                    for (index, &(_, v)) in instruction.writes.iter().enumerate() {
                        let updated = match copy_source(instruction, index)
                            .or_else(|| self.restored(instruction))
                        {
                            Some(Moved::Const(c)) => Some(Term::Const(c)),
                            Some(Moved::Value(this_value)) => terms[this_value.0 as usize],
                            None => Some(Term::Value(v)),
                        };
                        if updated.is_some() && updated != terms[v.0 as usize] {
                            terms[v.0 as usize] = updated;
                            modified = true;
                        }
                    }
                }
            }
            if !modified {
                return Ok(terms
                    .into_iter()
                    .enumerate()
                    .map(|(index, term)| term.unwrap_or(Term::Value(Value(index as u32))))
                    .collect());
            }
        }
        Err(ShaderError::Unsupported {
            offset: 0,
            what: "copies that do not settle",
        })
    }

    /// Whether some lane can satisfy all of `conditions` ([`Bools::meet`]).
    ///
    /// [`Bools::meet`]: crate::structure::Bools::meet
    fn meet(&self, lanes: &Structured, conditions: &[(Bool, bool)]) -> bool {
        lanes
            .bools
            .meet_seen(conditions, &mut self.meets.borrow_mut())
    }

    fn inst(&self, (second, i): Site) -> &'a Inst {
        &self.p.blocks[second].insts[i]
    }

    fn def(&self, value: Value) -> Option<&'a Inst> {
        self.defs[value.0 as usize].map(|definition| self.inst(definition))
    }

    fn origin(&self, value: Value) -> Term {
        self.origin[value.0 as usize]
    }

    /// The origin of a one-dword operand as `inst` reads it.
    fn term(&self, instruction: &Inst, operand: &Operand) -> Option<Term> {
        match *operand {
            Operand::Scalar { code: NULL, .. } => Some(Term::Const(0)),
            Operand::Scalar { code, .. } => Some(self.origin(instruction.read(Reg::S(code))?)),
            Operand::Const(c) => inline(c).map(Term::Const),
            Operand::Literal(literal) => Some(Term::Const(literal)),
            _ => None,
        }
    }

    /// Layout index and dword of the root parameter `reg` holds on entry.
    fn param_of(&self, register: Reg) -> Option<(usize, u32)> {
        let Reg::S(code) = register else { return None };
        self.layout.iter().enumerate().find_map(|(index, p)| {
            let first = self.stage.user_sgpr(p.user_data);
            let dword = u32::from(code).checked_sub(first.into())?;
            (dword < p.sgprs).then_some((index, dword))
        })
    }

    /// The SOP2 operands of `v` if an instruction with one of `names` wrote it.
    fn sop2(&self, value: Value, names: &[&str]) -> Option<(&'a Inst, [Term; 2])> {
        let instruction = self.def(value)?;
        if !names.contains(&instruction.name()) || instruction.writes.first()?.1 != value {
            return None;
        }
        let Fields::Sop { src: source, .. } = &instruction.fields else {
            return None;
        };
        Some((
            instruction,
            [
                self.term(instruction, source.first()?)?,
                self.term(instruction, source.get(1)?)?,
            ],
        ))
    }

    fn root_indexed_view(
        &self,
        descriptor: &Descriptor,
        scalar: &[(Site, Address)],
    ) -> Option<RootIndexedView> {
        if descriptor.role != Role::Resource {
            return None;
        }
        let Source::Loaded { load, first } = descriptor.source else {
            return None;
        };
        let call_result = scalar.binary_search_by_key(&load, |(site, _)| *site).ok()?;
        let address = scalar[call_result].1;
        let base = self.layout.get(address.param)?;
        if base.root != RootType::Table {
            return None;
        }
        let dynamic = address.dynamic?;
        let (input, shift) = match self.sop2(dynamic, &["s_lshl_b32"]) {
            Some((_, [Term::Value(input), Term::Const(shift)])) => (input, (shift & 31) as u8),
            _ => (dynamic, 0),
        };
        let (parameter, constant_dword) = self.param_of(self.inputs[input.0 as usize]?)?;
        let constant = self.layout.get(parameter)?;
        if constant.root != RootType::Constants {
            return None;
        }
        Some(RootIndexedView {
            table_slot: base.slot,
            constant_slot: constant.slot,
            constant_dword,
            byte_offset: address.offset.wrapping_add(u32::from(first) * 4),
            shift,
        })
    }

    fn sum(&self, term: Term) -> Sum {
        let v = match term {
            Term::Const(c) => {
                return Sum {
                    base: None,
                    offset: c,
                    dynamic: None,
                };
            }
            Term::Value(value) => value,
        };
        let dynamic = Sum {
            base: None,
            offset: 0,
            dynamic: Some(v),
        };
        if let Some(register) = self.inputs[v.0 as usize] {
            return match self.param_of(register) {
                Some((_, 0)) => Sum {
                    base: Some(v),
                    offset: 0,
                    dynamic: None,
                },
                _ => dynamic,
            };
        }
        if self.getpc(v).is_some() {
            return Sum {
                base: Some(v),
                offset: 0,
                dynamic: None,
            };
        }
        // Paths that each add an index to a table in the code and meet before one
        // load: the join itself is the computed term. Lowering gives every
        // `s_getpc_b64` its own offset in the code as its value, so the join is the
        // byte in the code whichever table a path took ([`Self::address`] adds no
        // base to it).
        if let Some(pc) = self.code_join(v) {
            return Sum {
                base: Some(pc),
                offset: 0,
                dynamic: Some(v),
            };
        }
        // An address computed in VGPRs and taken from the first lane (a
        // table in the code indexed by a value held per lane, or a table
        // offset held per lane, the console's waterfall): the sum of what
        // the lanes hold. Loads at one offset in different loops (each with
        // its own `v_readfirstlane_b32`) then have one address, which is
        // what tells lowering that they read one descriptor. With
        // `read_first_lane` a first-lane read of an index alone stays the
        // computed term ([`Self::first_lane_offset`]).
        if let Some(lane) = self.first_lane(v) {
            let per_lane = self.sum(self.vorigin(lane));
            return if per_lane.base.is_some() || !self.read_first_lane.get() {
                per_lane
            } else {
                dynamic
            };
        }
        let Some([left, right]) = self
            .sop2(v, &["s_add_u32", "s_add_i32"])
            .map(|(_, t)| t)
            .or_else(|| self.vadd(v))
        else {
            return dynamic;
        };
        let (x, y) = (self.sum(left), self.sum(right));
        if x.base.is_some() && y.base.is_some() || x.dynamic.is_some() && y.dynamic.is_some() {
            return dynamic;
        }
        Sum {
            base: x.base.or(y.base),
            offset: x.offset.wrapping_add(y.offset),
            dynamic: x.dynamic.or(y.dynamic),
        }
    }

    /// For a join `v` whose every incoming value adds to an `s_getpc_b64` low
    /// dword: the first of those (one level of joins only). The paths may add
    /// to different ones: two tables in the code, one picked by control flow
    /// (the title's fog reconstruction reads its sample offsets from
    /// one of two tables, by the sample's number; refused, the lit frame was
    /// multiplied by a fog transmittance nothing had written).
    fn code_join(&self, value: Value) -> Option<Value> {
        let (b, i) = self.phis[value.0 as usize]?;
        let mut none = None;
        for &argument in &self.p.blocks[b].phis[i].args {
            let Term::Value(x) = self.vorigin(argument) else {
                return None;
            };
            if x == value {
                continue;
            }
            let pc = self.code_base(x, 4)?;
            none = none.or(Some(pc));
        }
        none
    }

    /// `t` is the high dword of an `s_getpc_b64`, or `s_addc_u32`s of one:
    /// the carry may be added in steps (the counter's high dword plus 0
    /// where the table's offset is added, then plus the index's high dword).
    fn code_high(&self, term: Term) -> bool {
        self.code_high_in(term, 4)
    }

    /// [`Self::code_high`], at most `depth` additions deep.
    fn code_high_in(&self, term: Term, depth: u32) -> bool {
        let Term::Value(value) = term else {
            return false;
        };
        if self.def(value).is_some_and(|this_value| {
            this_value.name() == "s_getpc_b64"
                && this_value
                    .writes
                    .get(1)
                    .is_some_and(|write| write.1 == value)
        }) {
            return true;
        }
        depth > 0
            && self
                .sop2(value, &["s_addc_u32"])
                .is_some_and(|(_, [p, q])| {
                    self.code_high_in(p, depth - 1) || self.code_high_in(q, depth - 1)
                })
    }

    /// The `s_getpc_b64` low dword among the terms `v` adds up (`depth`
    /// additions deep; joins are not followed).
    fn code_base(&self, value: Value, depth: u32) -> Option<Value> {
        if self.getpc(value).is_some() {
            return Some(value);
        }
        // Computed in VGPRs and taken from the first lane.
        if let Some(lane) = self.first_lane(value) {
            return match self.vorigin(lane) {
                Term::Value(x) => self.code_base(x, depth),
                Term::Const(_) => None,
            };
        }
        if depth == 0 || self.phis[value.0 as usize].is_some() {
            return None;
        }
        let terms = self
            .sop2(value, &["s_add_u32", "s_add_i32"])
            .map(|(_, t)| t)
            .or_else(|| self.vadd(value))?;
        terms.into_iter().find_map(|term| match term {
            Term::Value(x) => self.code_base(x, depth - 1),
            Term::Const(_) => None,
        })
    }

    /// `t` is `high` or an `s_addc_u32` of it.
    fn is_high(&self, term: Term, high: Value) -> bool {
        match term {
            Term::Value(value) => {
                value == high
                    || self
                        .sop2(value, &["s_addc_u32"])
                        .is_some_and(|(_, [p, q])| p == Term::Value(high) || q == Term::Value(high))
            }
            Term::Const(_) => false,
        }
    }

    /// The VGPR value `v_readfirstlane_b32` reads to write the scalar `v`.
    fn first_lane(&self, value: Value) -> Option<Value> {
        let instruction = self.def(value)?;
        if instruction.name() != "v_readfirstlane_b32" || instruction.writes.first()?.1 != value {
            return None;
        }
        let Fields::Valu(valu) = &instruction.fields else {
            return None;
        };
        if valu.abs != 0 || valu.neg != 0 || valu.sdwa.is_some() || valu.dpp.is_some() {
            return None;
        }
        match *valu.src.first()? {
            Operand::Vector { reg: register, .. } => instruction.read(Reg::V(register)),
            _ => None,
        }
    }

    /// The `s_getpc_b64` writing `lo` as its low dword.
    fn getpc(&self, value: Value) -> Option<&'a Inst> {
        let instruction = self.def(value)?;
        (instruction.name() == "s_getpc_b64"
            && instruction
                .writes
                .first()
                .is_some_and(|write| write.1 == value))
        .then_some(instruction)
    }

    /// The operands of a VALU addition (`v_add_co_u32`, `v_add_nc_u32`)
    /// writing `v`, through VGPR copies of scalars.
    fn vadd(&self, value: Value) -> Option<[Term; 2]> {
        let inst = self.def(value)?;
        let Fields::Valu(valu) = &inst.fields else {
            return None;
        };
        if !matches!(inst.name(), "v_add_co_u32" | "v_add_nc_u32")
            || valu
                .dst
                .is_none_or(|d| !matches!(d, Operand::Vector { .. }))
            || inst.write(Reg::V(match valu.dst? {
                Operand::Vector { reg: register, .. } => register,
                _ => return None,
            })) != Some(value)
            || valu.abs != 0
            || valu.neg != 0
            || valu.sdwa.is_some()
            || valu.dpp.is_some()
        {
            return None;
        }
        Some([
            self.vterm(inst, valu.src.first()?)?,
            self.vterm(inst, valu.src.get(1)?)?,
        ])
    }

    /// The origin of a VALU operand.
    fn vterm(&self, instruction: &Inst, operand: &Operand) -> Option<Term> {
        match *operand {
            Operand::Vector { reg: register, .. } => {
                Some(self.vorigin(instruction.read(Reg::V(register))?))
            }
            operation => self.term(instruction, &operation),
        }
    }

    /// A VGPR value's origin through `v_mov_b32` copies.
    fn vorigin(&self, value: Value) -> Term {
        if let Some(instruction) = self.def(value)
            && instruction.name() == "v_mov_b32"
            && let Fields::Valu(valu) = &instruction.fields
            && valu.abs == 0
            && valu.neg == 0
            && valu.sdwa.is_none()
            && valu.dpp.is_none()
            && let Some(t) = valu
                .src
                .first()
                .and_then(|this_value| self.vterm(instruction, this_value))
        {
            return t;
        }
        self.origin(value)
    }

    /// The address of an access that traces to no root parameter (`why`
    /// says how it failed): title memory at the address as it stands, in a
    /// compute program.
    fn by_address(&self, reason: &'static str) -> Result<Address, &'static str> {
        if self.stage == HwStage::Cs && RAW.contains(&reason) {
            Ok(Address {
                param: MEMORY,
                offset: 0,
                dynamic: None,
            })
        } else {
            Err(reason)
        }
    }

    /// A global memory address: an SGPR pair plus a VGPR offset, or a VGPR
    /// pair.
    fn flat_address(
        &self,
        instruction: &Inst,
        addr: Option<&Operand>,
        saddr: Option<&Operand>,
        displacement: i16,
    ) -> Result<Address, &'static str> {
        let Some(&Operand::Vector { reg: register, .. }) = addr else {
            return Err("a global address not in VGPRs");
        };
        let off = displacement as i32 as u32;
        match saddr {
            Some(&Operand::Scalar { code, .. }) if code != NULL => {
                let data_word = |k| Some(self.origin(instruction.read(Reg::S(code + k))?));
                let (Some(low), Some(high)) = (data_word(0), data_word(1)) else {
                    return Err("an address not in SGPRs");
                };
                let ok_or_result = instruction
                    .read(Reg::V(register))
                    .ok_or("a global address")?;
                let mut extra = self.sum(self.vorigin(ok_or_result));
                if extra.base.is_some() {
                    return Err("an offset from a root parameter");
                }
                extra.offset = extra.offset.wrapping_add(off);
                self.address(low, high, extra)
            }
            _ => {
                let data_word = |k| {
                    instruction
                        .read(Reg::V(register + k))
                        .map(|this_instruction| self.vorigin(this_instruction))
                };
                let (Some(low), Some(high)) = (data_word(0), data_word(1)) else {
                    return Err("a global address");
                };
                self.address(
                    low,
                    high,
                    Sum {
                        base: None,
                        offset: off,
                        dynamic: None,
                    },
                )
            }
        }
    }

    /// The address `lo` and `hi` hold, plus `extra` (an instruction's
    /// immediate and offset register).
    fn address(&self, term: Term, hi: Term, extra: Sum) -> Result<Address, &'static str> {
        // The high half as the lanes that read through the address hold
        // it, where that is a constant or what a register held on entry
        // (the code clears a table address's high half inside a branch
        // and uses the address after the join).
        let hi = match self.live(hi) {
            t @ Term::Const(_) => t,
            Term::Value(value) if self.inputs[value.0 as usize].is_some() => Term::Value(value),
            _ => hi,
        };
        let sum_result = self.sum(term);
        if sum_result.dynamic.is_some() && extra.dynamic.is_some() {
            return Err("an address with two computed terms");
        }
        let base = sum_result
            .base
            .ok_or_else(|| self.why_no_base(sum_result.dynamic))?;
        if let Some(pc) = self.getpc(base) {
            // A table in the code: the base is the next instruction's offset.
            let high = pc.writes.get(1).map(|write| write.1);
            if !self.high_half(hi, high)
                && !high.is_some_and(|this_high| self.carried(hi, this_high))
            {
                return Err("an address with an untracked high half");
            }
            // A join of paths into tables in the code is the byte in the code
            // already: each path's `s_getpc_b64` counts as its own offset.
            let joined = sum_result
                .dynamic
                .is_some_and(|this_dynamic| self.code_join(this_dynamic).is_some());
            let first = if joined {
                0
            } else {
                pc.machine.offset as u32 + 4
            };
            return Ok(Address {
                param: CODE,
                offset: first
                    .wrapping_add(sum_result.offset)
                    .wrapping_add(extra.offset),
                dynamic: sum_result.dynamic.or(extra.dynamic),
            });
        }
        let register =
            self.inputs[base.0 as usize].ok_or("an address not from a root parameter")?;
        let (parameter, _) = self
            .param_of(register)
            .ok_or("an address not from a root parameter")?;
        let high = match self.layout[parameter].root {
            RootType::Table | RootType::ResourceHeap | RootType::SamplerHeap => None,
            RootType::Descriptor => {
                let high = Reg::S(self.stage.user_sgpr(self.layout[parameter].user_data) + 1);
                let input = self.p.inputs.iter().find(|this_input| this_input.0 == high);
                Some(input.ok_or("a root descriptor without its high half")?.1)
            }
            _ => return Err("an address from a root parameter that is no address"),
        };
        // shortcut: with a computed term, a high half that adds anything to the
        // base's is taken as the carry of that term (offsets below 4 GB).
        let dynamic = sum_result.dynamic.or(extra.dynamic);
        if !self.high_half(hi, high)
            && !(dynamic.is_some() && high.is_some_and(|this_high| self.carried(hi, this_high)))
        {
            return Err("an address with an untracked high half");
        }
        Ok(Address {
            param: parameter,
            offset: sum_result.offset.wrapping_add(extra.offset),
            dynamic: sum_result.dynamic.or(extra.dynamic),
        })
    }

    /// `hi` is `high` (0 for a table), possibly plus a carry.
    fn high_half(&self, hi: Term, high: Option<Value>) -> bool {
        let want = high.map_or(Term::Const(0), Term::Value);
        hi == want
            || matches!(hi, Term::Value(v) if self.sop2(v, &["s_addc_u32"]).is_some_and(
                |(_, [a, b])| a == want && b == Term::Const(0) || b == want && a == Term::Const(0)
            ))
    }

    /// `hi` adds something (with carry) to `high`: `s_addc_u32` or
    /// `v_add_co_ci_u32` with `high` as an operand.
    fn carried(&self, term: Term, high: Value) -> bool {
        let Term::Value(value) = term else {
            return false;
        };
        if value == high {
            return true;
        }
        // A join ([`Self::code_join`]): every path carries into the table's high half.
        if let Some((second, i)) = self.phis[value.0 as usize] {
            // A path may carry into another table's high half ([`Self::code_join`]).
            let high_of =
                |this_term: Term| self.is_high(this_term, high) || self.code_high(this_term);
            return self.p.blocks[second].phis[i].args.iter().all(|&argument| {
                let vorigin_result = self.vorigin(argument);
                if vorigin_result == Term::Value(value) || high_of(vorigin_result) {
                    return true;
                }
                let Term::Value(x) = vorigin_result else {
                    return false;
                };
                // Computed in VGPRs and taken from the first lane.
                let x = match self.first_lane(x).map(|lane| self.vorigin(lane)) {
                    Some(Term::Value(y)) => y,
                    Some(Term::Const(_)) => return false,
                    None => x,
                };
                let Some(instruction) = self.def(x) else {
                    return false;
                };
                let Fields::Valu(valu) = &instruction.fields else {
                    return false;
                };
                instruction.name() == "v_add_co_ci_u32"
                    && valu.src[..2.min(valu.src.len())]
                        .iter()
                        .any(|item| self.vterm(instruction, item).is_some_and(high_of))
            });
        }
        if let Some(lane) = self.first_lane(value) {
            return self.carried(self.vorigin(lane), high);
        }
        if let Some((_, [left, right])) = self.sop2(value, &["s_addc_u32"]) {
            return self.carried(left, high) || self.carried(right, high);
        }
        let Some(instruction) = self.def(value) else {
            return false;
        };
        let Fields::Valu(valu) = &instruction.fields else {
            return false;
        };
        instruction.name() == "v_add_co_ci_u32"
            && valu.src[..2.min(valu.src.len())].iter().any(|item| {
                self.vterm(instruction, item)
                    .is_some_and(|this_value| self.carried(this_value, high))
            })
    }

    fn why_no_base(&self, dynamic: Option<Value>) -> &'static str {
        let Some(this_dynamic) = dynamic else {
            return "a constant address";
        };
        if self.inputs[this_dynamic.0 as usize].is_some() {
            return "an address in an SGPR that is no root parameter";
        }
        if self.leaves(this_dynamic).any(|item| {
            self.def(item)
                .is_some_and(|value| value.name() == "s_getpc_b64")
        }) {
            return "an address relative to the program counter";
        }
        match self.def(this_dynamic).map(|item| item.name()) {
            Some(n) if n.starts_with("s_load_") => "an address loaded from memory",
            None => "an address from a phi",
            _ => "an address not from a root parameter",
        }
    }

    /// The terms of the additions that compute `v`.
    fn leaves(&self, value: Value) -> Box<dyn Iterator<Item = Value> + '_> {
        match self.sop2(value, &["s_add_u32", "s_add_i32"]) {
            Some((_, terms)) => Box::new(terms.into_iter().flat_map(move |term| match term {
                Term::Value(x) => self.leaves(x),
                Term::Const(_) => Box::new(iter::empty()),
            })),
            None => Box::new(iter::once(value)),
        }
    }

    fn smem_address(
        &self,
        instruction: &Inst,
        operand: &Operand,
        displacement: i32,
        soffset: &Operand,
    ) -> Result<Address, &'static str> {
        let Operand::Scalar { code, .. } = *operand else {
            return Err("an address not in SGPRs");
        };
        let data_word = |k| Some(self.origin(instruction.read(Reg::S(code + k))?));
        let (Some(low), Some(high)) = (data_word(0), data_word(1)) else {
            return Err("an address not in SGPRs");
        };
        let mut extra = self.sum(
            self.term(instruction, soffset)
                .ok_or("an unknown offset operand")?,
        );
        if extra.base.is_some() {
            return Err("an offset from a root parameter");
        }
        extra.offset = extra.offset.wrapping_add(displacement as u32);
        self.address(low, high, extra)
    }

    /// The source of the descriptor operand `op` of `inst`, the instruction at `site`.
    fn descriptor(
        &self,
        instruction: &Inst,
        operand: &Operand,
        site: Site,
    ) -> Result<Source, &'static str> {
        let Operand::Scalar { code, dwords } = *operand else {
            return Err("a descriptor not in SGPRs");
        };
        let data_words = (0..dwords)
            .map(|index| {
                instruction
                    .read(Reg::S(code + index))
                    .map(|this_instruction| self.origin(this_instruction))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or("a descriptor not in SGPRs")?;
        // Only the lanes that reach the access read the descriptor,
        let (location, i) = site;
        let mut known = Vec::from_iter(self.lanes.map(|lane| (lane.reach[location], true)));
        // and of those only the lanes in EXEC there ([`Self::phi`]).
        self.exec.set(
            self.lanes
                .and_then(|this_lanes| this_lanes.guards.get(location)?.get(i).copied().flatten()),
        );
        let source = self.classify(&data_words, &mut Vec::new(), &mut known);
        self.exec.set(None);
        source
    }

    /// The source of a descriptor's words; `joins` are the phi blocks
    /// being resolved, `known` holds in every lane that reads them.
    fn classify(
        &self,
        data_words: &[Term],
        joins: &mut Vec<usize>,
        known: &mut Known,
    ) -> Result<Source, &'static str> {
        if let Some(source) = self.phi(data_words, joins, known)? {
            return Ok(source);
        }
        if let Some(source) = self.select(data_words, joins, known)? {
            return Ok(source);
        }
        let read = |term: &Term| match *term {
            Term::Value(value) => self.first_lane_source(value),
            Term::Const(_) => None,
        };
        if let Some(sources) = data_words.iter().map(read).collect::<Option<Vec<_>>>() {
            // One descriptor the code keeps per lane: the lanes agree.
            if let Some(source) = self.lane_copies(data_words) {
                return Ok(source);
            }
            // Read from the first active lane, as a waterfall loop does: the
            // dwords each lane holds.
            let lanes: Vec<Term> = sources.into_iter().map(Term::Value).collect();
            return self.per_lane(&lanes, joins, known);
        }
        if data_words.iter().any(|data_word| read(data_word).is_some()) {
            return Err("a descriptor partly read from the first lane");
        }
        if let Some(consts) = data_words
            .iter()
            .map(|data_word| match *data_word {
                Term::Const(c) => Some(c),
                Term::Value(_) => None,
            })
            .collect::<Option<Vec<_>>>()
        {
            return Ok(Source::Constant(consts));
        }
        if let Some(source) = self.loaded(data_words) {
            return Ok(source);
        }
        if let [low, high, Term::Const(w2), Term::Const(w3)] = *data_words {
            let (mut high, mut bit_pattern) = (high, 0);
            while let Term::Value(value) = high
                && let Some((x, more)) = self.set_bits(value)
            {
                (high, bit_pattern) = (x, bit_pattern | more);
            }
            let address = self.address(
                low,
                high,
                Sum {
                    base: None,
                    offset: 0,
                    dynamic: None,
                },
            )?;
            return Ok(Source::Built {
                address,
                bits: bit_pattern,
                words: [w2, w3],
            });
        }
        let loaded = |w: &Term| {
            matches!(*w, Term::Value(v)
                if self.def(v).is_some_and(|i| i.name().starts_with("s_load_")))
        };
        Err(if data_words.iter().any(loaded) {
            "a descriptor changed after loading"
        } else {
            "a descriptor neither loaded nor built"
        })
    }

    /// The one edge into the join `block` that lanes satisfying `known`
    /// can have taken, if the lanes' paths ([`Structured`]) rule out every
    /// other: the console compiler loads a descriptor (or clears an
    /// address's high half) inside a branch that skips code when no lane
    /// is left for it, and uses it after the join, where only lanes that
    /// ran the branch are left (the title's
    /// `CS_Alpha_Schedule`: the registers' values from before the branch,
    /// which the join also sees, are what a wave with no such lane holds).
    /// None at loop headers and without the lanes' paths.
    fn only_edge(&self, block: usize, known: &mut Known) -> Option<usize> {
        let lanes = self.lanes?;
        let predicates = &self.p.blocks[block].preds;
        if predicates.len() < 2
            || predicates
                .iter()
                .any(|&predicate| self.rpo[predicate] >= self.rpo[block])
        {
            return None;
        }
        let mut only = None;
        for (index, &predicate) in predicates.iter().enumerate() {
            let n = known.len();
            known.push((lanes.reach[predicate], true));
            if let LaneExit::Branch {
                when,
                taken: claimed,
                not_taken,
            } = lanes.exits[predicate]
                && claimed != not_taken
            {
                known.push((when, claimed == block));
            }
            let possible = self.meet(lanes, known);
            known.truncate(n);
            if possible {
                if only.is_some() {
                    return None;
                }
                only = Some(index);
            }
        }
        only
    }

    /// Whether lowering can make a handle for `source` in any block: its
    /// heap index comes from root parameters and constants alone (a table
    /// offset the code computes exists only where the load is).
    fn anywhere(&self, source: &Source) -> bool {
        match source {
            Source::Constant(_) => true,
            Source::Built { address, .. } => address.dynamic.is_none(),
            Source::Loaded { load, .. } => {
                let instruction = self.inst(*load);
                match &instruction.fields {
                    Fields::Smem {
                        base,
                        offset: displacement,
                        soffset,
                        ..
                    } => self
                        .smem_address(instruction, base, *displacement, soffset)
                        .is_ok_and(|value| value.dynamic.is_none()),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// `t` as the lanes that reach the access being traced hold it: through
    /// joins they can have entered by one edge only ([`Self::only_edge`]).
    fn live(&self, mut term: Term) -> Term {
        let (Some(location), Some(lanes)) = (self.at.get(), self.lanes) else {
            return term;
        };
        let mut known = vec![(lanes.reach[location], true)];
        for _ in 0..MAX_JOINS {
            let Term::Value(value) = term else { break };
            let Some((block, i)) = self.phis[value.0 as usize] else {
                break;
            };
            let Some(j) = self.only_edge(block, &mut known) else {
                break;
            };
            term = self.origin(self.p.blocks[block].phis[i].args[j]);
        }
        term
    }

    /// Words that phis of one block join, traced per predecessor (words
    /// defined before the join hold on every edge).
    fn phi(
        &self,
        data_words: &[Term],
        joins: &mut Vec<usize>,
        known: &mut Known,
    ) -> Result<Option<Source>, &'static str> {
        let phi_of = |term: &Term| match *term {
            Term::Value(value) => self.phis[value.0 as usize],
            Term::Const(_) => None,
        };
        let Some((block, _)) = data_words.iter().find_map(phi_of) else {
            return Ok(None);
        };
        if data_words
            .iter()
            .filter_map(phi_of)
            .any(|(b, _)| b != block)
        {
            return Err("a descriptor joined in several blocks");
        }
        if joins.contains(&block) {
            return Err("a descriptor that changes in a loop");
        }
        // Each level multiplies the sources by the predecessor count.
        if joins.len() >= MAX_JOINS {
            return Err("a descriptor joined too often");
        }
        joins.push(block);
        let phis = &self.p.blocks[block].phis;
        let edge = |number: usize| -> Vec<Term> {
            data_words
                .iter()
                .map(|data_word| match phi_of(data_word) {
                    Some((_, i)) => self.origin(phis[i].args[number]),
                    None => *data_word,
                })
                .collect()
        };
        let arguments = (0..self.p.blocks[block].preds.len())
            .map(|index| self.classify(&edge(index), joins, known))
            .collect::<Result<_, _>>();
        let source = match arguments {
            Ok(arguments) => Ok(Source::Phi {
                block,
                args: arguments,
            }),
            // An edge holds no descriptor. With only one edge the lanes
            // that read the descriptor can have come by, it is what the
            // registers hold on that one (a wave that took another edge
            // has no lane left that reads it), if that can be named where
            // it is read.
            Err(error) => {
                let only = self
                    .only_edge(block, known)
                    .or_else(|| self.only_edge_in_exec(block, known));
                match only {
                    Some(this_only) => match self.classify(&edge(this_only), joins, known) {
                        Ok(source) if self.anywhere(&source) => Ok(source),
                        _ => Err(error),
                    },
                    None => Err(error),
                }
            }
        };
        joins.pop();
        source.map(Some)
    }

    /// [`Self::only_edge`] for the lanes that are also in EXEC at the access being traced:
    /// asked only where the lanes that reach the access can have come by several edges. A
    /// lane that walks the code with its EXEC bit clear reads no descriptor. In a form of a
    /// program without its early-outs ([`crate::ir::without_early_outs`]) every lane reaches
    /// every access, and what tells the lanes that ran a branch from those whose wave
    /// skipped it is EXEC alone (the title's `CS_AlphTransmissionPrefilterMip` builds a
    /// sampler behind `s_and_saveexec_b64 s20, s40; s_cbranch_execz` at 0x4a0, which only a
    /// wave with no lane left takes, and samples with it at 0x4d0 after the join).
    fn only_edge_in_exec(&self, block: usize, known: &mut Known) -> Option<usize> {
        let exec = self.exec.get()?;
        let n = known.len();
        known.push((exec, true));
        let only = self.only_edge(block, known);
        known.truncate(n);
        only
    }

    /// Words that `s_cselect` (or `s_cmov`) picks by one SCC value, traced
    /// per outcome (other words are the same for both).
    fn select(
        &self,
        data_words: &[Term],
        joins: &mut Vec<usize>,
        known: &mut Known,
    ) -> Result<Option<Source>, &'static str> {
        let picks: Vec<_> = data_words
            .iter()
            .map(|data_word| match *data_word {
                Term::Value(value) => self.picked(value),
                Term::Const(_) => None,
            })
            .collect();
        let Some(scc) = picks.iter().flatten().map(|item| item.0).next() else {
            return Ok(None);
        };
        if picks.iter().flatten().any(|item| item.0 != scc) {
            return Err("a descriptor chosen by several conditions");
        }
        // Each level doubles the sources; selects count like joins (a
        // marker no block index reaches).
        if joins.len() >= MAX_JOINS {
            return Err("a descriptor joined too often");
        }
        joins.push(usize::MAX);
        let side = |set: bool| -> Vec<Term> {
            data_words
                .iter()
                .zip(&picks)
                .map(|(data_word, choice)| match choice {
                    Some((_, t, f)) => {
                        if set {
                            *t
                        } else {
                            *f
                        }
                    }
                    None => *data_word,
                })
                .collect()
        };
        let arguments = [true, false]
            .into_iter()
            .map(|set| self.classify(&side(set), joins, known))
            .collect::<Result<_, _>>();
        joins.pop();
        Ok(Some(Source::Select {
            scc,
            args: arguments?,
        }))
    }

    /// For `v` written by `s_cselect_b32`/`_b64` or `s_cmov_b32`/`_b64`:
    /// the SCC it reads and the dword it is when SCC is set, then clear.
    fn picked(&self, value: Value) -> Option<(Value, Term, Term)> {
        let instruction = self.def(value)?;
        let Fields::Sop {
            dst: target,
            src: source,
            ..
        } = &instruction.fields
        else {
            return None;
        };
        let k = instruction
            .writes
            .iter()
            .position(|write| write.1 == value)? as u8;
        let wide = match instruction.name() {
            "s_cselect_b32" | "s_cmov_b32" => false,
            "s_cselect_b64" | "s_cmov_b64" => true,
            _ => return None,
        };
        // A dword of a 32- or 64-bit operand: 64-bit inline integers are
        // sign-extended; 64-bit literals and float constants are not
        // followed.
        let dword = |operand: &Operand| match *operand {
            Operand::Scalar { code: NULL, .. } => Some(Term::Const(0)),
            Operand::Scalar { code, .. } => Some(self.origin(instruction.read(Reg::S(code + k))?)),
            Operand::Const(c) if !wide => inline(c).map(Term::Const),
            Operand::Const(c @ 128..=208) => {
                let low = inline(c)?;
                Some(Term::Const(if k == 0 {
                    low
                } else {
                    ((low as i32) >> 31) as u32
                }))
            }
            Operand::Literal(literal) if !wide => Some(Term::Const(literal)),
            _ => None,
        };
        let set = dword(source.first()?)?;
        let clear = if instruction.name().starts_with("s_cmov") {
            dword(target.as_ref()?)?
        } else {
            dword(source.get(1)?)?
        };
        Some((instruction.read(Reg::Scc)?, set, clear))
    }

    /// `v` as some other dword with constant bits set.
    fn set_bits(&self, value: Value) -> Option<(Term, u32)> {
        if let Some((_, [x, Term::Const(bit_pattern)] | [Term::Const(bit_pattern), x])) =
            self.sop2(value, &["s_or_b32"])
        {
            return Some((x, bit_pattern));
        }
        let instruction = self.def(value)?;
        let Fields::Sop {
            dst: Some(Operand::Scalar { code, .. }),
            src: source,
            ..
        } = &instruction.fields
        else {
            return None;
        };
        match (instruction.name(), self.term(instruction, source.first()?)?) {
            ("s_bitset1_b32", Term::Const(bit)) => Some((
                self.origin(instruction.read(Reg::S(*code))?),
                1 << (bit & 31),
            )),
            _ => None,
        }
    }

    /// For a `v_readfirstlane_b32` result: the VGPR value it reads.
    fn first_lane_source(&self, value: Value) -> Option<Value> {
        let instruction = self.def(value)?;
        let Fields::Valu(valu) = &instruction.fields else {
            return None;
        };
        if instruction.name() != "v_readfirstlane_b32" || valu.sdwa.is_some() || valu.dpp.is_some()
        {
            return None;
        }
        let Some(&Operand::Vector { reg: register, .. }) = valu.src.first() else {
            return None;
        };
        instruction.read(Reg::V(register))
    }

    /// The `v_readfirstlane_b32` result the scalar load at `load` adds to
    /// its address as a table offset (the console's waterfall,
    /// `s_load_dwordx8 .., s[4:5], s20`): `track` proves the waterfall from
    /// it, and lowering reads it per lane there.
    fn first_lane_offset(&self, load: Site) -> Option<Value> {
        let instruction = self.inst(load);
        let Fields::Smem {
            base,
            offset: displacement,
            soffset,
            ..
        } = &instruction.fields
        else {
            return None;
        };
        self.read_first_lane.set(true);
        let address = self.smem_address(instruction, base, *displacement, soffset);
        self.read_first_lane.set(false);
        match self.origin(address.ok()?.dynamic?) {
            Term::Value(value) if self.first_lane_source(value).is_some() => Some(value),
            _ => None,
        }
    }

    /// Whether the descriptor operand `op` of `inst` is one the code keeps
    /// per lane ([`Self::lane_copies`]).
    fn kept_per_lane(&self, instruction: &Inst, operand: &Operand) -> bool {
        let Operand::Scalar { code, dwords } = *operand else {
            return false;
        };
        (0..dwords)
            .map(|index| {
                instruction
                    .read(Reg::S(code + index))
                    .map(|this_instruction| self.origin(this_instruction))
            })
            .collect::<Option<Vec<_>>>()
            .is_some_and(|data_words| self.lane_copies(&data_words).is_some())
    }

    /// The `v_readfirstlane_b32` results the descriptor operand `op` of
    /// `inst` is, when every dword is one.
    fn first_lane_words(&self, instruction: &Inst, operand: &Operand) -> Option<Vec<Value>> {
        let Operand::Scalar { code, dwords } = *operand else {
            return None;
        };
        (0..dwords)
            .map(
                |index| match self.origin(instruction.read(Reg::S(code + index))?) {
                    Term::Value(value) => self.first_lane_source(value).map(|_| value),
                    Term::Const(_) => None,
                },
            )
            .collect()
    }

    /// `t` through VGPR copies (of VGPRs or of scalars) and copies.
    fn lane_term(&self, mut term: Term) -> Term {
        for _ in 0..MAX_JOINS * 2 {
            let Term::Value(value) = term else { break };
            let following = self.vorigin(value);
            if following == term {
                break;
            }
            term = following;
        }
        term
    }

    /// Whether `t` is a value each lane holds its own of (one in VGPRs).
    fn varies(&self, term: Term) -> bool {
        let Term::Value(value) = term else {
            return false;
        };
        let reg = match (self.inputs[value.0 as usize], self.phis[value.0 as usize]) {
            (Some(register), _) => Some(register),
            (None, Some((b, i))) => Some(self.p.blocks[b].phis[i].reg),
            (None, None) => self
                .def(value)
                .and_then(|this_value| this_value.writes.iter().find(|write| write.1 == value))
                .map(|item| item.0),
        };
        matches!(reg, Some(Reg::V(_)))
    }

    /// [`Self::lane_term`], where every lane in `known` runs each VGPR copy
    /// it follows.
    fn lane_value(&self, mut term: Term, known: &Known) -> Result<Term, &'static str> {
        for _ in 0..MAX_JOINS * 2 {
            let Term::Value(value) = term else { break };
            let following = self.vstep(value);
            if following == term {
                break;
            }
            if self.varies(term)
                && let Some(site) = self.defs[value.0 as usize]
            {
                self.runs(site, known)?;
            }
            term = following;
        }
        Ok(term)
    }

    /// One copy of [`Self::vorigin`]: what the `v_mov_b32` writing `v`
    /// reads, or `v`'s origin.
    fn vstep(&self, value: Value) -> Term {
        if let Some(instruction) = self.def(value)
            && instruction.name() == "v_mov_b32"
            && let Fields::Valu(valu) = &instruction.fields
            && valu.abs == 0
            && valu.neg == 0
            && valu.sdwa.is_none()
            && valu.dpp.is_none()
            && let Some(t) = valu
                .src
                .first()
                .and_then(|this_value| self.raw(instruction, this_value))
        {
            return t;
        }
        self.origin(value)
    }

    /// A VALU operand as `inst` reads it: a VGPR's value itself, other
    /// operands' origins.
    fn raw(&self, instruction: &Inst, operand: &Operand) -> Option<Term> {
        match *operand {
            Operand::Vector { reg: register, .. } => {
                Some(Term::Value(instruction.read(Reg::V(register))?))
            }
            operation => self.term(instruction, &operation),
        }
    }

    /// Fails unless every lane in `known` that reaches the vector
    /// instruction at `site` runs it: one with its EXEC bit clear there
    /// keeps what the registers held before.
    fn runs(&self, site: Site, known: &Known) -> Result<(), &'static str> {
        let Some(lanes) = self.lanes else {
            return Ok(());
        };
        let Some(&Some(lock_guard)) = lanes.guards.get(site.0).and_then(|guard| guard.get(site.1))
        else {
            return Ok(());
        };
        let mut skips = known.clone();
        skips.extend([(lanes.reach[site.0], true), (lock_guard, false)]);
        if self.meet(lanes, &skips) {
            return Err("a per-lane descriptor written where some lanes may keep the old one");
        }
        Ok(())
    }

    /// The source of descriptor dwords each lane holds its own of (a
    /// waterfall loop reads them from the first active lane): the same in
    /// every lane, loaded per lane from memory a heap address points to, or
    /// picked per lane between such sources, by a lane mask or by the path
    /// the lane took. `known` holds in every lane that accesses them.
    fn per_lane(
        &self,
        data_words: &[Term],
        joins: &mut Vec<usize>,
        known: &mut Known,
    ) -> Result<Source, &'static str> {
        let data_words = data_words
            .iter()
            .map(|&data_word| self.lane_value(data_word, known))
            .collect::<Result<Vec<_>, _>>()?;
        let data_words = &data_words[..];
        let Some(&lane) = data_words.iter().find(|&&data_word| self.varies(data_word)) else {
            return self.classify(data_words, joins, known);
        };
        if let Some(source) = self.fetched(data_words, known)? {
            return Ok(source);
        }
        if let Some(source) = self.lane_select(data_words, joins, known)? {
            return Ok(source);
        }
        if let Some(source) = self.lane_phi(data_words, joins, known)? {
            return Ok(source);
        }
        let Term::Value(value) = lane else {
            unreachable!()
        };
        let name = self.def(value).map(|item| item.name());
        Err(match name {
            _ if self.inputs[value.0 as usize].is_some() => {
                "a descriptor read from the first lane of an input VGPR"
            }
            None => "a descriptor read from the first lane of a phi",
            Some(this_name) if this_name.starts_with("ds_read") => {
                "a descriptor read from the first lane of an LDS read"
            }
            Some(this_name) if this_name.starts_with("buffer_load") => {
                "a descriptor read from the first lane of a buffer load"
            }
            Some(this_name)
                if this_name.starts_with("global_load") || this_name.starts_with("flat_load") =>
            {
                "a descriptor read from the first lane of a partial or mixed load"
            }
            Some(_) => "a descriptor read from the first lane of computed VGPRs",
        })
    }

    /// Dwords of `global_load_dword*` that line up: `first..` of one load,
    /// then the bytes that follow (an image descriptor takes two
    /// `global_load_dwordx4`).
    fn fetched(&self, data_words: &[Term], known: &Known) -> Result<Option<Source>, &'static str> {
        let location = |w: &Term| -> Option<(Site, usize)> {
            let Term::Value(value) = *w else { return None };
            let site = self.defs[value.0 as usize]?;
            let instruction = self.inst(site);
            if !instruction.name().starts_with("global_load_dword") {
                return None;
            }
            let position_result = instruction
                .writes
                .iter()
                .filter(|w| matches!(w.0, Reg::V(_)))
                .position(|write| write.1 == value)?;
            Some((site, position_result))
        };
        let Some(sites) = data_words.iter().map(location).collect::<Option<Vec<_>>>() else {
            return Ok(None);
        };
        let address = |site: Site| {
            let instruction = self.inst(site);
            let Fields::Flat {
                addr,
                saddr,
                offset: displacement,
                ..
            } = &instruction.fields
            else {
                return Err("a global load");
            };
            self.flat_address(instruction, addr.as_ref(), saddr.as_ref(), *displacement)
        };
        let (load, first) = sites[0];
        let a0 = address(load)?;
        for (index, &(site, dword)) in sites.iter().enumerate() {
            self.runs(site, known)?;
            let address_result = address(site)?;
            let expected = a0.offset.wrapping_add(4 * (first + index) as u32);
            if (address_result.param, address_result.dynamic) != (a0.param, a0.dynamic)
                || address_result.offset.wrapping_add(4 * dword as u32) != expected
            {
                return Err("a descriptor read from the first lane of loads that do not line up");
            }
        }
        Ok(Some(Source::Fetched {
            load,
            first: first as u8,
        }))
    }

    /// Words that `v_cndmask_b32` picks by one lane mask, traced per outcome
    /// (other words are the same for both).
    fn lane_select(
        &self,
        data_words: &[Term],
        joins: &mut Vec<usize>,
        known: &mut Known,
    ) -> Result<Option<Source>, &'static str> {
        let picks: Vec<_> = data_words
            .iter()
            .map(|data_word| match *data_word {
                Term::Value(value) => self.lane_picked(value),
                Term::Const(_) => None,
            })
            .collect();
        let Some(bit_mask) = picks.iter().flatten().map(|item| item.0).next() else {
            return Ok(None);
        };
        if picks.iter().flatten().any(|item| item.0 != bit_mask) {
            return Err("a descriptor chosen per lane by several masks");
        }
        for (data_word, choice) in data_words.iter().zip(&picks) {
            if let (Term::Value(v), Some(_)) = (*data_word, choice)
                && let Some(site) = self.defs[v.0 as usize]
            {
                self.runs(site, known)?;
            }
        }
        if joins.len() >= MAX_JOINS {
            return Err("a descriptor joined too often");
        }
        joins.push(usize::MAX);
        // Each side holds where the lane's bit of the mask is set, or clear.
        let bit = self
            .lanes
            .and_then(|this_lanes| this_lanes.masks.get(&bit_mask).copied());
        let side = |set: bool| -> Vec<Term> {
            data_words
                .iter()
                .zip(&picks)
                .map(|(data_word, choice)| match choice {
                    Some((_, t, f)) => {
                        if set {
                            *t
                        } else {
                            *f
                        }
                    }
                    None => *data_word,
                })
                .collect()
        };
        let arguments = [true, false]
            .into_iter()
            .map(|set| {
                let n = known.len();
                known.extend(bit.map(|this_bit| (this_bit, set)));
                let argument = self.per_lane(&side(set), joins, known);
                known.truncate(n);
                argument
            })
            .collect::<Result<_, _>>();
        joins.pop();
        Ok(Some(Source::Lanes {
            mask: bit_mask,
            args: arguments?,
        }))
    }

    /// For `v` written by a plain `v_cndmask_b32`: the low dword of the
    /// lane mask it reads, and the dword it is where the lane's bit is set
    /// (src1), then clear (src0).
    fn lane_picked(&self, value: Value) -> Option<(Value, Term, Term)> {
        let instruction = self.def(value)?;
        let Fields::Valu(valu) = &instruction.fields else {
            return None;
        };
        let Some(Operand::Vector { reg: register, .. }) = valu.dst else {
            return None;
        };
        if instruction.name() != "v_cndmask_b32"
            || instruction.write(Reg::V(register)) != Some(value)
            || valu.abs != 0
            || valu.neg != 0
            || valu.clamp
            || valu.omod != 0
            || valu.sdwa.is_some()
            || valu.dpp.is_some()
        {
            return None;
        }
        let [clear, set, Operand::Scalar { code, .. }] = valu.src[..] else {
            return None;
        };
        let bit_mask = instruction.read(Reg::S(code))?;
        Some((
            bit_mask,
            self.raw(instruction, &set)?,
            self.raw(instruction, &clear)?,
        ))
    }

    /// Per-lane words that phis of one block join, as an if/else on a
    /// per-lane condition leaves them: traced on each edge into the block
    /// that lanes in `known` can take (other words hold on every edge).
    /// Lanes take their own paths ([`Structured`]), so each gets the value
    /// of the edge it came by; an edge they cannot take is `None` (a flow
    /// block's phi joins an arm's dwords with what lanes that skipped the
    /// arm held before, which only they read).
    fn lane_phi(
        &self,
        data_words: &[Term],
        joins: &mut Vec<usize>,
        known: &mut Known,
    ) -> Result<Option<Source>, &'static str> {
        let phi_of = |term: &Term| match *term {
            Term::Value(value) => self.phis[value.0 as usize],
            Term::Const(_) => None,
        };
        let Some((block, _)) = data_words.iter().find_map(phi_of) else {
            return Ok(None);
        };
        if data_words
            .iter()
            .filter_map(phi_of)
            .any(|(second, _)| second != block)
        {
            return Err("a descriptor joined in several blocks");
        }
        if joins.contains(&block) {
            return Err("a descriptor that changes in a loop");
        }
        let predicates = &self.p.blocks[block].preds;
        if predicates
            .iter()
            .any(|&predicate| self.rpo[predicate] >= self.rpo[block])
        {
            // shortcut: what a lane holds after some passes is not traced.
            return Err("a descriptor read from the first lane of a phi at a loop header");
        }
        let Some(lanes) = self.lanes else {
            return Err("a descriptor read from the first lane of a phi, without the lanes' paths");
        };
        // The other words must be there before the join: defined in a
        // block that dominates it, which (both dominating the access) is
        // one the join does not reach.
        for data_word in data_words {
            if let Term::Value(value) = *data_word
                && phi_of(data_word).is_none()
                && let Some((d, _)) = self.defs[value.0 as usize]
                && (d == block || self.reaches(block, d))
            {
                return Err("a descriptor partly joined by control flow");
            }
        }
        if joins.len() >= MAX_JOINS {
            return Err("a descriptor joined too often");
        }
        joins.push(block);
        let phis = &self.p.blocks[block].phis;
        let mut arguments = Vec::new();
        for (index, &predicate) in predicates.iter().enumerate() {
            let n = known.len();
            known.push((lanes.reach[predicate], true));
            if let LaneExit::Branch {
                when,
                taken: claimed,
                not_taken,
            } = lanes.exits[predicate]
                && claimed != not_taken
            {
                known.push((when, claimed == block));
            }
            let argument = if self.meet(lanes, known) {
                let edge: Vec<Term> = data_words
                    .iter()
                    .map(|data_word| match phi_of(data_word) {
                        Some((_, i)) => Term::Value(phis[i].args[index]),
                        None => *data_word,
                    })
                    .collect();
                self.per_lane(&edge, joins, known).map(Some)
            } else {
                Ok(None)
            };
            known.truncate(n);
            match argument {
                Ok(this_argument) => arguments.push(this_argument),
                Err(error) => {
                    joins.pop();
                    return Err(error);
                }
            }
        }
        joins.pop();
        Ok(Some(Source::LanePhi {
            block,
            args: arguments,
        }))
    }

    /// Whether a path leads from block `from` to block `to` (to `from`
    /// itself only through a back edge).
    fn reaches(&self, origin: usize, destination: usize) -> bool {
        let mut visited = vec![false; self.p.blocks.len()];
        let mut stack = self.p.blocks[origin].exit.successors().to_vec();
        while let Some(x) = stack.pop() {
            if x == destination {
                return true;
            }
            if mem::replace(&mut visited[x], true) {
                continue;
            }
            stack.extend(self.p.blocks[x].exit.successors());
        }
        false
    }

    /// Prove a single-block waterfall at the descriptor access. In each
    /// iteration the access serves exactly the matching lanes, and the
    /// back edge keeps exactly the other lanes active. Otherwise, why not.
    ///
    // shortcut: only the accesses are proven. Any other per-lane work in the
    // loop is taken to run once for each lane, as the access does; a body
    // whose effect adds up over the passes a lane waits through (a counter
    // before the mask is narrowed) would differ. Compilers put nothing but
    // the reads, the compares and the access in these loops.
    fn waterfall(
        &self,
        b: usize,
        accesses: &[usize],
        reads: &[Value],
    ) -> Result<Waterfall, &'static str> {
        const LOOP: &str = "a descriptor read from the first lane outside a waterfall loop";
        const SPLIT: &str = "a waterfall loop nested in another or split over blocks";
        const SELECT: &str = "a waterfall loop whose compares do not select the access's lanes";
        const RETRY: &str = "a waterfall loop whose retry does not keep the lanes still waiting";
        let access = accesses[0];
        let block = &self.p.blocks[b];
        let lanes = self.lanes.ok_or(LOOP)?;
        let exit = block.insts.last().ok_or(LOOP)?;
        if !matches!(block.exit, Exit::Branch { taken, not_taken } if taken == b && not_taken != b)
            || exit.name() != "s_cbranch_execnz"
        {
            return Err(LOOP);
        }
        let bit_mask = |low: Option<Value>, high: Option<Value>| {
            let high = if self.p.wave64 { Some(high?) } else { None };
            lanes.mask_bits(low?, high)
        };
        let exec = |instruction: &Inst| {
            bit_mask(
                instruction.read(Reg::S(EXEC)),
                instruction.read(Reg::S(EXEC + 1)),
            )
        };
        // The reads belong to this loop's own block: a loop around this one
        // (one per operand, as LLVM nests them for a per-lane image and
        // sampler) is not followed.
        if reads.iter().any(|this_read| {
            self.defs[this_read.0 as usize].is_none_or(|definition| definition.0 != b)
        }) {
            return Err(SPLIT);
        }
        let selected = exec(&block.insts[access]).ok_or(SELECT)?;
        if accesses
            .iter()
            .any(|&this_access| exec(&block.insts[this_access]) != Some(selected))
        {
            return Err(SELECT);
        }
        let retry = exec(exit).ok_or(RETRY)?;
        let first = self.defs[reads[0].0 as usize].ok_or(LOOP)?;
        let remaining = exec(self.inst(first)).ok_or(SELECT)?;
        if reads.iter().any(|this_read| {
            self.defs[this_read.0 as usize].is_none_or(|definition| {
                definition.1 >= access || exec(self.inst(definition)) != Some(remaining)
            })
        }) {
            return Err(SELECT);
        }
        let reach = (lanes.reach[b], true);
        let meet = |conditions: &[(Bool, bool)]| self.meet(lanes, conditions);
        let mut output = Waterfall::default();
        let mut required = vec![(remaining, true)];
        for (index, instruction) in block.insts[..access].iter().enumerate() {
            let Fields::Valu(valu) = &instruction.fields else {
                continue;
            };
            let Some(type_id) = instruction
                .name()
                .strip_prefix("v_cmp_eq_")
                .or(instruction.name().strip_prefix("v_cmpx_eq_"))
            else {
                continue;
            };
            let dwords = match type_id {
                "u32" | "i32" => 1,
                "u64" | "i64" => 2,
                _ => continue,
            };
            if valu.abs != 0 || valu.neg != 0 || valu.sdwa.is_some() || valu.dpp.is_some() {
                continue;
            }
            // The first lane's dwords on one side, the lane's own on the
            // other.
            let pair = |first: &Operand, operand: &Operand| -> Option<Vec<Value>> {
                let (&Operand::Scalar { code, .. }, &Operand::Vector { reg: register, .. }) =
                    (first, operand)
                else {
                    return None;
                };
                (0..dwords)
                    .map(|this_index| {
                        let Term::Value(value) =
                            self.origin(instruction.read(Reg::S(code + this_index))?)
                        else {
                            return None;
                        };
                        let lane = instruction.read(Reg::V(register + this_index))?;
                        let (_, read) = self.defs[value.0 as usize]?;
                        let same = reads.contains(&value)
                            && read < index
                            && self.lane_term(Term::Value(self.first_lane_source(value)?))
                                == self.lane_term(Term::Value(lane));
                        same.then_some(value)
                    })
                    .collect()
            };
            let (Some(a), Some(c)) = (valu.src.first(), valu.src.get(1)) else {
                continue;
            };
            if let Some(xs) = pair(a, c).or_else(|| pair(c, a)) {
                let code = if instruction.name().starts_with("v_cmpx_") {
                    EXEC
                } else if let Some(Operand::Scalar { code, .. }) = valu.dst {
                    code
                } else {
                    continue;
                };
                let Some(matched) = bit_mask(
                    instruction.write(Reg::S(code)),
                    instruction.write(Reg::S(code + 1)),
                ) else {
                    continue;
                };
                if meet(&[reach, (selected, true), (matched, false)]) {
                    continue;
                }
                required.push((matched, true));
                output.compares.push((b, index));
                for item in xs {
                    if !output.reads.contains(&item) {
                        output.reads.push(item);
                    }
                }
            }
        }
        if reads
            .iter()
            .any(|this_read| !output.reads.contains(this_read))
            || meet(&[reach, (selected, true), (remaining, false)])
        {
            return Err(SELECT);
        }
        // The access must take every match.
        required.extend([reach, (selected, false)]);
        if meet(&required) {
            return Err(SELECT);
        }
        // The retry must keep exactly the lanes that were eligible but did
        // not perform the access.
        if meet(&[reach, (retry, true), (remaining, false)])
            || meet(&[reach, (retry, true), (selected, true)])
            || meet(&[reach, (remaining, true), (selected, false), (retry, false)])
        {
            return Err(RETRY);
        }
        Ok(output)
    }

    /// A resolved sampler's machine dwords and matching masks must be local
    /// to this loop. Only the image operation may do per-lane work.
    fn sampler_waterfall_is_dead(
        &self,
        number: usize,
        access: usize,
        proof: &Waterfall,
        scalar: &[(Site, Address)],
    ) -> bool {
        let block = &self.p.blocks[number];
        if !matches!(
            block.insts[access].name(),
            "image_sample_lz"
                | "image_sample_lz_o"
                | "image_sample_l"
                | "image_sample_l_o"
                | "image_sample_c_lz"
                | "image_sample_c_lz_o"
                | "image_sample_c_l"
                | "image_sample_c_l_o"
        ) {
            return false;
        }
        let Fields::Image {
            sampler: Some(Operand::Scalar { code, dwords: 4 }),
            rsrc:
                Operand::Scalar {
                    code: resource,
                    dwords,
                },
            ..
        } = block.insts[access].fields
        else {
            return false;
        };
        let sampler_regs = code..code + 4;
        if (resource..resource + dwords).any(|index| sampler_regs.contains(&index)) {
            return false;
        }
        let mut scratch = Vec::new();
        for (index, inst) in block.insts.iter().enumerate() {
            let site = (number, index);
            let compare = proof.compares.contains(&site);
            if index == access || inst.name() == "s_cbranch_execnz" {
                continue;
            }
            if inst.name().starts_with("s_load_")
                && scalar.iter().any(|(s, first)| {
                    *s == site
                        && first.dynamic.is_none()
                        && self.layout.get(first.param).is_some_and(|p| {
                            matches!(
                                p.root,
                                RootType::Table | RootType::ResourceHeap | RootType::SamplerHeap
                            )
                        })
                })
                && !inst
                    .reads
                    .iter()
                    .any(|this_read| scratch.contains(&this_read.1))
            {
                continue;
            }
            let read = inst.name() == "v_readfirstlane_b32"
                && inst
                    .writes
                    .iter()
                    .all(|write| proof.reads.contains(&write.1));
            if !read
                && !compare
                && !matches!(
                    inst.name(),
                    "s_and_b64"
                        | "s_and_saveexec_b64"
                        | "s_xor_b64"
                        | "s_and_b32"
                        | "s_and_saveexec_b32"
                        | "s_xor_b32"
                )
            {
                return false;
            }
            if !compare
                && inst
                    .reads
                    .iter()
                    .any(|this_read| proof.reads.contains(&this_read.1))
            {
                return false;
            }
            scratch.extend(inst.writes.iter().filter_map(|&(reg, item)| {
                (!matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1)).then_some(item)
            }));
        }
        // No varying scratch data may reach the image operation itself.
        if block.insts[access].reads.iter().any(|&(reg, item)| {
            scratch.contains(&item) && !matches!(reg, Reg::S(c) if sampler_regs.contains(&c))
        }) {
            return false;
        }
        !self.p.blocks.iter().enumerate().any(|(index, block)| {
            block
                .phis
                .iter()
                .any(|phi| phi.args.iter().any(|argument| scratch.contains(argument)))
                || index != number
                    && block.insts.iter().any(|instruction| {
                        instruction
                            .reads
                            .iter()
                            .any(|this_read| scratch.contains(&this_read.1))
                    })
        })
    }

    /// Consecutive dwords of one scalar load.
    fn loaded(&self, data_words: &[Term]) -> Option<Source> {
        let Term::Value(value) = data_words[0] else {
            return None;
        };
        let load = self.defs[value.0 as usize]?;
        let instruction = self.inst(load);
        if !instruction.name().starts_with("s_load_") {
            return None;
        }
        let first = instruction
            .writes
            .iter()
            .position(|write| write.1 == value)?;
        let same = data_words.iter().enumerate().all(|(index, data_word)| {
            instruction
                .writes
                .get(first + index)
                .is_some_and(|write| *data_word == Term::Value(write.1))
        });
        same.then_some(Source::Loaded {
            load,
            first: first as u8,
        })
    }

    /// A descriptor the code keeps per lane: every dword of `words` is the
    /// first lane (`v_readfirstlane_b32`) of a VGPR that `v_mov_b32` filled
    /// from SGPRs. The console compiler does this to a descriptor loaded on
    /// both sides of a per-lane branch: the join is per lane, so it lives in
    /// VGPRs, and the instruction that needs it in SGPRs runs in a loop over
    /// the distinct values (the first lane's, the lanes holding the same,
    /// then the rest). When every scalar those moves copy is the same dword
    /// of loads from one constant address, the lanes agree and the
    /// descriptor is any of those loads.
    // shortcut: what else the VGPRs held (numbers, on paths or in lanes that
    // never read them as a descriptor) is ignored, and a move is taken to
    // leave either its source or what a move before it wrote; a descriptor
    // read per lane from memory (`global_load_*`) refuses.
    fn lane_copies(&self, data_words: &[Term]) -> Option<Source> {
        let mut loads: Vec<Site> = Vec::new();
        let mut first = None;
        for (index, data_word) in data_words.iter().enumerate() {
            let Term::Value(value) = *data_word else {
                return None;
            };
            let mut copies = Vec::new();
            if !self.scalar_copies(self.first_lane(value)?, &mut copies) {
                return None;
            }
            let mut located = false;
            for duplicate in copies {
                let Term::Value(this_value) = duplicate else {
                    continue;
                };
                let Some(site) = self.defs[this_value.0 as usize] else {
                    continue;
                };
                let load = self.inst(site);
                if !load.name().starts_with("s_load_") {
                    continue;
                }
                // Dword k of the operand is dword `first + k` of each load.
                let dword = load.writes.iter().position(|write| write.1 == this_value)?;
                let checked_sub_result = dword.checked_sub(index)?;
                if *first.get_or_insert(checked_sub_result) != checked_sub_result {
                    return None;
                }
                if !loads.contains(&site) {
                    loads.push(site);
                }
                located = true;
            }
            if !located {
                return None;
            }
        }
        let address = |site: Site| {
            let instruction = self.inst(site);
            match &instruction.fields {
                Fields::Smem {
                    base,
                    offset: displacement,
                    soffset,
                    ..
                } => self
                    .smem_address(instruction, base, *displacement, soffset)
                    .ok(),
                _ => None,
            }
        };
        let address_result = address(*loads.first()?)?;
        if address_result.dynamic.is_some()
            || loads
                .iter()
                .any(|&this_load| address(this_load) != Some(address_result))
        {
            return None;
        }
        // The handle is made where the descriptor is used, from the load's
        // operands: take a load whose base is the root parameter's own SGPR.
        loads.sort_unstable();
        let load = *loads
            .iter()
            .find(|&&this_load| self.base_from_entry(this_load))?;
        self.lane_copied.borrow_mut().extend(&loads);
        Some(Source::Loaded {
            load,
            first: first? as u8,
        })
    }

    /// The scalars (as origins) that `v_mov_b32` copies put in VGPR value
    /// `v`, through joins, moves between VGPRs and per-lane selects; a move
    /// keeps what it wrote over in the lanes it does not run. False if the
    /// VGPR may hold something read per lane from memory.
    fn scalar_copies(&self, value: Value, terms: &mut Vec<Term>) -> bool {
        let (mut visited, mut workload) = (Vec::new(), vec![value]);
        while let Some(v) = workload.pop() {
            if visited.contains(&v) {
                continue;
            }
            if visited.len() == MAX_COPIES {
                return false;
            }
            visited.push(v);
            if let Some((b, i)) = self.phis[v.0 as usize] {
                workload.extend(&self.p.blocks[b].phis[i].args);
                continue;
            }
            // An entry value, or a number some instruction computed.
            let Some(instruction) = self.def(v) else {
                continue;
            };
            if instruction.name().starts_with("global_load_") {
                return false;
            }
            let Fields::Valu(valu) = &instruction.fields else {
                continue;
            };
            let sources = match instruction.name() {
                "v_mov_b32" => 1,
                "v_cndmask_b32" => 2,
                _ => continue,
            };
            if valu.abs != 0 || valu.neg != 0 || valu.sdwa.is_some() || valu.dpp.is_some() {
                continue;
            }
            for operation in valu.src.iter().take(sources) {
                match *operation {
                    Operand::Vector { reg: register, .. } => {
                        workload.extend(instruction.read(Reg::V(register)))
                    }
                    Operand::Scalar { code, .. } if code != NULL => {
                        terms.extend(
                            instruction
                                .read(Reg::S(code))
                                .map(|this_instruction| self.origin(this_instruction)),
                        );
                    }
                    _ => {}
                }
            }
            // Lanes outside EXEC keep the old value.
            if let Some(Operand::Vector { reg: register, .. }) = valu.dst {
                workload.extend(instruction.read(Reg::V(register)));
            }
        }
        true
    }

    /// The load at `site` has a constant offset and takes its base from a
    /// root parameter's SGPR through moves alone: a value that exists
    /// wherever the descriptor is used.
    fn base_from_entry(&self, site: Site) -> bool {
        let instruction = self.inst(site);
        let Fields::Smem {
            base: Operand::Scalar { code, .. },
            soffset: Operand::Scalar { code: NULL, .. },
            ..
        } = &instruction.fields
        else {
            return false;
        };
        let Some(mut this_instruction) = instruction.read(Reg::S(*code)) else {
            return false;
        };
        loop {
            if self.inputs[this_instruction.0 as usize].is_some() {
                return true;
            }
            let Some(definition) = self.def(this_instruction) else {
                return false;
            };
            let Some(k) = definition
                .writes
                .iter()
                .position(|write| write.1 == this_instruction)
            else {
                return false;
            };
            match copy_source(definition, k) {
                Some(Moved::Value(value)) => this_instruction = value,
                _ => return false,
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Moved {
    Const(u32),
    Value(Value),
}

impl Tracer<'_> {
    /// For `v_readlane_b32` of a constant lane: the SGPR spilled to that
    /// lane, found by following the VGPR's `v_writelane_b32` writes.
    fn restored(&self, instruction: &Inst) -> Option<Moved> {
        let Fields::Valu(valu) = &instruction.fields else {
            return None;
        };
        if instruction.name() != "v_readlane_b32" {
            return None;
        }
        let [Operand::Vector { reg: register, .. }, lane] = valu.src[..] else {
            return None;
        };
        self.spilled(
            instruction.read(Reg::V(register))?,
            lane_of(lane)?,
            &mut Vec::new(),
        )
        .ok()
        .flatten()
    }

    /// What lane `lane` of VGPR value `v` holds: `Ok(None)` for a phi in
    /// `seen` (already being resolved), `Err` if not a spilled SGPR.
    fn spilled(
        &self,
        this_value: Value,
        lane: u32,
        visited: &mut Vec<Value>,
    ) -> Result<Option<Moved>, ()> {
        if let Some((b, i)) = self.phis[this_value.0 as usize] {
            if visited.contains(&this_value) {
                return Ok(None);
            }
            visited.push(this_value);
            let mut located = None;
            for &argument in &self.p.blocks[b].phis[i].args {
                if let Some(m) = self.spilled(argument, lane, visited)? {
                    if located.is_some_and(|this_located| this_located != m) {
                        return Err(());
                    }
                    located = Some(m);
                }
            }
            return Ok(located);
        }
        let instruction = self.def(this_value).ok_or(())?;
        let Fields::Valu(valu) = &instruction.fields else {
            return Err(());
        };
        let (Some(Operand::Vector { reg: register, .. }), [value, location]) =
            (valu.dst, &valu.src[..])
        else {
            return Err(());
        };
        if instruction.name() != "v_writelane_b32" {
            return Err(());
        }
        if lane_of(*location).ok_or(())? != lane {
            return self.spilled(instruction.read(Reg::V(register)).ok_or(())?, lane, visited);
        }
        match *value {
            Operand::Scalar { code, .. } if code != NULL => {
                instruction.read(Reg::S(code)).map(Moved::Value)
            }
            Operand::Literal(literal) => Some(Moved::Const(literal)),
            Operand::Const(c) => inline(c).map(Moved::Const),
            _ => None,
        }
        .map(Some)
        .ok_or(())
    }
}

/// A lane select given as a constant.
fn lane_of(operand: Operand) -> Option<u32> {
    match operand {
        Operand::Const(c) => inline(c),
        Operand::Literal(literal) => Some(literal),
        _ => None,
    }
}

/// What dword `k` of a move's result copies.
fn copy_source(instruction: &Inst, number: usize) -> Option<Moved> {
    let Fields::Sop {
        src: source, imm, ..
    } = &instruction.fields
    else {
        return None;
    };
    if instruction.name() == "s_movk_i32" {
        return Some(Moved::Const(i32::from((*imm)? as i16) as u32));
    }
    let source = source.first()?;
    match (instruction.name(), *source) {
        ("s_mov_b32" | "s_mov_b64", Operand::Scalar { code, .. }) if code != NULL => instruction
            .read(Reg::S(code + number as u8))
            .map(Moved::Value),
        ("s_mov_b32" | "s_mov_b64", Operand::Scalar { .. }) => Some(Moved::Const(0)),
        ("s_mov_b32", Operand::Literal(x)) => Some(Moved::Const(x)),
        ("s_mov_b32", Operand::Const(c)) => inline(c).map(Moved::Const),
        // shortcut: only the one-operand ways the compiler makes a constant
        // that has no inline form; fold more if descriptors need it.
        ("s_brev_b32", Operand::Const(c)) => {
            inline(c).map(|item| Moved::Const(item.reverse_bits()))
        }
        ("s_not_b32", Operand::Const(c)) => inline(c).map(|item| Moved::Const(!item)),
        // 64-bit inline integers are sign-extended.
        ("s_mov_b64", Operand::Const(c @ 128..=208)) => {
            let low = inline(c)?;
            Some(Moved::Const(if number == 0 {
                low
            } else {
                ((low as i32) >> 31) as u32
            }))
        }
        _ => None,
    }
}

/// The 32-bit value of an inline constant operand.
pub(crate) fn inline(code: u8) -> Option<u32> {
    let float = |amount: f32| Some(amount.to_bits());
    match code {
        128..=192 => Some(u32::from(code) - 128),
        193..=208 => Some((192 - i32::from(code)) as u32),
        240 => float(0.5),
        241 => float(-0.5),
        242 => float(1.0),
        243 => float(-1.0),
        244 => float(2.0),
        245 => float(-2.0),
        246 => float(4.0),
        247 => float(-4.0),
        248 => Some(0x3E22_F983),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn resolved_sampler_waterfall_collapses_only_when_its_words_are_local() {
    fn track_sampler(escape: bool) -> Resources {
        let mut data_words = vec![
            0xBE99_0380u32, // s_mov_b32 s25, 0
            0xBEB9_0380,    // s_mov_b32 s57, 0
            0xF408_020C,
            0xFA00_0410, // s_load_dwordx4 s[8:11], s[24:25], 0x410
            0x7EA0_0208,
            0x7EA2_0209,
            0x7EA4_020A,
            0x7EA6_020B, // v80:v83 = s8:s11
            0xBEA8_047E, // s_mov_b64 s[40:41], exec
            // Waterfall header: read both dword pairs of the sampler.
            0x7E40_0550,
            0x7E42_0551,
            0x7E44_0552,
            0x7E46_0553,
            0x7DC4_A020, // v_cmp_eq_u64 vcc, s[32:33], v[80:81]
            0xD4E2_0006,
            0x0002_A422, // v_cmp_eq_u64 s[6:7], s[34:35], v[82:83]
            0x8786_066A, // s_and_b64 s[6:7], vcc, s[6:7]
            0xBE86_2406, // s_and_saveexec_b64 s[6:7], s[6:7]
            0xF40C_021C,
            0xFA00_0160, // s_load_dwordx8 s[8:15], s[56:57], 0x160
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0xF09C_0100,
            0x0102_7B7A, // image_sample_lz v123, v122, s[8:15], s[32:35]
            0x89FE_067E, // s_xor_b64 exec, exec, s[6:7]
            0xBF89_FFF0, // s_cbranch_execnz to the header
            0xBEFE_0428, // s_mov_b64 exec, s[40:41]
        ];
        if escape {
            data_words.push(0xBE80_0320); // s_mov_b32 s0, s32 (sampler dword used as data)
        }
        data_words.push(0xBF81_0000); // s_endpgm
        let raw_bytes: Vec<_> = data_words.into_iter().flat_map(u32::to_le_bytes).collect();
        let program = ir::build(&raw_bytes, true, 124).unwrap();
        let structured = crate::structure::structure(&program).unwrap();
        let layout =
            [(RootType::SamplerHeap, 24), (RootType::ResourceHeap, 56)].map(|(root, user_data)| {
                RootParam {
                    root,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data,
                    slot: 0,
                }
            });
        track(&program, &layout, HwStage::Cs, Some(&structured)).unwrap()
    }

    let resolved = track_sampler(false);
    assert_eq!(resolved.waterfall.reads.len(), 4);
    assert_eq!(resolved.waterfall.compares.len(), 2);
    let live_words = track_sampler(true);
    assert!(live_words.waterfall.reads.is_empty());
    assert!(live_words.waterfall.compares.is_empty());
}
