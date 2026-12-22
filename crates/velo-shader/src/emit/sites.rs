//! Host ray queries in place of the console compiler's inlined structure walks.
//!
//! The title's trace programs are D3D12 inline ray tracing compiled for the console: each
//! query is a walk of the console's own structure format, inlined into the program. The
//! programs listed here by hash have such a walk replaced, at decode time, by synthetic instructions that the lowering turns into a host ray query on a host
//! structure the layer builds (`velo-gpu` `rt`). Everything else of the program is
//! translated as before; a program not listed, or one whose code does not pass every check
//! below, is translated with its walks.
//!
//! A site, in the program's console code (byte offsets):
//! - **E**, the block the walk's loop is entered at from outside it, and **X**, the block
//!   the walk leaves to; **W**, the blocks reachable from E without passing X, is the walk.
//! - the node test in W the walk starts at (`image_bvh64_intersect_ray`, or in the 32-bit
//!   form `image_bvh_intersect_ray` on the top level, with a second one on the bottom level),
//!   whose operands name the ray's registers: t max, origin, direction (the walk changes
//!   them inside W; at E they hold the ray the query was given);
//! - the scalar load of the structure view (an SRV of a ray-tracing structure in a
//!   descriptor table) the walk starts from, and the loads outside W of the structure's
//!   root pointer (header +48), which become the constant 1: a non-empty root, whose
//!   emptiness the host query decides instead;
//! - the query's flags, instance mask and t min (a constant, or a register the walk's
//!   triangle test reads), read from the walk's code; where the walk takes flags per lane
//!   from a register (already in D3D's encoding), that register, whose bits the query's
//!   trace adds to the constant flags;
//! - the registers the code after X reads of what W wrote, each with its meaning;
//! - the loads after X of fields of the committed hit's instance and triangle,
//!   through the node pointers the walk leaves, each with its field;
//! - where the walk runs title code for each non-opaque candidate (a candidate body):
//!   the body's first instruction C and the instruction J where the walk takes over
//!   again, the register whose value decides a commit and the value (or the value it must
//!   not have) that commits, the candidate registers the body reads with their meanings, and
//!   the body's loads of the candidate's fields;
//! - the other sites of a group: sites whose committed hits code after them reads at a join
//!   of their lanes (two for a pair; a near walk, its continuation and the far walk on the
//!   lanes both missed for three), which write the same committed field registers.
//!
//! Checked against the code before anything is replaced ([`plan`]), each by name in the
//! reason a program is left as it was: one entry and one exit; the node tests in W are
//! exactly the listed ones, the first names the listed ray registers and takes its nodes'
//! addresses from the listed view; W stores nothing and exports nothing (LDS writes aside:
//! the walk's stack) and holds no LDS atomic but the exchange that pops that stack; EXEC at
//! X is EXEC at E; every value W defines that is read after it is in a listed register, and
//! a node pointer it leaves is read only by the committed-status test and as the address of
//! listed loads; every memory access outside W whose address comes from a structure view or
//! a node pointer is a listed load, and a field load's bits the query does not give are
//! dropped by each use. A body is entered only at C and left only to J, holds no node test,
//! LDS access, scalar load or cross-lane operation, writes no output, and reads of what the
//! walk defines only the candidate registers; the walk after J takes the candidate's node
//! pointer exactly where the decision register holds the listed commit value. A lane-flags
//! register the walk reads and does not write.
//!
//! A site without a body becomes one query at E. A site with a body
//! becomes a per-lane `Proceed` loop around the body, which stays as it is: E traces the
//! ray, the loop head steps the query, the edge into C gives the candidate registers and
//! fields, J commits where the decision says so, and the edge out to X gives the committed
//! hit's outputs and fields; each listed field load becomes a copy of its field's register.
//!
//! A wave64 program (on a host of 32-lane waves each console wave is two host waves that meet
//! in group barriers and exchange what crosses their halves, `lower.rs`) is substituted as a
//! wave32 one is, with its lane masks read as register pairs: EXEC at X as at E by pairs
//! ([`exec_kept`]), VCC kept as a pair, and the loops over the lanes' values with
//! `s_andn2_wrexec_b64` ([`lane_loop`]). What the substitution leaves is per lane: a query reads
//! and writes only its own lane's registers under its lane's bit of EXEC, so the two halves of
//! a console wave need nothing of each other for it. Refused, by name: a thread group that
//! ends in part of a console wave past 32 threads ([`whole_waves`]); a body run once per
//! instance, or one with a first lane's read that is not a loop over the lanes' values, a
//! resource loop proven per lane, or one the entry makes the lane's own ([`wave64_body_check`],
//! [`Entry::own_lanes`]); and, in the lowering, any meeting of the two host waves inside a
//! site's per-lane candidate loop ([`candidate_loops`]).
//!
//! Diagnostics builds substitute as release builds do; a site with a body there also counts
//! its lanes, candidates, commits and hits into the counters the host reads back
//! ([`SLOT_RT_COUNTS`]), and keeps samples of the hits.
//!
//! The table holds offsets in the program's code and small constants read from it, as
//! [`crate::emit`]'s rules by hash do; the comments say in words what the code does.

use super::by_hash;
use super::by_hash::Feed;
use super::made;
use crate::Container;
use crate::NativeProgram;
use crate::RootType;
use crate::gfx10::NULL;
use crate::gfx10::Valu;
use crate::ir;
use crate::ir::NONE;
use crate::ir::Phi;
use crate::ir::VCC;
use crate::native::StageIo;
use crate::resource::Resources;
use crate::structure;
use crate::structure::LaneExit;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::iter;
use std::mem;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;

use crate::det::{HashMap, HashSet};

use crate::ShaderError;
use crate::gfx10::{Encoding, Fields, Instruction, Operand};
use crate::ir::{Block, EXEC, Exit, Inst, Program, Reg, Value};
use crate::structure::{Atom, Bool, Bools, Structured};

/// Whether the sites with a candidate body count their lanes, candidates, commits and hits
/// and keep samples of the hits ([`SLOT_RT_COUNTS`]; diagnostics builds).
pub fn counted() -> bool {
    cfg!(feature = "diagnostics")
}

/// Committed triangle source for a device-qualified translation profile.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrianglePositions {
    Pool,
    Sm610,
    NvapiOp98,
}

pub const NVAPI_REGISTER: u32 = 127;
pub const NVAPI_SPACE: u32 = 99;
const HOST_NVAPI_OP98: u8 = 16;
const HOST_INITIALIZED: u8 = 1;
const HOST_RAY_QUERIES: u8 = 2;
const HOST_TRIANGLE_POSITIONS: u8 = 4;
const HOST_COMMITTED_GUARD: u8 = 8;

// Device capabilities are published together before the runtime makes cache keys.
static HOST_RT: AtomicU8 = AtomicU8::new(0);

/// Records the selected device's capabilities for RT translation.
pub fn set_host_rt(queries: bool, triangle_positions: bool, committed_guard: bool) {
    set_host_rt_mode(
        queries,
        if triangle_positions {
            TrianglePositions::Sm610
        } else {
            TrianglePositions::Pool
        },
        committed_guard,
    );
}

/// Selects an explicit source. The runtime must qualify the extension before publishing it.
pub fn set_host_rt_mode(queries: bool, positions: TrianglePositions, committed_guard: bool) {
    let bit_pattern = HOST_INITIALIZED
        | (u8::from(queries) * HOST_RAY_QUERIES)
        | (u8::from(queries && positions == TrianglePositions::Sm610) * HOST_TRIANGLE_POSITIONS)
        | (u8::from(queries && positions == TrianglePositions::NvapiOp98) * HOST_NVAPI_OP98)
        | (u8::from(queries && committed_guard) * HOST_COMMITTED_GUARD);
    HOST_RT.store(bit_pattern, Ordering::Release);
}

/// Whether device selection has finished.
pub fn host_rt_initialized() -> bool {
    HOST_RT.load(Ordering::Acquire) & HOST_INITIALIZED != 0
}

/// Whether listed walks become host ray queries. Offline translation assumes tier 1.1
/// and emits SM 6.6 unless an explicit device profile has been installed.
pub fn host_ray_queries() -> bool {
    static SOFTWARE: OnceLock<bool> = OnceLock::new();
    let software = *SOFTWARE
        .get_or_init(|| env::var("VELO_SOFTWARE_RT").is_ok_and(|v| matches!(v.trim(), "1" | "on")));
    let host = HOST_RT.load(Ordering::Acquire);
    !software && (host & HOST_INITIALIZED == 0 || host & HOST_RAY_QUERIES != 0)
}

/// Whether extended RT translations fetch triangle positions from the acceleration structure.
pub fn triangle_positions_6_10() -> bool {
    HOST_RT.load(Ordering::Acquire) & HOST_TRIANGLE_POSITIONS != 0
}

/// Offline translation can explicitly request the NVIDIA ABI. A device
/// profile, including a failed or unavailable probe, always takes precedence.
pub fn nvapi_op98() -> bool {
    let host = HOST_RT.load(Ordering::Acquire);
    if host & HOST_INITIALIZED != 0 {
        return host & HOST_NVAPI_OP98 != 0;
    }
    static OFFLINE: OnceLock<bool> = OnceLock::new();
    *OFFLINE.get_or_init(|| env::var("VELO_RT_NVAPI_NATIVE").is_ok_and(|value| value == "1"))
}

pub(crate) fn has_vertex_consumers(digest: u64) -> bool {
    table()
        .iter()
        .any(|item| item.hash == digest && item.sites.iter().any(Site::needs_triangle_vertices))
}

/// Guard all committed queries on affected Intel devices.
pub(crate) fn committed_guard() -> bool {
    HOST_RT.load(Ordering::Acquire) & HOST_COMMITTED_GUARD != 0
}

/// Whether any registered site of this program consumes extended triangle fields.
pub(crate) fn has_extended_fields(digest: u64) -> bool {
    table()
        .iter()
        .any(|item| item.hash == digest && item.sites.iter().any(Site::extended_fields))
}

/// D3D12 ray flags.
const FORCE_OPAQUE: u32 = 0x1;
const FORCE_NON_OPAQUE: u32 = 0x2;
const ACCEPT_FIRST_HIT_AND_END_SEARCH: u32 = 0x4;
const CULL_BACK_FACING_TRIANGLES: u32 = 0x10;
const CULL_FRONT_FACING_TRIANGLES: u32 = 0x20;
/// (the far sun-shadow walks take it per lane, [`Site::lane_flags`]; the distant shadows'
/// contact rays as a constant)
const CULL_NON_OPAQUE: u32 = 0x80;
const SKIP_PROCEDURAL_PRIMITIVES: u32 = 0x200;

/// Disable only for debugging traversal of procedural geometry.
pub(super) fn skip_procedural() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !env::var("VELO_RT_SKIP_PROCEDURAL").is_ok_and(|value| value.trim() == "0"))
}

/// The high bit of [`Site::mask`]: its low byte names the SGPR that holds the instance mask
/// at E (the program picks it at run time) instead of being the mask itself.
pub(crate) const MASK_SGPR: u32 = 0x8000_0000;

/// The instance mask held in `s<reg>` at E ([`MASK_SGPR`]).
const fn mask_s(register: u8) -> u32 {
    MASK_SGPR | register as u32
}

/// The bit of an element of [`Site::ray`] that makes its low byte name an SGPR: one the walk
/// copies into the node test's register (`v_mov_b32` in the test's block, the last write of
/// that register before the test) and does not write, whose value at E the query takes. A
/// walk whose ray direction is uniform keeps it in scalars and copies it into the test's
/// operands just before the test, after reusing those VGPRs; at E they hold something else.
pub(crate) const RAY_SGPR: u16 = 0x100;

/// The ray element held in `s<reg>` ([`RAY_SGPR`]).
const fn ray_s(register: u8) -> u16 {
    RAY_SGPR | register as u16
}

/// The register an element of [`Site::ray`] names.
pub(crate) fn ray_reg(number: u16) -> Reg {
    if number & RAY_SGPR != 0 {
        Reg::S(number as u8)
    } else {
        Reg::V(number as u8)
    }
}

/// The high bit of [`Site::view`] (above any code offset): the view load reads a descriptor
/// the program picks from the view heap by an index it computes (`RootType::ResourceHeap`), not
/// one at a fixed place of a table. The query traces the structure the heap shows at that
/// slot (`ResourceDescriptorHeap`; the host shows a host top level at each slot the title
/// wrote with a structure view), and takes no structure slot ([`SLOT_RTAS`]). An index past
/// the title's slots traces nothing: a miss.
pub(crate) const HEAP_VIEW: usize = 1 << 31;

/// The view loaded at `offset` from the view heap ([`HEAP_VIEW`]).
const fn heap(displacement: usize) -> usize {
    HEAP_VIEW | displacement
}

/// What a register holds: after X, of the committed hit; at a candidate body's first
/// instruction, of the candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Meaning {
    /// The walk's committed node pointer, 0 when it enters the walk and a triangle's pointer
    /// after a commit (never 0, its type bit 2 clear): the query gives 1 on a hit, 0 on a
    /// miss. Read only by the committed-status test ([`status_test`]), which gives the same
    /// for both, and, where the site lists field loads, as an operand of address arithmetic
    /// that ends in listed loads ([`memory_check`]). A candidate's triangle pointer: 1.
    Hit,
    /// The instance's pointer: as [`Meaning::Hit`].
    Instance,
    /// The walk's iteration count, 0 when it enters the walk: 0 (the query has no cap). A
    /// candidate's: the instance's front-counter-clockwise bit, which a body XORs into a
    /// hit kind it is given before that bit ([`Meaning::HitKind`]): 0, since the query's
    /// front face already holds the instance's winding.
    Zero,
    /// The walk's t max, which each commit shortens to the committed t: the committed t on
    /// a hit, else the register's value at E.
    CommittedTOrEntry,
    /// A candidate's t.
    T,
    /// D3D12's hit kind, 0xFE for a front face and 0xFF for a back face (the console computes
    /// it from the denominator's sign and the instance's counter-clockwise flag, which the
    /// host's front face holds). Committed: the register's value at E on a miss. A
    /// candidate's may be the kind from the denominator's sign alone, where the body XORs
    /// the instance's flag in itself from a register that then has [`Meaning::Zero`].
    HitKind,
    /// A candidate's face before the instance's winding, as the console has it: the
    /// reciprocal of the triangle test's denominator, which a body reads only for its sign, in
    /// compares with 0 ([`facing_check`]), and makes the hit kind from (positive 0xFE, before
    /// the instance's counter-clockwise bit, a candidate register of [`Meaning::Zero`]; the
    /// 32-bit walk's third view, `0fa0a1fcb90a8d21` at 0x6158): 1.0 for the
    /// query's front face, -1.0 for a back face. Candidates only.
    Facing,
    /// The barycentrics, the console's I and J over the denominator: bary.x, bary.y.
    /// Committed: the register's value at E on a miss.
    BaryI,
    BaryJ,
    /// A scalar candidate register ([`Body::scalars`]) holding a part of the candidate
    /// instance's node address the walk made: a dword of its node offset (its pointer
    /// `>> 3 << 6`), or a constant the walk masks the view's base with. Read only by address
    /// arithmetic that ends in listed loads ([`memory_check`]), which the query's fields
    /// replace: 0.
    Offset,
    /// An output of a site without a candidate body: the walk's wave stack register, which
    /// it writes with `v_writelane_b32` (a lane write whatever EXEC is: on the console the
    /// lanes of the wave the walk does not run are left with stack words in it), and which the
    /// code after X reads across lanes (DPP), where those lanes' words would show. The
    /// translation of the walk writes only the lanes that run it (its lane writes are per
    /// lane), and so does the query: the register's value at E. In the lanes that run the
    /// walk, X's code writes the register before it reads it ([`stack_check`]), so what the
    /// query gives there is never read.
    Stack,
}

impl Meaning {
    /// Whether the query reads the register's value at E (the value it keeps on a miss).
    fn reads_entry(self) -> bool {
        matches!(
            self,
            Meaning::CommittedTOrEntry
                | Meaning::HitKind
                | Meaning::BaryI
                | Meaning::BaryJ
                | Meaning::Stack
        )
    }

    /// A node pointer (or a node offset): read only by the status test and address
    /// arithmetic.
    fn pointer(self) -> bool {
        matches!(self, Meaning::Hit | Meaning::Instance | Meaning::Offset)
    }
}

/// A field of the console's structure a listed load reads, and what the query
/// gives for it: of the candidate inside a body, of the committed hit after X.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Field {
    /// Instance +48: InstanceID in bits 0-23. The mask in bits 24-31 has no ray-query
    /// getter: those bits are 0, and every use of the load must clear them.
    InstanceId,
    /// Instance +52: the contribution to the hit group index in bits 0-23. The instance
    /// flags in bits 24-31 likewise.
    Contribution,
    /// Instance +56 or +60: only a base for further listed loads; 0.
    Base,
    /// Instance +112: InstanceIndex.
    InstanceIndex,
    /// Triangle +48: GeometryIndex << 8. Bit 0 (the geometry's opaque flag on the console)
    /// is 0, and every use must clear it.
    Geometry,
    /// Triangle +52 or +56, chosen by the node pointer's kind (`& 7`): PrimitiveIndex (the
    /// query's hit is one triangle, whichever of a node's two the console's pointer named).
    Primitive,
    /// Instance +0 to +47, read as up to four dwords from element `k`: the instance's
    /// object-to-world 3x4 matrix, row by row (`CommittedObjectToWorld3x4`). Committed only,
    /// after X ([`Site::extended_fields`]).
    ObjectToWorld(u8),
    /// The triangle's corners, read as three dwords from element `k` (0, 3 or 6): the query
    /// has no getter for them (but for a shader model 6.10 preview's, which no translated
    /// program has). The host keeps a copy of each bottom level's triangles in its bottom-
    /// level space (`velo-gpu` `rt`: the pool at [`SLOT_POOL`], each top level's array of
    /// copies by instance at [`SLOT_INSTANCES`] + view), from which the committed triangle's
    /// come: element 3 its first corner, 0 its second, 6 its third (the title's order 0x09,
    /// [`Field::TriangleOrder`]). Where there is no copy (an instance whose bottom level
    /// has none, an index past it), three made-up object-space corners stand in
    /// (`synthetic_triangle` of the lowering's ray queries), whose face is square to the ray.
    /// The code after X makes the hit's geometric normal from them, which for a front face
    /// faces the ray's origin either way. Committed only, as [`Field::ObjectToWorld`].
    TriangleVertex(u8),
    /// Triangle +60: the corners' order in the node, which only makes the corners' addresses
    /// (whose loads are [`Field::TriangleVertex`]): 0x09, the order 0, 1, 2.
    TriangleOrder,
    /// Bottom structure header +60, read beside the corners: where its sign bit is set, three
    /// exponent bytes that scale them, and in bits 24 to 29 a 3x3 matrix from a table of the
    /// program's own that turns their normal: 0, neither (the host's corners are floats in
    /// the bottom level's space, as the stand-in ones are). Not a base: its value is no
    /// structure address.
    Scale,
}

/// Field registers per query ([`Field::slot`]): those a candidate body's query has.
pub(crate) const FIELD_REGS: u8 = 5;
/// Committed field registers of a site that lists matrix or corner loads
/// ([`Site::extended_fields`]): the five, the matrix's 12 elements and the corners' 9. Its
/// group's block has as many ([`spares_of`]).
pub(crate) const EXTENDED_FIELD_REGS: u8 = 26;

impl Field {
    /// Its register among a query's field registers; `None`: a constant ([`Self::constant`]).
    pub(crate) fn slot(self) -> Option<u8> {
        match self {
            Field::InstanceId => Some(0),
            Field::Contribution => Some(1),
            Field::InstanceIndex => Some(2),
            Field::Geometry => Some(3),
            Field::Primitive => Some(4),
            Field::ObjectToWorld(object_to_world) => Some(5 + object_to_world),
            Field::TriangleVertex(triangle_vertex) => Some(17 + triangle_vertex),
            Field::Base | Field::TriangleOrder | Field::Scale => None,
        }
    }

    /// The constant a load of a field without a register becomes.
    fn constant(self) -> u8 {
        match self {
            Field::TriangleOrder => 0x09,
            _ => 0,
        }
    }

    /// Matrix or corner elements: what only a site that lists them has registers for.
    fn extended(self) -> bool {
        matches!(self, Field::ObjectToWorld(_) | Field::TriangleVertex(_))
    }

    /// The bits the query does not give, which no use of the load may keep.
    fn unknown(self) -> u32 {
        match self {
            Field::InstanceId | Field::Contribution => 0xFF00_0000,
            Field::Geometry => 1,
            _ => 0,
        }
    }
}

/// A candidate body: the title code the walk runs for a non-opaque candidate,
/// kept as it is inside a per-lane `Proceed` loop. Offsets are of instructions; a block is
/// split where one falls inside it.
#[derive(Debug)]
pub(crate) struct Body {
    /// The body's first instruction.
    pub c: usize,
    /// The instruction where the walk takes over again: the select that copies the
    /// candidate into the committed registers where the decision register holds the commit
    /// value. It and the walk after it go; a `CommitNonOpaqueTriangleHit` takes its place.
    pub j: usize,
    /// The decision register (a VGPR) and the values of it that commit.
    pub decision: u8,
    pub commit: Commit,
    /// The candidate registers the body reads, with their meanings.
    pub candidates: &'static [(u8, Meaning)],
    /// The loads through the candidate pointers inside the body.
    pub loads: &'static [(usize, Field)],
    /// The scalar candidate registers the body reads (SGPRs below VCC), with their meanings:
    /// in the 32-bit form the walk keeps the candidate's instance in scalars, the whole wave
    /// at one instance ([`Meaning::Instance`], read as not 0, and [`Meaning::Offset`]), and
    /// where the body makes a hit kind from the candidate's face, the instance's flags whose
    /// counter-clockwise bit it XORs in ([`Meaning::Zero`], as a vector candidate's: the
    /// 32-bit screen probes, 3adb6fc86da11a5b).
    pub scalars: &'static [(u8, Meaning)],
}

/// Which values of a body's decision register commit the candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Commit {
    /// This value.
    Eq(u32),
    /// Any value but this one.
    Ne(u32),
}

/// The query's t min.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Tmin {
    Const(f32),
    /// A VGPR the walk does not write, which the walk's triangle test (the instruction at
    /// `test`, in W) compares t against: its value at E.
    Reg {
        reg: u8,
        test: usize,
    },
}

/// One query site of a program.
#[derive(Debug)]
pub(crate) struct Site {
    pub entry: usize,
    pub exit: usize,
    /// The node test inside W the walk starts at (the top level's in the 32-bit form).
    pub test: usize,
    /// The 32-bit form: the bottom level's node test inside W. `None`: the 64-bit form, one
    /// node test for both levels.
    pub bottom: Option<usize>,
    /// The ray as the node test names it: t max, origin x y z, direction x y z (VGPRs, or an
    /// SGPR the walk copies into the test's VGPR: [`RAY_SGPR`]).
    pub ray: [u16; 7],
    /// The `s_load_dwordx4` of the structure view, with [`HEAP_VIEW`] where it reads the
    /// view heap at a computed index ([`Self::view_load`], [`Self::heap_view`]).
    pub view: usize,
    /// The loads of the structure's root pointer outside W.
    pub roots: &'static [usize],
    /// The query's constant flags: `AllocateRayQuery`'s, and `TraceRayInline`'s where
    /// `lane_flags` is `None`.
    pub flags: u32,
    /// A VGPR holding ray flags per lane in D3D's encoding (the walk reads it and does not
    /// write it): `TraceRayInline` takes `flags` OR its value at E. `None`: `flags` alone.
    pub lane_flags: Option<u8>,
    pub mask: u32,
    pub tmin: Tmin,
    pub outputs: &'static [(u8, Meaning)],
    /// The loads of committed fields after X. For a group, each load is listed with one of
    /// its sites (those at the join after all of them with the first) and takes its address
    /// from any of the group's committed pointers.
    pub loads: &'static [(usize, Field)],
    pub body: Option<Body>,
    /// The other sites of its group (their places in the program), each naming the same
    /// group: they write the same committed field registers, each under its own lanes, so
    /// that a load at a join of their lanes reads the fields of the site that committed
    /// last there, as the console's shared committed pointers name it. Empty: none.
    pub group: &'static [usize],
}

impl Site {
    /// The offset of the view load.
    pub(crate) fn view_load(&self) -> usize {
        self.view & !HEAP_VIEW
    }

    /// Whether the view load reads the view heap at a computed index ([`HEAP_VIEW`]).
    pub(crate) fn heap_view(&self) -> bool {
        self.view & HEAP_VIEW != 0
    }

    /// Whether a candidate body reads `r` as it was at E: an output that holds what the walk
    /// has committed (the committed hit, its t or kind or barycentrics, its instance) at a site
    /// that accepts the first hit. A commit ends the lane's walk, so its body runs before any
    /// commit, when the walk still holds the output's value at E; the substituted program
    /// writes the outputs only at X. (Not an output the walk counts in, [`Meaning::Zero`].)
    pub(crate) fn entry_in_body(&self, r: Reg) -> bool {
        use Meaning::*;
        self.flags & ACCEPT_FIRST_HIT_AND_END_SEARCH != 0
            && matches!(r, Reg::V(v) if self.outputs.iter().any(|o| {
                o.0 == v && matches!(o.1, Hit | Instance | CommittedTOrEntry | HitKind | BaryI | BaryJ)
            }))
    }

    /// Whether `r` is one of the listed outputs.
    fn output(&self, register: Reg) -> bool {
        self.meaning(register).is_some()
    }

    fn meaning(&self, register: Reg) -> Option<Meaning> {
        match register {
            Reg::V(v) => self
                .outputs
                .iter()
                .find(|output| output.0 == v)
                .map(|output| output.1),
            _ => None,
        }
    }

    /// Whether `r` is one of the body's candidate registers (vector or scalar).
    fn candidate(&self, register: Reg) -> bool {
        match (register, &self.body) {
            (Reg::V(v), Some(content)) => content
                .candidates
                .iter()
                .any(|this_candidate| this_candidate.0 == v),
            (Reg::S(s), Some(content)) => content.scalars.iter().any(|scalar| scalar.0 == s),
            _ => false,
        }
    }

    /// The registers the query's trace reads besides EXEC: the ray, t min's register and the
    /// lane-flags register.
    fn ray_inputs(&self) -> Vec<Reg> {
        let mut registers: Vec<Reg> = self.ray.iter().map(|&this_ray| ray_reg(this_ray)).collect();
        if let Tmin::Reg { reg: register, .. } = self.tmin {
            registers.push(Reg::V(register));
        }
        registers.extend(self.lane_flags.map(Reg::V));
        if self.mask & MASK_SGPR != 0 {
            registers.push(Reg::S(self.mask as u8));
        }
        dedup(registers)
    }

    /// The site and the other sites of its group, in order.
    fn members(&self, number: usize) -> Vec<usize> {
        let mut g: Vec<usize> = iter::once(number)
            .chain(self.group.iter().copied())
            .collect();
        g.sort_unstable();
        g.dedup();
        g
    }

    /// Whether the site becomes one query at E, without a loop: it has no candidate body, or
    /// its flags force every triangle opaque, so that no candidate reaches its body. Such a
    /// body is listed only for the checks, which take it as they take a body the loop keeps
    /// (and so allow it a scalar load or a cross-lane operation: it is not emitted).
    pub(crate) fn opaque_query(&self) -> bool {
        self.body.is_none() || self.flags & FORCE_OPAQUE != 0
    }

    /// Whether the site's query gives the committed hit's fields beyond the hit, zero and
    /// t: one query at E ([`Self::opaque_query`]) that lists matrix or corner loads, or gives
    /// the instance pointer, hit kind or barycentrics (the other sites of a group list no
    /// loads: the first lists those after them all); a site whose query runs its body where
    /// it or another site of its group lists matrix or corner loads (its X' gives them).
    /// Its committed field registers are then [`EXTENDED_FIELD_REGS`]. No other site's
    /// translation changes.
    pub(crate) fn extended_fields(&self) -> bool {
        use Meaning::*;
        let lists = |site: &Site| site.loads.iter().any(|load| load.1.extended());
        if self.opaque_query() {
            lists(self)
                || self
                    .outputs
                    .iter()
                    .any(|o| matches!(o.1, Instance | HitKind | BaryI | BaryJ))
        } else {
            lists(self) || self.group_sites().into_iter().any(lists)
        }
    }

    /// Every member writes the same committed field registers. A corner load at
    /// the join may be listed on a different member from the one that traced.
    pub(crate) fn needs_triangle_vertices(&self) -> bool {
        let consumes = |site: &Site| {
            site.loads
                .iter()
                .any(|&(_, f)| matches!(f, Field::TriangleVertex(_)))
        };
        consumes(self) || self.group_sites().into_iter().any(consumes)
    }

    /// The other sites of its group, where the site is one of the table's (found by its
    /// place) or of the entry the site finder is having checked; none for a site made
    /// elsewhere (the tests').
    fn group_sites(&self) -> Vec<&'static Site> {
        if self.group.is_empty() {
            return Vec::new();
        }
        // (or of the entry the site finder is having checked: [`FOUND`])
        let owned = |entry: &&'static Entry| entry.sites.iter().any(|site| ptr::eq(site, self));
        let Some(record) = table()
            .iter()
            .find(owned)
            .or_else(|| FOUND.with(Cell::get).filter(|item| owned(item)))
        else {
            return Vec::new();
        };
        self.group
            .iter()
            .filter_map(|&this_group| record.sites.get(this_group))
            .collect()
    }

    /// Its committed field registers.
    pub(crate) fn committed_field_count(&self) -> u8 {
        if self.extended_fields() {
            EXTENDED_FIELD_REGS
        } else {
            FIELD_REGS
        }
    }

    /// The outputs whose value at E the query keeps on a miss.
    fn entry_outputs(&self) -> Vec<Reg> {
        self.outputs
            .iter()
            .filter(|output| output.1.reads_entry())
            .map(|output| Reg::V(output.0))
            .collect()
    }

    /// Whether the query's committed t is an output.
    pub(crate) fn needs_t(&self) -> bool {
        self.outputs
            .iter()
            .any(|output| output.1 == Meaning::CommittedTOrEntry)
    }

    /// The registers the query reads besides EXEC: the ray, t min's register, and the
    /// outputs whose value at E it gives on a miss.
    fn inputs(&self) -> Vec<Reg> {
        dedup(
            self.ray_inputs()
                .into_iter()
                .chain(self.entry_outputs())
                .collect(),
        )
    }
}

/// `regs` without repeats, in order.
fn dedup(registers: Vec<Reg>) -> Vec<Reg> {
    let mut output: Vec<Reg> = Vec::with_capacity(registers.len());
    for register in registers {
        if !output.contains(&register) {
            output.push(register);
        }
    }
    output
}

struct Entry {
    hash: u64,
    /// VGPRs the walks define that the code after X reads only where it wrote them again, by a
    /// reason the lane conditions do not follow (the entry's comments give it for each): the
    /// live-out check (check 4) lets them through. Their values after X are then no one's.
    unread: &'static [u8],
    /// The `v_readfirstlane_b32`s in the sites' candidate bodies (run once per instance,
    /// [`Range::waterfall`], or per lane in the 64-bit form) of a value the lanes the console
    /// runs the body with together may not share, which the translation makes each lane's own
    /// read of its own value ([`own_lane_check`] proves that this is a per-lane form of the
    /// program: every use of what such a read gives is a vector instruction's operand, in a
    /// lane that ran the read; or the read picks a descriptor, which each lane then loads for
    /// itself, and whose dwords only buffer loads in such lanes read as their resource).
    ///
    /// Why that is the console's program: the lanes in a body together are those whose walks
    /// had a candidate at one pass (at one instance, in the 32-bit form), which the console's
    /// walk order over its own structure decides and the host query does not reproduce (nor
    /// can any form of the substitution: the host's walk is another). A lane's work in the
    /// body depends on the other lanes only by its first lanes' reads ([`check_body`] refuses
    /// every other operation across lanes; a loop over the lanes' values serves each lane its
    /// own), so with every such read of a value the lanes may not share made the lane's own,
    /// each lane does what the console does for it when it runs the body alone (no other
    /// lane's walk with a candidate at that pass, a walk order the console may take as well as
    /// any other): the console's result wherever the lanes together share the value, which the
    /// title's code takes them to.
    own_lanes: &'static [usize],
    /// The loops after X the checks and the translation take pass by pass ([`unrolled`]),
    /// each by the offset of its head: a loop whose pass count the program fixes (scalar
    /// constants), copied once per pass, each copy with what its pass's scalars decide.
    unrolled: &'static [usize],
    sites: &'static [Site],
}

const ENTRIES: &[Entry] = include!("sites/table.rs");
/// The table, at one address ([`ENTRIES`] is a constant, which each use may copy): a site's
/// entry is found by the site's address (`Site::group_sites`).
static LISTED: &[Entry] = ENTRIES;

/// The table as the translator reads it: the listed entries, then those read from files on this
/// computer (`VELO_SITES_LOCAL`, see [`local`]; with `VELO_SITES_LOCAL_ONLY=1` those alone). Read
/// once; a listed program keeps its place.
fn table() -> &'static [Entry] {
    static TABLE: OnceLock<&'static [Entry]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let only = local::only();
        let read = local::load(&|h| !only && LISTED.iter().any(|listed| listed.hash == h));
        if read.is_empty() && !only {
            return LISTED;
        }
        let duplicate = |record: &Entry| Entry {
            hash: record.hash,
            unread: record.unread,
            own_lanes: record.own_lanes,
            unrolled: record.unrolled,
            sites: record.sites,
        };
        let mut entries: Vec<Entry> = if only {
            Vec::new()
        } else {
            LISTED.iter().map(duplicate).collect()
        };
        entries.extend(read);
        Box::leak(entries.into_boxed_slice())
    })
}

thread_local! {
    /// The entry the site finder ([`derive`]) is having checked: its sites are not the
    /// table's, and a site finds the others of its group through it ([`Site::group_sites`]).
    static FOUND: std::cell::Cell<Option<&'static Entry>> = const { std::cell::Cell::new(None) };
}

mod derive;
mod local;
pub mod sun_shadows;

/// Programs in the table.
pub const PROGRAMS: usize = ENTRIES.len() + local::MAX;

/// Host structure views a program may query: the root SRVs [`SLOT_RTAS`]`..+RTAS_VIEWS`.
pub const RTAS_VIEWS: u8 = 4;
/// The root SRV `t<SLOT_RTAS + k>` in `ROOT_CBV_SPACE`: the host top-level structure for the
/// structure view `k` of the program (`k` the place of a site's view load among the
/// distinct view loads of the program's sites, [`view_slot`]: sites that trace one view
/// share its slot), the one whose table slot and dword the user-data dword of kind
/// [`USER_RTAS`]` + k` names (the shader does not read the dword).
pub const SLOT_RTAS: u8 = 248;
/// The root UAV `u<SLOT_INSTANCES + k>` in `ROOT_CBV_SPACE`, read only: the instance array of
/// the host top level bound at `t<SLOT_RTAS + k>` (`velo-gpu` `rt`: per instance index, the
/// byte offset in [`SLOT_POOL`] of the copy of its bottom level's positions, or all ones),
/// which a site that gives the committed triangle's corners reads ([`Field::TriangleVertex`]).
pub const SLOT_INSTANCES: u8 = SLOT_RTAS;
/// The root UAV `u<SLOT_POOL>` in `ROOT_CBV_SPACE`, read only: the pool of the host bottom
/// levels' copies of their triangles' positions (`velo-gpu` `rt`, `Range`).
pub const SLOT_POOL: u8 = 254;
/// The root UAV `u<SLOT_RT_COUNTS>`: four dwords per site at the site's ordinal in the table
/// times 4 ([`counter_site`]), where a site with a candidate body (diagnostics builds)
/// counts the lanes that traced, the candidates, the commits and the lanes that left with a
/// hit ([`has_body`]). A site without one counts nothing.
pub const SLOT_RT_COUNTS: u8 = 252;
/// Dwords of the [`SLOT_RT_COUNTS`] buffer: four for each of up to 512 site ordinals (the
/// table's sites, all programs; a test holds the table to it).
pub const RT_COUNTS: u32 = 4 * 512;
/// Spare VGPRs a program with a candidate body takes once, shared by its sites (each uses them
/// only from its loop head to its X'): the proceed flag and the candidate's field registers.
/// Each group of sites (or lone site) with committed field loads takes [`FIELD_REGS`] more
/// for its committed fields ([`check_all`]).
pub(crate) const SHARED_SPARES: u8 = CANDIDATE_FIELDS + FIELD_REGS;
/// The samples of the committed hits, in the [`SLOT_RT_COUNTS`] buffer from this dword
/// (after the counters and the instance pass's misses): for each of the first
/// [`SAMPLE_SITES`] sites by ordinal, [`SITE_SAMPLES`] dwords: the count of lanes that left
/// a site with a candidate body with a hit, then up to [`SAMPLES_KEPT`] records of
/// [`SAMPLE_DWORDS`], the first such lanes since the host last read and cleared the count. A
/// record: origin x y z, direction x y z, t min, t max, then of the committed hit t,
/// instance index, instance ID, geometry index, primitive index, front face (1 or 0), then
/// two dwords 0 (a record is stored in fours).
pub const SAMPLES_AT: u32 = RT_COUNTS + 4;
pub const SAMPLE_SITES: u32 = 16;
pub const SAMPLE_DWORDS: u32 = 16;
pub const SAMPLES_KEPT: u32 = 16;
pub const SITE_SAMPLES: u32 = 1 + SAMPLES_KEPT * SAMPLE_DWORDS;
/// Dwords of the samples.
pub const SAMPLES: u32 = SAMPLE_SITES * SITE_SAMPLES;
/// `RootType::Other` code: see [`SLOT_RTAS`].
pub const USER_RTAS: u32 = 0x105;

/// Of the site with ordinal `n` (its counters' place), for the host's report: the program's
/// hash, the site's place among the program's sites, the program's number of sites, and the
/// site's entry offset.
pub fn counter_site(number: usize) -> Option<(u64, usize, usize, usize)> {
    table()
        .iter()
        .flat_map(|item| {
            item.sites
                .iter()
                .enumerate()
                .map(move |(index, site)| (item.hash, index, item.sites.len(), site.entry))
        })
        .nth(number)
}

/// Whether the site with ordinal `n` has a candidate body its query runs (not one query at
/// E, [`Site::opaque_query`]): only such a site has counters and samples in
/// [`SLOT_RT_COUNTS`].
pub fn has_body(number: usize) -> bool {
    site(number as u32).is_some_and(|value| !value.opaque_query())
}

/// Sites in the table, all programs.
pub fn sites_listed() -> usize {
    table().iter().map(|item| item.sites.len()).sum()
}

/// Whether the program with this hash (as logs name it) has sites in the table.
pub fn listed(digest: u64) -> bool {
    table().iter().any(|item| item.hash == digest)
}

/// Whether the program with this hash has a site with a candidate body: its translation
/// counts in diagnostics builds ([`counted`]).
pub fn has_bodies(digest: u64) -> bool {
    table()
        .iter()
        .any(|item| item.hash == digest && item.sites.iter().any(|site| !site.opaque_query()))
}

/// The place in the table (below [`PROGRAMS`]) of the program with this hash.
pub fn program(digest: u64) -> Option<usize> {
    table().iter().position(|item| item.hash == digest)
}

/// The hash of the program at place `k` in the table.
pub fn program_hash(number: usize) -> Option<u64> {
    table().get(number).map(|item| item.hash)
}

/// The site with ordinal `n`.
pub(crate) fn site(number: u32) -> Option<&'static Site> {
    table()
        .iter()
        .flat_map(|item| item.sites.iter())
        .nth(number as usize)
}

/// The structure view of the site with ordinal `n`: the place of its view load among the
/// distinct view loads of its program's sites, in table order. For the host's counts and
/// samples (diagnostics builds) only: the translation numbers the views by descriptor
/// ([`view_descriptors`]), which a program that reloads one descriptor before each walk
/// traces as one; this numbering then counts its loads apart. None for a site whose view
/// comes from the view heap ([`Site::heap_view`]), which no structure slot binds.
pub fn view_slot(number: u32) -> Option<u32> {
    let mut first = 0;
    for item in table() {
        let length = item.sites.len() as u32;
        if number < first + length {
            let views = program_views(item.sites);
            return views
                .iter()
                .position(|&this_view| this_view == item.sites[(number - first) as usize].view)
                .map(|this_item| this_item as u32);
        }
        first += length;
    }
    None
}

/// The distinct view loads of a program's sites, in table order, but those from the view heap.
fn program_views(sites: &[Site]) -> Vec<usize> {
    let mut views: Vec<usize> = Vec::new();
    for site in sites.iter().filter(|site| !site.heap_view()) {
        if !views.contains(&site.view) {
            views.push(site.view);
        }
    }
    views
}

/// Whether the program with this hash has a site whose view comes from the view heap
/// ([`Site::heap_view`]): translated with its sites as host ray queries (its translation then
/// binds a structure slot, [`is_rtas_slot`]: every such program has a site with a view from a
/// table, [`check_all`]), it traces the structures the heap's slots show, which each bind of it
/// must keep (as a replacement's `.views` file's `heap` line asks).
pub fn heap_views(digest: u64) -> bool {
    table()
        .iter()
        .any(|item| item.hash == digest && item.sites.iter().any(Site::heap_view))
}

/// A site ordinal identifies the entry for a substituted program.
pub(crate) fn first_synthetic(program: &Program) -> Option<u32> {
    program
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .find_map(|item| Synthetic::of(&item.machine))
        .map(|this_map| this_map.site)
}

/// The descriptor load replaced by a heap RTAS handle has no scalar data output.
pub(crate) fn heap_view_load(ordinal: u32, displacement: usize) -> bool {
    program_of(ordinal).is_some_and(|(_, sites)| {
        sites
            .iter()
            .any(|site| site.heap_view() && site.view_load() == displacement)
    })
}

/// The distinct structure views a program's sites trace from tables, in table order: a view load's
/// descriptor as resource tracking finds it (its root parameter and byte offset: a program
/// that loads one descriptor again before each walk traces one view), or, where it is not
/// found at a fixed place, the load itself. The lowering numbers the views the same way, by
/// the descriptor's root slot and dword ([`crate::emit`]'s ray queries).
fn view_descriptors(
    sites: &[Site],
    program: &Program,
    resources: Option<&Resources>,
) -> Vec<(usize, u32)> {
    let mut output: Vec<(usize, u32)> = Vec::new();
    // (a view from the view heap takes no structure slot)
    for site in sites.iter().filter(|this_site| !this_site.heap_view()) {
        let located = unique_inst(program, site.view)
            .and_then(|location| {
                resources?
                    .scalar
                    .iter()
                    .find(|this_scalar| this_scalar.0 == location)
                    .map(|this_scalar| this_scalar.1)
            })
            .filter(|item| item.dynamic.is_none())
            .map(|item| (item.param, item.offset));
        // (not found: the load's own offset, as a place no descriptor has)
        let lookup_key = located.unwrap_or((usize::MAX - 1, site.view as u32));
        if !output.contains(&lookup_key) {
            output.push(lookup_key);
        }
    }
    output
}

/// The program's sites and the ordinal of its first, for the site with ordinal `n`.
pub(crate) fn program_of(number: u32) -> Option<(u32, &'static [Site])> {
    let mut first = 0;
    for item in table() {
        let length = item.sites.len() as u32;
        if number < first + length {
            return Some((first, item.sites));
        }
        first += length;
    }
    None
}

/// Whether root SRV `slot` is one of the host structures ([`SLOT_RTAS`]).
pub fn is_rtas_slot(slot: u8) -> bool {
    (SLOT_RTAS..SLOT_RTAS + RTAS_VIEWS).contains(&slot)
}

/// The ordinal of the first site of the program with this hash.
fn first_ordinal(digest: u64) -> u32 {
    table()
        .iter()
        .take_while(|item| item.hash != digest)
        .map(|item| item.sites.len() as u32)
        .sum()
}

/// Of [`crate::emit::rules_for`]: the sites of the program with this hash as [`plan`] finds
/// them, every field, and in diagnostics builds the ordinal of its first site, which places
/// its counters and samples in the translation ([`SLOT_RT_COUNTS`]) and follows from the
/// entries before it (a release build reads an ordinal only to find the site again). Whether the
/// program is listed.
pub(super) fn feed(digest: u64, this_feed: &mut Feed) -> bool {
    // Walks kept (no host ray queries): translated as a program not listed.
    if !host_ray_queries() {
        return false;
    }
    let Some(Entry {
        hash: _,
        unread,
        own_lanes,
        unrolled,
        sites,
    }) = table().iter().find(|item| item.hash == digest)
    else {
        return false;
    };
    // (8: shared spare registers, lane flags, groups)
    this_feed.u64(7);
    this_feed.list(sites, feed_site);
    // (the registers left unread, the lanes' own reads and the loops taken pass by pass: none
    // in most entries, then nothing is fed)
    let more = !own_lanes.is_empty() || !unrolled.is_empty();
    if !unread.is_empty() || more {
        this_feed.list(unread, |f, &r| f.u8(r));
    }
    if more {
        this_feed.list(own_lanes, |f, &location| f.usize(location));
        this_feed.list(unrolled, |f, &location| f.usize(location));
    }
    if counted() {
        this_feed.u32(first_ordinal(digest));
    }
    true
}

fn feed_site(feed: &mut Feed, site: &Site) {
    let Site {
        entry: record,
        exit,
        test,
        bottom,
        ray,
        view: resource_view,
        roots,
        flags: flag_bits,
        lane_flags,
        mask: bit_mask,
        tmin,
        outputs,
        loads,
        body: content,
        group,
    } = site;
    let location = |feed: &mut Feed, location: &Option<usize>| match location {
        None => feed.u64(0),
        Some(location) => {
            feed.u64(1);
            feed.usize(*location);
        }
    };
    let meaning = |this_meaning: Meaning| match this_meaning {
        Meaning::Hit => 0,
        Meaning::Instance => 1,
        Meaning::Zero => 2,
        Meaning::CommittedTOrEntry => 3,
        Meaning::T => 4,
        Meaning::HitKind => 5,
        Meaning::BaryI => 6,
        Meaning::BaryJ => 7,
        Meaning::Offset => 8,
        Meaning::Stack => 9,
        Meaning::Facing => 10,
    };
    let field = |x: Field| match x {
        Field::InstanceId => 0,
        Field::Contribution => 1,
        Field::Base => 2,
        Field::InstanceIndex => 3,
        Field::Geometry => 4,
        Field::Primitive => 5,
        Field::TriangleOrder => 6,
        Field::Scale => 7,
        Field::ObjectToWorld(object_to_world) => 0x100 | u64::from(object_to_world),
        Field::TriangleVertex(triangle_vertex) => 0x200 | u64::from(triangle_vertex),
    };
    feed.usize(*record);
    feed.usize(*exit);
    feed.usize(*test);
    location(feed, bottom);
    // (a ray with an SGPR element: below)
    feed.list(ray, |f, &r| f.u8(r as u8));
    feed.usize(*resource_view);
    feed.list(roots, |f, &r| f.usize(r));
    feed.u32(*flag_bits);
    location(feed, &lane_flags.map(usize::from));
    feed.u32(*bit_mask);
    match *tmin {
        Tmin::Const(t) => {
            feed.u64(0);
            feed.u32(t.to_bits());
        }
        Tmin::Reg {
            reg: register,
            test,
        } => {
            feed.u64(1);
            feed.u8(register);
            feed.usize(test);
        }
    }
    feed.list(outputs, |f, &(r, m)| {
        f.u8(r);
        f.u64(meaning(m));
    });
    feed.list(loads, |f, &(location, x)| {
        f.usize(location);
        f.u64(field(x));
    });
    match content {
        None => feed.u64(0),
        Some(Body {
            c,
            j,
            decision,
            commit,
            candidates,
            loads,
            scalars,
        }) => {
            feed.u64(1);
            feed.usize(*c);
            feed.usize(*j);
            feed.u8(*decision);
            match *commit {
                Commit::Eq(v) => {
                    feed.u64(0);
                    feed.u32(v);
                }
                Commit::Ne(v) => {
                    feed.u64(1);
                    feed.u32(v);
                }
            }
            feed.list(candidates, |f, &(r, m)| {
                f.u8(r);
                f.u64(meaning(m));
            });
            feed.list(loads, |f, &(location, x)| {
                f.usize(location);
                f.u64(field(x));
            });
            feed.list(scalars, |f, &(r, m)| {
                f.u8(r);
                f.u64(meaning(m));
            });
        }
    }
    feed.list(group, |f, &k| f.usize(k));
    if ray.iter().any(|&this_ray| this_ray & RAY_SGPR != 0) {
        feed.u64(u64::from(RAY_SGPR));
        feed.list(ray, |f, &r| f.u64(u64::from(r)));
    }
}

/// What a synthetic instruction does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The query, at E: writes the outputs (lanes in EXEC).
    Query,
    /// At the program's start (a program with a candidate body), once: the spare registers
    /// (the shared ones and every committed field block) 0 in every lane.
    Init,
    /// A site with a candidate body, at E: allocates the query and traces the ray in the
    /// lanes in EXEC whose ray is valid; writes nothing.
    Trace,
    /// At the loop head P: the proceed flag ([`PROCEED`]) 1 where the query has a
    /// candidate (only in lanes that traced), else 0, in every lane.
    Proceed,
    /// At P', the edge into the body: the candidate registers and the candidate's field
    /// registers ([`CANDIDATE_FIELDS`]).
    Candidate,
    /// At J: `CommitNonOpaqueTriangleHit` where the decision register holds the commit
    /// value, under J's guard.
    Commit,
    /// At X', the edge out of the loop to X: the committed outputs and the committed
    /// field registers (from [`Synthetic::fields`]).
    Committed,
}

/// The `v_nop` word and the mark after it: an instruction of ours, never decoded from code.
const VNOP: u32 = 0x7E00_0000;
const MARK: u32 = 0x5254_4851;

/// The shared registers hold the proceed flag, the candidate count, then the candidate fields
/// in [`Field::slot`] order. The committed field blocks follow
/// them.
pub(crate) const PROCEED: u8 = 0;
pub(crate) const CANDIDATE_FIELDS: u8 = 2;

/// A synthetic instruction ([`Kind`]) of site `site` (ordinal), with the first of the
/// program's shared spare registers and the first of the committed field registers it writes:
/// its group's block where the group has committed field loads, else the shared candidate
/// field registers, which nothing reads after X' (the next site's P' writes them before its
/// body reads them). For [`Kind::Init`], `fields` is the number of spare registers from
/// `spare` (shared and committed blocks) it sets to 0.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Synthetic {
    pub kind: Kind,
    pub site: u32,
    pub spare: u8,
    pub fields: u8,
}

const KINDS: [Kind; 7] = [
    Kind::Query,
    Kind::Init,
    Kind::Trace,
    Kind::Proceed,
    Kind::Candidate,
    Kind::Commit,
    Kind::Committed,
];

impl Synthetic {
    /// The synthetic instruction `inst` is, if it is one.
    pub(crate) fn of(instruction: &Instruction) -> Option<Synthetic> {
        let w = &instruction.words;
        if w.len() != 6 || w[0] != VNOP || w[1] != MARK {
            return None;
        }
        let category = *KINDS.get(w[2] as usize)?;
        Some(Synthetic {
            kind: category,
            site: w[3],
            spare: w[4] as u8,
            fields: w[5] as u8,
        })
    }

    fn machine(self, displacement: usize) -> Instruction {
        let category = KINDS
            .iter()
            .position(|&this_kind| this_kind == self.kind)
            .expect("listed") as u32;
        Instruction {
            offset: displacement,
            encoding: Encoding::Vop1,
            opcode: 0,
            words: vec![
                VNOP,
                MARK,
                category,
                self.site,
                u32::from(self.spare),
                u32::from(self.fields),
            ],
        }
    }

    /// The proceed flag of a site with a candidate body.
    pub(crate) fn proceed(self) -> Reg {
        Reg::V(self.spare + PROCEED)
    }

    /// Candidate count carried through the synthetic Proceed loop.
    pub(crate) fn proceed_count(self) -> Reg {
        Reg::V(self.spare + PROCEED + 1)
    }

    /// The candidate's field registers.
    pub(crate) fn candidate_fields(self) -> Vec<Reg> {
        (0..FIELD_REGS)
            .map(|index| Reg::V(self.spare + CANDIDATE_FIELDS + index))
            .collect()
    }

    /// The committed hit's field registers ([`Site::committed_field_count`]).
    pub(crate) fn committed_fields(self) -> Vec<Reg> {
        let total = site(self.site).map_or(FIELD_REGS, Site::committed_field_count);
        (0..total)
            .map(|index| Reg::V(self.fields + index))
            .collect()
    }

    /// Of [`Kind::Init`]: the spare registers it sets, `fields` of them from [`Self::spare`]
    /// (the shared flag, count and candidate fields, then the committed field blocks).
    pub(crate) fn spares(self) -> Vec<Reg> {
        (0..self.fields)
            .map(|index| Reg::V(self.spare + index))
            .collect()
    }

    /// Registers read and written (the IR's effects; a VGPR written is read too, for the
    /// lanes that keep it).
    pub(crate) fn effects(self, lanes: u8) -> (Vec<Reg>, Vec<Reg>) {
        let Some(site) = site(self.site) else {
            return (Vec::new(), Vec::new());
        };
        let outputs = || site.outputs.iter().map(|output| Reg::V(output.0));
        let committed = || outputs().chain(self.committed_fields()).collect::<Vec<_>>();
        let reads_and = |registers: &[Reg]| -> Vec<Reg> {
            self.operand_reads(lanes)
                .into_iter()
                .chain(registers.iter().copied())
                .collect()
        };
        let (reads, writes) = match self.kind {
            Kind::Query if site.extended_fields() => {
                let writes = committed();
                (reads_and(&writes), writes)
            }
            Kind::Query => {
                let writes: Vec<_> = outputs().collect();
                (reads_and(&writes), writes)
            }
            // These definitions are unconditional. They never need their previous SSA value.
            Kind::Init => (Vec::new(), self.spares()),
            Kind::Trace => (self.operand_reads(lanes), vec![self.proceed_count()]),
            Kind::Commit => (self.operand_reads(lanes), Vec::new()),
            Kind::Proceed => (
                reads_and(&[self.proceed()]),
                vec![self.proceed(), self.proceed_count()],
            ),
            Kind::Candidate => {
                let writes: Vec<_> = site
                    .body
                    .iter()
                    .flat_map(|this_body| {
                        this_body
                            .candidates
                            .iter()
                            .map(|option| Reg::V(option.0))
                            .chain(this_body.scalars.iter().map(|scalar| Reg::S(scalar.0)))
                    })
                    .chain(self.candidate_fields())
                    .collect();
                (reads_and(&writes), writes)
            }
            Kind::Committed => {
                let writes = committed();
                (reads_and(&writes), writes)
            }
        };
        (dedup(reads), writes)
    }

    /// [`crate::ir::operand_reads`]: its reads without the old value of a register it
    /// only writes.
    pub(crate) fn operand_reads(self, lanes: u8) -> Vec<Reg> {
        let Some(site) = site(self.site) else {
            return Vec::new();
        };
        let exec = (0..lanes).map(|index| Reg::S(EXEC + index));
        match self.kind {
            Kind::Query => dedup(site.inputs().into_iter().chain(exec).collect()),
            Kind::Init => Vec::new(),
            Kind::Trace => dedup(site.ray_inputs().into_iter().chain(exec).collect()),
            Kind::Proceed => exec.chain([self.proceed_count()]).collect(),
            Kind::Candidate => exec.collect(),
            Kind::Commit => {
                let decision = site
                    .body
                    .as_ref()
                    .map(|this_body| Reg::V(this_body.decision));
                dedup(decision.into_iter().chain(exec).collect())
            }
            Kind::Committed => dedup(site.entry_outputs().into_iter().chain(exec).collect()),
        }
    }

    fn inst(self, displacement: usize, wave64: bool) -> Inst {
        let machine = self.machine(displacement);
        let fields = machine.fields(wave64);
        let (reads, writes) = self.effects(1 + u8::from(wave64));
        Inst {
            machine,
            fields,
            reads: reads.into_iter().map(|read| (read, NONE)).collect(),
            writes: writes.into_iter().map(|write| (write, NONE)).collect(),
        }
    }
}

/// One site as [`plan`] verified it.
#[derive(Debug)]
struct Planned {
    ordinal: u32,
    site: &'static Site,
    /// The first of the program's shared spare registers ([`SHARED_SPARES`]).
    spare: u8,
    /// The first committed field register it writes: its group's block, or where the group
    /// lists no committed field load the shared candidate field registers ([`Synthetic`]).
    fields: u8,
    /// Its E and X blocks and its body, in the program as decoded.
    e: usize,
    x: usize,
    body: Option<Range>,
    /// The scalar register that keeps VCC from E to X' ([`vcc_keeper`]).
    vcc: Option<u8>,
    /// For a body run once per instance ([`Range::waterfall`]): the scalar registers of its
    /// loop ([`waterfall_sgprs`]): EXEC saved, the lanes left, the instance, its lanes.
    waterfall: Option<[u8; 4]>,
}

impl Planned {
    fn synthetic(&self, category: Kind) -> Synthetic {
        Synthetic {
            kind: category,
            site: self.ordinal,
            spare: self.spare,
            fields: self.fields,
        }
    }
}

/// What [`plan`] verified: the sites to substitute.
#[derive(Debug)]
pub(crate) struct Plan {
    sites: Vec<Planned>,
    /// Spare VGPRs taken from the first site's [`Planned::spare`] ([`spares_of`]): 0 for a
    /// program without a candidate body.
    spares: u8,
}

impl Plan {
    /// Sites substituted.
    pub(crate) fn len(&self) -> usize {
        self.sites.len()
    }

    /// How the sites are substituted, for the log line.
    fn mode(&self) -> &'static str {
        if counted()
            && self
                .sites
                .iter()
                .any(|this_site| !this_site.site.opaque_query())
        {
            "in place of the walks (with candidate bodies; counted)"
        } else {
            "in place of the walks"
        }
    }
}

/// The sites of the program with this hash, checked against `p` (the program as decoded,
/// without substitution, whose resources `native` describes): `None` when the program is not
/// listed; otherwise the plan, or the name of the first check that failed.
/// With the plan, the program it is for where that is not `p`: `p` with the entry's loops
/// taken pass by pass ([`unrolled`]).
pub(crate) fn plan(
    digest: u64,
    native: &NativeProgram,
    program: &Program,
) -> Option<Result<(Plan, Option<Program>), String>> {
    let record = table().iter().find(|item| item.hash == digest)?;
    let unrolled = match unrolled(record, program) {
        Ok(u) => u,
        Err(reason) => return Some(Err(reason)),
    };
    Some(
        check_all(record, native, unrolled.as_ref().unwrap_or(program))
            .map(|chosen_plan| (chosen_plan, unrolled)),
    )
}

/// A body's instructions in the program as built: from C (block, index) up to J, which is
/// not one of them.
#[derive(Debug, Clone)]
struct Range {
    c: (usize, usize),
    j: (usize, usize),
    /// The blocks holding body instructions (C's and J's among them).
    blocks: Vec<bool>,
    /// The body does scalar work on what it reads of the candidate (scalar loads,
    /// `v_readfirstlane_b32`) in the 32-bit form: on the console the lanes in it are at one
    /// instance, so the substitution runs it once for each instance its lanes' candidates
    /// are in, the lanes of that instance together ([`body_loop`]). In the 64-bit form each
    /// lane's walk is at its own instance, and the console runs the body with every lane
    /// that has a candidate at once, as the query's loop does: never by instance.
    waterfall: bool,
}

impl Range {
    fn contains(&self, number: usize, this_number: usize) -> bool {
        self.blocks[number]
            && (number != self.c.0 || this_number >= self.c.1)
            && (number != self.j.0 || this_number < self.j.1)
    }

    /// Whether the phis of block `b` are the body's: C's block is entered from the walk.
    fn phis(&self, number: usize) -> bool {
        self.blocks[number] && number != self.c.0
    }
}

/// A site in the program as built: its E and X blocks, and its body's instructions.
struct End<'a> {
    e: usize,
    x: usize,
    site: &'a Site,
    body: Option<Range>,
    /// The substitution keeps VCC around the loop ([`vcc_keeper`]).
    vcc_kept: bool,
}

fn check_all(
    record: &Entry,
    native: &NativeProgram,
    this_program: &Program,
) -> Result<Plan, String> {
    if this_program.wave64
        && let StageIo::Cs(cs) = &native.io
    {
        whole_waves(cs.threads.iter().product())?;
    }
    let first = first_ordinal(record.hash);
    group_check(record.sites)?;
    // Spare VGPRs: above every register the program names.
    let spare = this_program
        .vgprs
        .max(highest_vgpr(this_program).map_or(0, |value| u16::from(value) + 1));
    let (field_blocks, reserved) = spares_of(record.sites, spare)?;
    let current_state = structure::structure_rt_sites(this_program)
        .map_err(|error| format!("structurisation: {error}"))?;
    // The resources as the program translates with its walks (its per-lane loops proven
    // there are lowered as one pass). Untracked, none is taken as proven.
    let res = crate::resource::track(
        this_program,
        &native.layout,
        native.stage,
        Some(&current_state),
    )
    .ok();
    let mut sites: Vec<Planned> = Vec::new();
    let mut walks: Vec<Vec<bool>> = Vec::new();
    let mut spans: Vec<Option<Range>> = Vec::new();
    for (index, site) in record.sites.iter().enumerate() {
        let location = |reason: String| format!("site {index} (E {:#x}): {reason}", site.entry);
        let w = check_site(site, this_program).map_err(location)?;
        meanings_check(site).map_err(location)?;
        let span = match &site.body {
            Some(content) => Some(
                check_body(site, content, this_program, &w, record.own_lanes).map_err(location)?,
            ),
            None => None,
        };
        if this_program.wave64
            && let Some(this_range) = span.as_ref().filter(|_| !site.opaque_query())
        {
            let owned = res
                .as_ref()
                .map_or(&[][..], |this_resource| &this_resource.waterfall.reads[..]);
            wave64_body_check(this_program, this_range, owned, record.own_lanes)
                .map_err(location)?;
        }
        let vcc = match &span {
            Some(this_range) if !site.opaque_query() => {
                vcc_keeper(this_program, &w, this_range).map_err(location)?
            }
            _ => None,
        };
        let waterfall = match &span {
            Some(this_range) if this_range.waterfall => {
                Some(waterfall_sgprs(this_program, &w, this_range, vcc).map_err(location)?)
            }
            _ => None,
        };
        walks.push(w);
        spans.push(span.clone());
        let (e, x) = (
            block_at(this_program, site.entry).unwrap_or(0),
            block_at(this_program, site.exit).unwrap_or(0),
        );
        sites.push(Planned {
            ordinal: first + index as u32,
            site,
            spare: spare as u8,
            fields: field_blocks[index],
            e,
            x,
            body: span,
            vcc,
            waterfall,
        });
    }
    // Each of the lanes' own reads the entry lists is one in a candidate body the lowering
    // emits (where [`own_lane_check`] proved it): run once per instance, or per lane.
    let emitted = |number: usize, this_number: usize| {
        record
            .sites
            .iter()
            .zip(&spans)
            .any(|(this_site, this_range)| {
                !this_site.opaque_query()
                    && this_range
                        .as_ref()
                        .is_some_and(|value| value.contains(number, this_number))
            })
    };
    for &own_lane in record.own_lanes {
        let inside =
            unique_inst(this_program, own_lane).is_some_and(|(second, i)| emitted(second, i));
        // (not at C, where the substitution puts reads of its own)
        let at_c = record
            .sites
            .iter()
            .filter_map(|this_site| this_site.body.as_ref())
            .any(|item| item.c == own_lane);
        if !inside || at_c {
            return Err(format!(
                "the lane's own read listed at {own_lane:#x} is not one in a candidate body"
            ));
        }
    }
    // Two sites must not share blocks.
    for index in 0..walks.len() {
        for this_index in index + 1..walks.len() {
            if walks[index]
                .iter()
                .zip(&walks[this_index])
                .any(|(x, y)| *x && *y)
            {
                return Err(format!("sites {index} and {this_index}: the walks overlap"));
            }
        }
    }
    let ends: Vec<End> = record
        .sites
        .iter()
        .zip(&spans)
        .zip(&sites)
        .map(|((site, content), planned)| End {
            e: block_at(this_program, site.entry).unwrap_or(0),
            x: block_at(this_program, site.exit).unwrap_or(0),
            site,
            body: content.clone(),
            // (one query at E writes no VCC)
            vcc_kept: planned.vcc.is_some() || site.opaque_query(),
        })
        .collect();
    // EXEC at X as the query leaves it.
    for (index, (w, finish)) in walks.iter().zip(&ends).enumerate() {
        if !exec_kept(this_program, w, finish.e, finish.x) {
            return Err(format!(
                "site {index} (E {:#x}): EXEC at X: X does not set it and the walk may leave it other than at E",
                finish.site.entry
            ));
        }
    }
    if view_descriptors(record.sites, this_program, res.as_ref()).len() > usize::from(RTAS_VIEWS) {
        return Err(format!(
            "more structure views than the {RTAS_VIEWS} structure slots"
        ));
    }
    // A view from the view heap: a descriptor the program picks from it by an index it computes,
    // as resource tracking finds the load. (Each program with one also traces a view from a
    // table: the host knows a translation that substituted its walks by the structure slot it
    // binds, [`heap_views`].)
    for (index, site) in record
        .sites
        .iter()
        .enumerate()
        .filter(|(_, this_site)| this_site.heap_view())
    {
        let heap = unique_inst(this_program, site.view_load())
            .and_then(|location| {
                res.as_ref()?
                    .scalar
                    .iter()
                    .find(|this_scalar| this_scalar.0 == location)
                    .map(|this_scalar| this_scalar.1)
            })
            .is_some_and(|value| {
                value.dynamic.is_some()
                    && native
                        .layout
                        .get(value.param)
                        .is_some_and(|rp| rp.root == RootType::ResourceHeap)
            });
        if !heap {
            return Err(format!(
                "site {index} (E {:#x}): the view load at {:#x} is not of a descriptor the program picks from the view heap",
                site.entry,
                site.view_load()
            ));
        }
    }
    if record.sites.iter().any(Site::heap_view) && record.sites.iter().all(Site::heap_view) {
        return Err("every view from the view heap: no structure slot tells the host the walks are substituted".into());
    }
    let mut lanes = Lanes::new(this_program, &current_state, res.as_ref())?;
    lanes.set_walks(&walks);
    // A body run once per instance reads, by each `v_readfirstlane_b32`, a value alike in
    // every lane it runs in ([`first_lane_check`]): each lane's own.
    for span in spans.iter().flatten().filter(|item| item.waterfall) {
        for (index, block) in this_program.blocks.iter().enumerate() {
            for (this_index, instruction) in block.insts.iter().enumerate() {
                if span.contains(index, this_index) && instruction.name() == "v_readfirstlane_b32" {
                    lanes
                        .own
                        .extend(instruction.writes.iter().map(|write| write.1));
                }
            }
        }
    }
    // The reads the entry makes each lane's own, in any body (checked above): each lane's own.
    for &own_lane in record.own_lanes {
        if let Some((second, i)) = unique_inst(this_program, own_lane) {
            lanes.own.extend(
                this_program.blocks[second].insts[i]
                    .writes
                    .iter()
                    .map(|write| write.1),
            );
        }
    }
    let checked = lane_checks(record, this_program, &mut lanes, &walks, &ends, &spans);
    // (a condition built after the table of nodes filled up is wrong, and may have let a
    // check pass or fail)
    if lanes.b.overflowed() {
        return Err(TOO_LARGE.into());
    }
    checked?;
    Ok(Plan {
        sites,
        spares: reserved,
    })
}

/// Whether the site writes committed field registers: one with a candidate body (at X', or its
/// query at E where it gives extended fields), or one query at E that gives extended fields
/// ([`Site::extended_fields`]). A site without a body that gives none writes none.
fn writes_fields(site: &Site) -> bool {
    site.body.is_some() || site.extended_fields()
}

/// The groups ([`Site::group`]): each names other sites of the program, each of which names
/// the same group; where a group lists committed field loads, every site of it writes
/// committed field registers ([`writes_fields`]).
fn group_check(sites: &[Site]) -> Result<(), String> {
    for (index, site) in sites.iter().enumerate() {
        let location =
            |reason: &str| format!("site {index} (E {:#x}): group: {reason}", site.entry);
        if site.group.contains(&index) {
            return Err(location("it names itself"));
        }
        let members_result = site.members(index);
        if members_result.len() != site.group.len() + 1 {
            return Err(location("a site named twice"));
        }
        for &item in site.group {
            let Some(another) = sites.get(item) else {
                return Err(location("a site the program does not have"));
            };
            if another.members(item) != members_result {
                return Err(location("another site of it names another group"));
            }
        }
        // (a site without a body that gives extended fields writes them all at its query at E)
        if members_result
            .iter()
            .any(|&item| !sites[item].loads.is_empty())
            && members_result
                .iter()
                .any(|&item| !writes_fields(&sites[item]))
        {
            return Err(location(
                "committed field loads with a site that writes no field registers (no candidate body, no extended fields)",
            ));
        }
        // (the group's block holds one set of committed fields)
        if members_result
            .iter()
            .any(|&item| sites[item].extended_fields() != site.extended_fields())
        {
            return Err(location(
                "one site gives extended fields and another does not",
            ));
        }
    }
    Ok(())
}

/// The spare VGPRs of a program whose registers end below `base`: for each site the first of
/// the committed field registers it writes ([`Planned::fields`]), and how many registers from
/// `base` the substitution takes. A program with a candidate body takes [`SHARED_SPARES`]
/// from `base`, and each group (or lone site) that lists committed field loads a block of
/// [`FIELD_REGS`] after them; a group that lists none writes its committed fields into the
/// shared candidate field registers. A group that gives extended fields
/// ([`Site::extended_fields`]) takes a block of [`EXTENDED_FIELD_REGS`], whether or not it
/// lists loads, and a program with one takes the shared registers too. Nothing past v255.
fn spares_of(sites: &[Site], base: u16) -> Result<(Vec<u8>, u8), String> {
    let mut fields = vec![0u16; sites.len()];
    if sites
        .iter()
        .all(|this_site| this_site.body.is_none() && !this_site.extended_fields())
    {
        return Ok((vec![0; sites.len()], 0));
    }
    let mut following = base + u16::from(SHARED_SPARES);
    let mut positioned = vec![false; sites.len()];
    for (index, site) in sites.iter().enumerate() {
        if positioned[index] {
            continue;
        }
        let members_result = site.members(index);
        let begin = if site.extended_fields() {
            following += u16::from(EXTENDED_FIELD_REGS);
            following - u16::from(EXTENDED_FIELD_REGS)
        } else if members_result
            .iter()
            .any(|&item| !sites[item].loads.is_empty())
        {
            following += u16::from(FIELD_REGS);
            following - u16::from(FIELD_REGS)
        } else {
            base + u16::from(CANDIDATE_FIELDS)
        };
        for item in members_result {
            fields[item] = begin;
            positioned[item] = true;
        }
    }
    if following > 256 {
        return Err(format!(
            "no spare VGPR for the queries: {} from v{base}",
            following - base
        ));
    }
    Ok((
        fields.into_iter().map(|field| field as u8).collect(),
        (following - base) as u8,
    ))
}

/// Whether `r` is (a register of) EXEC: in a wave64 program, either of its pair.
fn is_exec(program: &Program, register: Reg) -> bool {
    register == Reg::S(EXEC) || program.wave64 && register == Reg::S(EXEC + 1)
}

/// A wave64 program's thread group of `threads` is whole console waves of 64, or one wave of
/// 32 threads or fewer (a console wave without an upper half). A host whose waves are 32 lanes
/// runs a console wave as two host waves that exchange what crosses its halves (`lower.rs`);
/// a group that ends in a part of a console wave past 32 threads has a last wave whose upper
/// half is short, which the exchanges would take as a whole one. The queries themselves are
/// per lane and count no lanes, but such a program is not one the substitution should make
/// translatable.
fn whole_waves(threads: u32) -> Result<(), String> {
    if threads <= 32 || threads % 64 == 0 {
        return Ok(());
    }
    Err(format!(
        "wave64: a thread group of {threads} threads ends in a part of a console wave (the two host waves of a partial wave)"
    ))
}

/// The body of a wave64 site with a candidate body, kept inside the per-lane `Proceed` loop
/// ([`body_loop`]). On a host of 32-lane waves the console wave is two host waves, which can
/// meet (group barriers) only where every thread of the group gets there as often: not in
/// that loop, which each lane goes around as often as its query has candidates, and which
/// one host wave may be in while the other is past it. So the body may hold nothing the two
/// halves would have to exchange: no run once per instance (its waterfall picks the first lane
/// of the console wave's candidates, [`Range::waterfall`]), and no first lane's read but those
/// of the per-lane resource loops resource tracking proves (`own`, its `waterfall.reads`),
/// which the lowering gives each lane its own value without asking the wave, those that
/// open a loop over the lanes' values ([`lane_loop`]): each pass serves the lanes whose value
/// is the one read, so whichever lanes run it together, each lane's work is done with its own
/// value and nothing passes between the halves; and those the entry makes each lane's own
/// (`listed`, [`Entry::own_lanes`], which [`own_lane_check`] has proven used per lane), which
/// the lowering gives each lane its own value too. (Every other
/// cross-lane operation and LDS access is refused in a body whatever the wave size,
/// [`check_body`]; a lane mask read as data there the lowering refuses where not every lane
/// runs; and the lowering refuses any meeting that would still fall inside such a loop,
/// [`candidate_loops`].)
fn wave64_body_check(
    program: &Program,
    span: &Range,
    values: &[Value],
    listed: &[usize],
) -> Result<(), String> {
    if span.waterfall {
        return Err("wave64: a body run once per instance (its first lane is the console wave's, which the two host waves would exchange inside the candidate loop)".into());
    }
    let opens = |read: &Inst| {
        program.blocks.iter().enumerate().any(|(index, block)| {
            block
                .insts
                .iter()
                .any(|instruction| ptr::eq(instruction, read))
                && lane_loop(program, index, read)
        })
    };
    if let Some(read) = range_insts(program, span).find(|item| {
        item.name() == "v_readfirstlane_b32"
            && !item.writes.iter().all(|write| values.contains(&write.1))
            && !listed.contains(&item.machine.offset)
            && !opens(item)
    }) {
        return Err(format!(
            "wave64: the first lane's read at {:#x} in the body is not a proven per-lane resource loop's nor listed as the lane's own (the two host waves would exchange inside the candidate loop)",
            read.machine.offset
        ));
    }
    Ok(())
}

/// Per block of `p`, a program with its sites substituted: whether it lies in a site's
/// candidate loop, the natural loop of a loop head P (the block holding a [`Kind::Proceed`]):
/// P and the blocks that reach P's back edges without passing P (P', the body, the commit).
/// Each lane goes around such a loop on its own, as often as its query has candidates: two
/// host waves of a console wave may not meet there (`lower.rs` refuses a meeting, a group
/// barrier, in such a block).
pub(crate) fn candidate_loops(program: &Program) -> Vec<bool> {
    let block_count = program.blocks.len();
    let mut inside = vec![false; block_count];
    let order = ir::reverse_postorder(&program.blocks);
    let mut index = vec![usize::MAX; block_count];
    for (this_index, &b) in order.iter().enumerate() {
        index[b] = this_index;
    }
    for (this_index, block) in program.blocks.iter().enumerate() {
        let head = block.insts.iter().any(|instruction| {
            Synthetic::of(&instruction.machine).is_some_and(|value| value.kind == Kind::Proceed)
        });
        if !head || index[this_index] == usize::MAX {
            continue;
        }
        inside[this_index] = true;
        // (a back edge: from a block not before P in reverse postorder)
        let mut workload: Vec<usize> = block
            .preds
            .iter()
            .copied()
            .filter(|&predicate| {
                index[predicate] != usize::MAX && index[predicate] >= index[this_index]
            })
            .collect();
        let mut visited = vec![false; block_count];
        while let Some(b) = workload.pop() {
            if b == this_index || mem::replace(&mut visited[b], true) {
                continue;
            }
            inside[b] = true;
            workload.extend(
                program.blocks[b]
                    .preds
                    .iter()
                    .copied()
                    .filter(|&predicate| index[predicate] != usize::MAX),
            );
        }
    }
    inside
}

/// For the site finder ([`derive`]): of sites found but not yet given their outputs and candidate
/// registers, per site the registers its walk defines that a lane may read after X, and those the
/// walk outside the body defines that the body reads: what [`lane_checks`]' check 4 would demand
/// be listed. The same analysis, asked instead of checked.
fn live_sets(
    record: &Entry,
    native: &NativeProgram,
    program: &Program,
) -> Result<Vec<(Vec<Reg>, Vec<Reg>)>, String> {
    let current_state = structure::structure_rt_sites(program)
        .map_err(|error| format!("structurisation: {error}"))?;
    let res =
        crate::resource::track(program, &native.layout, native.stage, Some(&current_state)).ok();
    let mut walks: Vec<Vec<bool>> = Vec::new();
    let mut spans: Vec<Option<Range>> = Vec::new();
    let mut retained: Vec<bool> = Vec::new();
    for (index, site) in record.sites.iter().enumerate() {
        let location = |reason: String| format!("site {index} (E {:#x}): {reason}", site.entry);
        let w = check_site(site, program).map_err(location)?;
        let span = match &site.body {
            Some(content) => {
                Some(check_body(site, content, program, &w, record.own_lanes).map_err(location)?)
            }
            None => None,
        };
        let vcc = match &span {
            Some(this_range) => vcc_keeper(program, &w, this_range).map_err(location)?,
            None => None,
        };
        walks.push(w);
        spans.push(span);
        retained.push(vcc.is_some());
    }
    let ends: Vec<End> = record
        .sites
        .iter()
        .zip(&spans)
        .zip(&retained)
        .map(|((site, content), vcc_kept)| End {
            e: block_at(program, site.entry).unwrap_or(0),
            x: block_at(program, site.exit).unwrap_or(0),
            site,
            body: content.clone(),
            vcc_kept: *vcc_kept,
        })
        .collect();
    let mut lanes = Lanes::new(program, &current_state, res.as_ref())?;
    lanes.set_walks(&walks);
    let (alive, at_c) = lane_live_in(program, &mut lanes, &ends, &|_, _| false)?;
    let mut sets = Vec::new();
    for (index, (walk, finish)) in walks.iter().zip(&ends).enumerate() {
        let defined = walk_defs(program, walk, finish.body.as_ref(), finish.vcc_kept);
        let x = x_reach(&mut lanes, index, finish.x);
        let mut output = Vec::new();
        for (r, reads) in &alive[finish.x] {
            if !is_exec(program, *r) && defined.contains(r) && may_read(&mut lanes, x, reads) {
                output.push(*r);
            }
        }
        let mut into = Vec::new();
        if let Some(span) = &finish.body {
            for (r, reads) in &at_c[index] {
                if !is_exec(program, *r)
                    && defined.contains(r)
                    && reads
                        .keys()
                        .any(|&lookup_key| lookup_key == ANYWHERE || span.blocks[lookup_key])
                {
                    into.push(*r);
                }
            }
        }
        sets.push((output, into));
    }
    if lanes.b.overflowed() {
        return Err(TOO_LARGE.into());
    }
    Ok(sets)
}

/// The checks made on the lane conditions of `lanes`: check 4, the reads of the node pointers
/// a walk leaves, and [`memory_check`].
fn lane_checks(
    entry: &Entry,
    program: &Program,
    lanes: &mut Lanes,
    walks: &[Vec<bool>],
    ends: &[End],
    spans: &[Option<Range>],
) -> Result<(), String> {
    // 4. What a walk defines (in a site with a body: its part outside the body) and a lane
    // may read after its X, with every walk a query: only its listed outputs; and what such
    // a walk defines and its body reads: only the candidate registers.
    // EXEC at X is the query's (checked above).
    // The code kept outside the walks runs on the substituted program, where the walks'
    // conditions no longer exist: its guards must not name them ([`Lanes::set_walks`] takes
    // them out of its reach).
    for b in 0..program.blocks.len() {
        if lanes.walk_of[b].is_some() || lanes.index[b] == usize::MAX {
            continue;
        }
        for this_index in 0..program.blocks[b].insts.len() {
            if let Some(g) = lanes.guards[b][this_index]
                && lanes.forget_walks(g) != g
            {
                return Err(format!(
                    "the code at {:#x} outside the walks runs under a condition a walk makes",
                    program.blocks[b].insts[this_index].machine.offset
                ));
            }
        }
    }
    let (alive, at_c) = lane_live_in(program, lanes, ends, &|_, _| false)?;
    for (this_index, (w, finish)) in walks.iter().zip(ends).enumerate() {
        let defined = walk_defs(program, w, finish.body.as_ref(), finish.vcc_kept);
        let x = x_reach(lanes, this_index, finish.x);
        let unread = |r: &Reg| matches!(r, Reg::V(v) if entry.unread.contains(v));
        let read = alive[finish.x].iter().find(|(r, reads)| {
            !is_exec(program, **r)
                && defined.contains(r)
                && !finish.site.output(**r)
                && !unread(r)
                && may_read(lanes, x, reads)
        });
        if let Some((r, _)) = read {
            return Err(format!(
                "site {this_index} (E {:#x}): live out: {r:?}, which the walk defines, may be read after X and is not listed",
                finish.site.entry
            ));
        }
        if let Some(span) = &finish.body {
            let into = |r: &Reg, reads: &Reads| {
                !is_exec(program, *r)
                    && defined.contains(r)
                    && !finish.site.candidate(*r)
                    && !finish.site.entry_in_body(*r)
                    // (an entry's unread register: its reads of other lanes are those after X)
                    && reads.keys().any(|&lookup_key| lookup_key == ANYWHERE && !unread(r) || lookup_key != ANYWHERE && span.blocks[lookup_key])
            };
            if let Some(r) = at_c[this_index]
                .iter()
                .find(|(r, reads)| into(r, reads))
                .map(|(r, _)| r)
            {
                return Err(format!(
                    "site {this_index} (E {:#x}): live into the body: {r:?}, which the walk defines, is read in the body and is not a candidate register",
                    finish.site.entry
                ));
            }
        }
    }
    // A node pointer a walk leaves is read after X only by the committed-status test
    // and, in a program that lists field loads, by address arithmetic ([`memory_check`]
    // follows where that goes).
    let fields = entry
        .sites
        .iter()
        .any(|this_site| !this_site.loads.is_empty() || this_site.body.is_some());
    let pointers: HashSet<Reg> = entry
        .sites
        .iter()
        .flat_map(|this_site| {
            this_site
                .outputs
                .iter()
                .filter(|this_output| this_output.1.pointer())
                .map(|this_output| Reg::V(this_output.0))
        })
        .collect();
    let skip = |instruction: &Inst, r: Reg| {
        pointers.contains(&r)
            && (status_test(instruction, r)
                || fields && data_sources(instruction).is_some_and(|value| value.contains(&r)))
    };
    let another = lane_live_in(program, lanes, ends, &skip)?.0;
    for (this_index, finish) in ends.iter().enumerate() {
        let site = finish.site;
        let hit: Vec<Reg> = site
            .outputs
            .iter()
            .filter(|this_output| this_output.1 == Meaning::Hit)
            .map(|this_output| Reg::V(this_output.0))
            .collect();
        if hit.len() != 1 {
            return Err(format!(
                "site {this_index} (E {:#x}): not exactly one hit output",
                site.entry
            ));
        }
        if site
            .outputs
            .iter()
            .filter(|this_output| this_output.1 == Meaning::CommittedTOrEntry)
            .count()
            > 1
        {
            return Err(format!(
                "site {this_index} (E {:#x}): more than one committed-t output",
                site.entry
            ));
        }
        let x = x_reach(lanes, this_index, finish.x);
        for &(reg, meaning) in site
            .outputs
            .iter()
            .filter(|this_output| this_output.1.pointer())
        {
            if another[finish.x]
                .get(&Reg::V(reg))
                .is_some_and(|reads| may_read(lanes, x, reads))
            {
                let subject = if meaning == Meaning::Hit {
                    "hit"
                } else {
                    "instance"
                };
                return Err(format!(
                    "site {this_index} (E {:#x}): {subject} output {:?} may be read after X other than by the committed-status test",
                    site.entry,
                    Reg::V(reg)
                ));
            }
        }
    }
    memory_check(entry, program, lanes, walks, spans)
        .map_err(|reason| format!("structure memory: {reason}"))
}

/// The meanings a site may give: one query at E ([`Site::opaque_query`]) only the hit, zero
/// and the committed t, and no field loads (its query gives no more), unless it gives
/// extended fields ([`Site::extended_fields`]): then any committed meaning, and field loads;
/// a site whose query runs its body no output t (X' gives the committed t), its body's
/// candidate registers no committed t, and exactly one candidate node pointer to the
/// triangle; no body lists matrix or corner loads (P' has no registers for them: they are
/// X''s, for the loads after X).
/// Each register has one meaning: no output twice, no candidate register twice, none both
/// (an output takes its value at E where the query misses, and the edge into the body writes
/// the candidate registers), and the decision register is no output (the body writes it). It
/// may be a candidate register: the body computes the decision from its candidates, and J
/// reads the value the body leaves at J ([`commit_check`]), whatever the register held at C.
fn meanings_check(site: &Site) -> Result<(), String> {
    use Meaning::*;
    let bad = match &site.body {
        None if !site.extended_fields() => site
            .outputs
            .iter()
            .find(|o| !matches!(o.1, Hit | Zero | CommittedTOrEntry | Stack))
            .map(|this_output| this_output.1),
        None => site
            .outputs
            .iter()
            .find(|o| matches!(o.1, T | Stack | Facing))
            .map(|this_output| this_output.1),
        Some(content) => site
            .outputs
            .iter()
            .find(|o| matches!(o.1, T | Stack | Facing))
            .or_else(|| {
                content
                    .candidates
                    .iter()
                    .find(|this_candidate| this_candidate.1 == CommittedTOrEntry)
            })
            .map(|item| item.1),
    };
    if let Some(this_bad) = bad {
        return Err(format!(
            "meanings: {this_bad:?} where this site cannot give it"
        ));
    }
    if site.opaque_query() && !site.loads.is_empty() && !site.extended_fields() {
        return Err("meanings: field loads at a site without a candidate body".into());
    }
    if let Some(content) = &site.body
        && (!site.extended_fields() && site.loads.iter().any(|load| load.1.extended())
            || content.loads.iter().any(|load| load.1.extended()))
    {
        return Err("meanings: matrix or corner loads in a candidate body".into());
    }
    let twice = |list: &[(u8, Meaning)]| {
        list.iter()
            .enumerate()
            .any(|(index, first)| list[..index].iter().any(|item| item.0 == first.0))
    };
    if twice(site.outputs) {
        return Err("meanings: an output listed twice".into());
    }
    if let Some(content) = &site.body {
        if twice(content.candidates) {
            return Err("meanings: a candidate register listed twice".into());
        }
        if let Some(this_candidates) = content
            .candidates
            .iter()
            .find(|this_candidate| site.output(Reg::V(this_candidate.0)))
        {
            return Err(format!(
                "meanings: v{} is both an output and a candidate register",
                this_candidates.0
            ));
        }
        if site.output(Reg::V(content.decision)) {
            return Err("meanings: the decision register is an output".into());
        }
        if content
            .candidates
            .iter()
            .filter(|this_candidate| this_candidate.1 == Hit)
            .count()
            != 1
        {
            return Err("meanings: not exactly one candidate triangle pointer".into());
        }
        if content
            .candidates
            .iter()
            .any(|this_candidate| this_candidate.1 == Offset)
        {
            return Err("meanings: a node offset in a vector candidate register".into());
        }
        if twice(content.scalars) {
            return Err("meanings: a scalar candidate register listed twice".into());
        }
        if let Some(this_scalars) = content
            .scalars
            .iter()
            .find(|c| !matches!(c.1, Instance | Offset | Zero) || c.0 >= VCC)
        {
            return Err(format!(
                "meanings: the scalar candidate register s{} ({:?})",
                this_scalars.0, this_scalars.1
            ));
        }
    }
    if site
        .outputs
        .iter()
        .any(|this_output| this_output.1 == Offset)
    {
        return Err("meanings: a node offset as an output".into());
    }
    Ok(())
}

/// The instruction at `offset`, if exactly one has it: (block, index).
fn unique_inst(program: &Program, displacement: usize) -> Option<(usize, usize)> {
    let mut location = program
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(index, block)| {
            block
                .insts
                .iter()
                .enumerate()
                .map(move |(this_index, instruction)| (index, this_index, instruction))
        })
        .filter(|(_, _, instruction)| instruction.machine.offset == displacement)
        .map(|(b, i, _)| (b, i));
    let first = location.next()?;
    location.next().is_none().then_some(first)
}

/// The checks of a body: from C to J it is entered only at C and left only to J,
/// inside the walk; it holds no node test and no LDS access; it writes its decision
/// register and no output register. Its instructions.
fn check_body(
    site: &Site,
    content: &Body,
    program: &Program,
    w: &[bool],
    owned: &[usize],
) -> Result<Range, String> {
    check_body_in(site, content, program, w, owned, true)
}

/// For the site finder ([`derive`]): the body's range with every check of [`check_body`] but
/// those of what its first-lane reads give ([`own_lane_check`], [`first_lane_check`]), which
/// need the body's loads listed; the finder reads the loads from the range, lists them, and
/// then has the whole check made.
fn body_range(site: &Site, content: &Body, program: &Program, w: &[bool]) -> Result<Range, String> {
    check_body_in(site, content, program, w, &[], false)
}

fn check_body_in(
    site: &Site,
    content: &Body,
    program: &Program,
    w: &[bool],
    owned: &[usize],
    lanes: bool,
) -> Result<Range, String> {
    // (a block's first instruction may be one the IR drops, `s_nop`: then the block's start)
    let location = |number: usize| {
        unique_inst(program, number).or_else(|| block_at(program, number).map(|item| (item, 0)))
    };
    let ok_or_result = location(content.c).ok_or("body: no single instruction or block at C")?;
    let result = location(content.j).ok_or("body: no single instruction or block at J")?;
    if !w[ok_or_result.0] || !w[result.0] {
        return Err("body: C or J outside the walk".into());
    }
    if block_at(program, site.entry)
        .is_some_and(|value| value == ok_or_result.0 || value == result.0)
    {
        return Err("body: C or J in E's block".into());
    }
    let mut blocks = vec![false; program.blocks.len()];
    blocks[ok_or_result.0] = true;
    if ok_or_result.0 == result.0 {
        if result.1 <= ok_or_result.1 {
            return Err("body: J before C in one block".into());
        }
    } else {
        let mut workload: Vec<usize> = program.blocks[ok_or_result.0].exit.successors().to_vec();
        while let Some(second) = workload.pop() {
            if second == ok_or_result.0 {
                return Err("body: a way back to C inside the body".into());
            }
            if !blocks[second] {
                blocks[second] = true;
                if second != result.0 {
                    workload.extend(program.blocks[second].exit.successors());
                }
            }
        }
        if !blocks[result.0] {
            return Err("body: J is not reached from C".into());
        }
        for (index, block) in program
            .blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| blocks[*index])
        {
            if !w[index] {
                return Err("body: it leaves the walk".into());
            }
            if index != ok_or_result.0 && block.preds.iter().any(|&predicate| !blocks[predicate]) {
                return Err("body: entered other than at C".into());
            }
        }
    }
    let mut span = Range {
        c: ok_or_result,
        j: result,
        blocks,
        waterfall: false,
    };
    let this_range = &span;
    let instructions = || {
        program
            .blocks
            .iter()
            .enumerate()
            .flat_map(move |(index, block)| {
                block
                    .insts
                    .iter()
                    .enumerate()
                    .filter(move |(this_index, _)| this_range.contains(index, *this_index))
                    .map(|(_, instruction)| instruction)
            })
    };
    for inst in instructions() {
        if inst.name().starts_with("image_bvh") {
            return Err(format!("body: a node test at {:#x}", inst.machine.offset));
        }
        if matches!(inst.fields, Fields::Ds { .. }) {
            return Err(format!("body: an LDS access at {:#x}", inst.machine.offset));
        }
        // (a scalar load or a first lane's read: the lanes run it together, by instance; a
        // body of one query at E is not emitted)
        if matches!(inst.fields, Fields::Smem { .. })
            && inst.name().contains("store")
            && !site.opaque_query()
        {
            return Err(format!(
                "body: a scalar store at {:#x}",
                inst.machine.offset
            ));
        }
        if across_lanes(inst) && inst.name() != "v_readfirstlane_b32" && !site.opaque_query() {
            return Err(format!(
                "body: a cross-lane operation at {:#x} ({})",
                inst.machine.offset,
                inst.name()
            ));
        }
        if let Some(&(r, _)) = inst
            .writes
            .iter()
            .find(|this_write| site.output(this_write.0))
        {
            return Err(format!(
                "body: it writes the output {r:?} at {:#x}",
                inst.machine.offset
            ));
        }
    }
    if !instructions().any(|item| item.write(Reg::V(content.decision)).is_some()) {
        return Err("body: it does not write its decision register".into());
    }
    // (one query at E runs no body, by instance or otherwise; in the 64-bit form the console's
    // walk keeps each lane at its own instance, and the lanes in the body together are any
    // whose walks have a candidate at once, as the query's loop has them: no instance's)
    let waterfall = !site.opaque_query()
        && site.bottom.is_some()
        && instructions()
            .any(|i| matches!(i.fields, Fields::Smem { .. }) || i.name() == "v_readfirstlane_b32");
    commit_check(content, program, &span)?;
    facing_check(content, program, &span)?;
    span.waterfall = waterfall;
    // (the lanes' own reads: in any body the lowering emits, run once per instance or not)
    if lanes && !site.opaque_query() {
        own_lane_check(program, &span, owned)?;
    }
    if lanes && waterfall {
        first_lane_check(site, content, program, w, &span, owned)?;
    }
    Ok(span)
}

/// The body reads a candidate register of [`Meaning::Facing`], as the walk leaves it at C, only
/// in ordered compares with 0 (`v_cmp_{lt,le,gt,ge}_f32` of it and the constant 0, neither
/// modified): only its sign, which the query's 1.0 or -1.0 gives.
fn facing_check(content: &Body, program: &Program, span: &Range) -> Result<(), String> {
    let facing: Vec<Reg> = content
        .candidates
        .iter()
        .filter(|this_candidate| this_candidate.1 == Meaning::Facing)
        .map(|this_candidate| Reg::V(this_candidate.0))
        .collect();
    if facing.is_empty() {
        return Ok(());
    }
    // (the body's own values: made by its instructions or at its phis)
    let mut hash_set: HashSet<Value> = HashSet::default();
    for (index, block) in program.blocks.iter().enumerate() {
        if span.phis(index) {
            hash_set.extend(block.phis.iter().map(|ph| ph.value));
        }
        for (_, instruction) in block
            .insts
            .iter()
            .enumerate()
            .filter(|(this_index, _)| span.contains(index, *this_index))
        {
            hash_set.extend(instruction.writes.iter().map(|write| write.1));
        }
    }
    for (index, block) in program.blocks.iter().enumerate() {
        // (a phi of the body that merges the value at C with others)
        if span.phis(index)
            && block.phis.iter().any(|ph| {
                facing.contains(&ph.reg)
                    && ph.args.iter().any(|argument| !hash_set.contains(argument))
            })
        {
            return Err("body: a phi of the candidate's face".into());
        }
        for (_, instruction) in block
            .insts
            .iter()
            .enumerate()
            .filter(|(this_index, _)| span.contains(index, *this_index))
        {
            // (a VALU instruction's sources; not a guarded write's old value, which no lane
            // it runs in keeps)
            let source: Option<Vec<Reg>> = match &instruction.fields {
                Fields::Valu(valu) => Some(valu.src.iter().flat_map(regs_of).collect()),
                _ => None,
            };
            let at_c = instruction.reads.iter().any(|read| {
                facing.contains(&read.0)
                    && !hash_set.contains(&read.1)
                    && source
                        .as_ref()
                        .is_none_or(|this_source| this_source.contains(&read.0))
            });
            if at_c && !sign_compare(instruction, &facing) {
                return Err(format!(
                    "body: {} at {:#x} reads the candidate's face other than by its sign",
                    instruction.name(),
                    instruction.machine.offset
                ));
            }
        }
    }
    Ok(())
}

/// Whether `inst` is an ordered compare of a register of `regs` with the constant 0, as floats,
/// without modifiers: `v_cmp_{lt,le,gt,ge}_f32`.
fn sign_compare(instruction: &Inst, registers: &[Reg]) -> bool {
    let Fields::Valu(valu) = &instruction.fields else {
        return false;
    };
    let ordered = [
        "v_cmp_lt_f32",
        "v_cmp_le_f32",
        "v_cmp_gt_f32",
        "v_cmp_ge_f32",
    ]
    .contains(&instruction.name());
    let zero = |o: &Operand| matches!(o, Operand::Const(128)) || matches!(o, Operand::Literal(0));
    let register =
        |operand: &Operand| regs_of(operand).len() == 1 && registers.contains(&regs_of(operand)[0]);
    ordered
        && valu.src.len() == 2
        && (zero(&valu.src[0]) && register(&valu.src[1])
            || register(&valu.src[0]) && zero(&valu.src[1]))
        && valu.neg == 0
        && valu.abs == 0
        && valu.sdwa.is_none()
        && valu.dpp.is_none()
}

/// Whether `read`, a `v_readfirstlane_b32` in block `b`, opens a loop over the lanes' values
/// (the console compiler's, as for a descriptor it reads only as numbers): `read` first in its
/// block, the next instruction but `s_nop` a `v_cmpx_eq_u32` of its result and the value it
/// read (EXEC then the lanes whose value it is), and the block ending in an
/// `s_andn2_wrexec_b32` of a scalar against itself (EXEC then the lanes still waiting: those
/// the loop entered with but the ones served) and an `s_cbranch_execnz` back to its start. In
/// a wave64 program the masks are pairs: `s_andn2_wrexec_b64` of a pair against itself, and
/// the compare writing both halves of EXEC.
fn lane_loop(program: &Program, b: usize, read: &Inst) -> bool {
    let block = &program.blocks[b];
    let (Some(&(_, value)), Some(&(_, owned))) = (
        read.writes.first(),
        read.reads.iter().find(|r| matches!(r.0, Reg::V(_))),
    ) else {
        return false;
    };
    if !ptr::eq(read, &block.insts[0]) || block.insts.len() < 4 {
        return false;
    }
    let Some(compare) = block.insts[1..]
        .iter()
        .find(|instruction| instruction.name() != "s_nop")
    else {
        return false;
    };
    // (EXEC's registers: one, or the pair of a wave64 program)
    let exec: Vec<Reg> = (0..1 + u8::from(program.wave64))
        .map(|index| Reg::S(EXEC + index))
        .collect();
    let compared = compare.name() == "v_cmpx_eq_u32"
        && compare.reads.iter().any(|this_read| this_read.1 == value)
        && compare.reads.iter().any(|this_read| this_read.1 == owned)
        && exec
            .iter()
            .all(|&this_exec| compare.writes.iter().any(|write| write.0 == this_exec));
    let instruction_count = block.insts.len();
    let (retry, branch) = (
        &block.insts[instruction_count - 2],
        &block.insts[instruction_count - 1],
    );
    let retried = retry.name()
        == if program.wave64 {
            "s_andn2_wrexec_b64"
        } else {
            "s_andn2_wrexec_b32"
        }
        && matches!(retry.fields, Fields::Sop { .. })
        && exec
            .iter()
            .all(|&this_exec| retry.writes.iter().any(|write| write.0 == this_exec))
        && {
            let registers: Vec<Reg> = retry
                .reads
                .iter()
                .map(|this_read| this_read.0)
                .filter(|item| !exec.contains(item))
                .collect();
            registers.len() == exec.len()
                && registers
                    .iter()
                    .all(|&register| retry.writes.iter().any(|write| write.0 == register))
        };
    compared
        && retried
        && branch.name() == "s_cbranch_execnz"
        && matches!(block.exit, Exit::Branch { taken, not_taken } if taken == b && not_taken != b)
}

/// The first lanes' reads in the body of `range` that the entry makes each lane's own (`own`,
/// [`Entry::own_lanes`]): the translation gives each lane its own value where the console gave
/// every lane the first lane's (`lower.rs`). That is a per-lane form of the program, the same
/// in every lane where the lanes the console ran the body with together share the value, if
/// what the read gives reaches nothing but per-lane work on the lanes that ran it: each read
/// is a `v_readfirstlane_b32` of one SGPR, whose value only vector instructions read, each as
/// an operand of its own lane's (not across lanes, not DPP, not a select's or a carry's mask),
/// in the body after the read on every way to them, with an EXEC that is the read's or
/// narrower ([`exec_within`], in a wave64 program each half of the pair): every lane that runs
/// a use ran the read. A join that takes the value (a phi) must have no use.
///
/// Or the read picks a descriptor ([`picks_descriptor`]: its value is read by nothing but
/// scalar loads, as their offset, a table entry): then each such load in the body loads each
/// lane's own entry (resource tracking takes it per lane, `Waterfall::loads`, and the lowering
/// refuses the read otherwise), and the dwords it loads must reach nothing but per-lane work on
/// the lanes that ran the read: each is read only as the resource of a buffer load
/// (`buffer_load_*`, `tbuffer_load_*`, not to LDS), under the same rules of place and EXEC
/// as a vector use of the read's value, and no join that takes it is read. What such a load
/// gives is then each lane's own load through its own descriptor; a first lane's read of it is
/// one more read to list ([`first_lane_check`] does not take it as the wave's, and in a
/// wave64 body every first lane's read must be listed or open a loop over the lanes' values,
/// [`wave64_body_check`]).
fn own_lane_check(program: &Program, span: &Range, owned: &[usize]) -> Result<(), String> {
    let mut definitions: HashMap<Value, (usize, usize)> = HashMap::default();
    for (index, block) in program.blocks.iter().enumerate() {
        for (this_index, inst) in block.insts.iter().enumerate() {
            for &(_, item) in &inst.writes {
                definitions.insert(item, (index, this_index));
            }
        }
    }
    // (EXEC's registers: one, or the pair of a wave64 program)
    let exec_registers: Vec<Reg> = (0..1 + u8::from(program.wave64))
        .map(|index| Reg::S(EXEC + index))
        .collect();
    for &item in owned {
        let Some((rb, ri)) = unique_inst(program, item)
            .filter(|&(this_item, inner_item)| span.contains(this_item, inner_item))
        else {
            continue;
        };
        let read = &program.blocks[rb].insts[ri];
        let location = |reason: &str| format!("body: the lane's own read at {item:#x}: {reason}");
        let exec: Option<Vec<Value>> = exec_registers
            .iter()
            .map(|&exec_register| read.read(exec_register))
            .collect();
        let (Some(exec), [(Reg::S(_), value)]) = (exec, &read.writes[..]) else {
            return Err(location("not a v_readfirstlane_b32 of one SGPR"));
        };
        if read.name() != "v_readfirstlane_b32" {
            return Err(location("not a v_readfirstlane_b32 of one SGPR"));
        }
        // (after the read on every way from C: not reached from C past the read's block)
        let later = |number: usize, this_number: usize| {
            if number == rb {
                return this_number > ri;
            }
            let mut visited = vec![false; program.blocks.len()];
            let mut workload = vec![span.c.0];
            while let Some(x) = workload.pop() {
                if x == rb || mem::replace(&mut visited[x], true) {
                    continue;
                }
                if x == number {
                    return false;
                }
                workload.extend(
                    program.blocks[x]
                        .exit
                        .successors()
                        .into_iter()
                        .filter(|&this_item| span.blocks[this_item]),
                );
            }
            true
        };
        // (where a use may lie: in the body, after the read, under the read's EXEC or less)
        let positioned = |number: usize, this_number: usize, inst: &Inst| -> Result<(), String> {
            let u = inst.machine.offset;
            if !span.contains(number, this_number) {
                return Err(location(&format!("read at {u:#x}, outside the body")));
            }
            if !later(number, this_number) {
                return Err(location(&format!(
                    "read at {u:#x}, which a lane may reach without the read"
                )));
            }
            let within = exec_registers
                .iter()
                .zip(&exec)
                .all(|(&exec_register, &r)| {
                    inst.read(exec_register)
                        .is_some_and(|x| exec_within(program, &definitions, x, r, 64))
                });
            if !within {
                return Err(location(&format!(
                    "read at {u:#x} under an EXEC not known within the read's"
                )));
            }
            Ok(())
        };
        // A descriptor's pick: the loads it is the offset of, and the dwords they load.
        let picks = picks_descriptor(program, read);
        let mut dwords: HashSet<Value> = HashSet::default();
        if picks {
            for (index, block) in program.blocks.iter().enumerate() {
                for (this_index, inst) in block
                    .insts
                    .iter()
                    .enumerate()
                    .filter(|(_, x)| x.reads.iter().any(|this_read| this_read.1 == *value))
                {
                    let u = inst.machine.offset;
                    if !span.contains(index, this_index) || !later(index, this_index) {
                        return Err(location(&format!(
                            "the descriptor load at {u:#x} is not in the body after the read"
                        )));
                    }
                    dwords.extend(
                        inst.writes
                            .iter()
                            .filter(|w| matches!(w.0, Reg::S(_)))
                            .map(|write| write.1),
                    );
                }
            }
        }
        // (the joins that take it or the dwords: none may be read)
        let mut joined: HashSet<Value> = HashSet::default();
        let mut workload: Vec<Value> = dwords.iter().copied().chain([*value]).collect();
        while let Some(v) = workload.pop() {
            for ph in program
                .blocks
                .iter()
                .flat_map(|this_block| &this_block.phis)
            {
                if ph.args.contains(&v) && joined.insert(ph.value) {
                    workload.push(ph.value);
                }
            }
        }
        for (index, block) in program.blocks.iter().enumerate() {
            for (this_index, inst) in block.insts.iter().enumerate() {
                if inst
                    .reads
                    .iter()
                    .any(|this_read| joined.contains(&this_read.1))
                {
                    return Err(location(&format!(
                        "a join of its value is read at {:#x}",
                        inst.machine.offset
                    )));
                }
                let u = inst.machine.offset;
                // (a descriptor's dwords: a buffer load's resource, nothing else of it)
                if let Some(&(register, _)) = inst
                    .reads
                    .iter()
                    .find(|this_read| dwords.contains(&this_read.1))
                {
                    let resource = match &inst.fields {
                        Fields::Buffer {
                            data: payload,
                            addr: address,
                            rsrc,
                            soffset,
                            lds: false,
                            ..
                        } if inst.name().starts_with("buffer_load")
                            || inst.name().starts_with("tbuffer_load") =>
                        {
                            let registers: Vec<Reg> =
                                [payload.as_ref(), Some(address), Some(soffset)]
                                    .into_iter()
                                    .flatten()
                                    .flat_map(regs_of)
                                    .collect();
                            inst.reads
                                .iter()
                                .filter(|this_read| dwords.contains(&this_read.1))
                                .all(|this_read| {
                                    regs_of(rsrc).contains(&this_read.0)
                                        && !registers.contains(&this_read.0)
                                })
                        }
                        _ => false,
                    };
                    if !resource {
                        return Err(location(&format!(
                            "its descriptor's {register:?} read at {u:#x} other than as a buffer load's resource ({})",
                            inst.name()
                        )));
                    }
                    positioned(index, this_index, inst)?;
                }
                let Some(&(register, _)) =
                    inst.reads.iter().find(|this_read| this_read.1 == *value)
                else {
                    continue;
                };
                // (the descriptor loads, checked above)
                if picks {
                    continue;
                }
                let Fields::Valu(valu) = &inst.fields else {
                    return Err(location(&format!(
                        "read at {u:#x} by other than a vector instruction ({})",
                        inst.name()
                    )));
                };
                let bit_mask = valu.src.get(2).filter(|_| {
                    let name_result = inst.name();
                    name_result == "v_cndmask_b32"
                        || name_result.contains("_co_ci_")
                        || name_result.starts_with("v_div_fmas")
                });
                let operand = valu
                    .src
                    .iter()
                    .any(|source| regs_of(source).contains(&register))
                    && bit_mask
                        .is_none_or(|this_bit_mask| !regs_of(this_bit_mask).contains(&register));
                if across_lanes(inst) || !operand {
                    return Err(location(&format!(
                        "read at {u:#x} other than as its own lane's operand ({})",
                        inst.name()
                    )));
                }
                positioned(index, this_index, inst)?;
            }
        }
    }
    Ok(())
}

/// Whether the lanes of mask value `u` are among those of `r`, two values of one half of a
/// mask (a wave32 program's mask, or the low or the high half of a wave64 program's pair):
/// `u` is `r`, a copy of it (`s_mov_b32`, `s_mov_b64`), or narrower (what `v_cmpx`,
/// `s_and_saveexec_b32` or `s_and_saveexec_b64` leaves in EXEC or saves, an AND with it, an
/// AND-NOT of it), each followed in the half `u` is of, back `depth` steps at most.
fn exec_within(
    program: &Program,
    definitions: &HashMap<Value, (usize, usize)>,
    value: Value,
    this_value: Value,
    depth: u32,
) -> bool {
    if value == this_value {
        return true;
    }
    let Some(&(b, i)) = definitions.get(&value).filter(|_| depth > 0) else {
        return false;
    };
    let instruction = &program.blocks[b].insts[i];
    let name = instruction.name();
    let within = |x: Option<Value>| {
        x.is_some_and(|x| exec_within(program, definitions, x, this_value, depth - 1))
    };
    // (the half of its mask `u` is: its register's place from the first register the
    // instruction writes the mask to, EXEC or its destination; 0 in a 32-bit form)
    let Some(&(Reg::S(stored), _)) = instruction
        .writes
        .iter()
        .find(|this_write| this_write.1 == value)
    else {
        return false;
    };
    let pair = name.ends_with("_b64") || name.starts_with("v_cmpx") && program.wave64;
    let base = match &instruction.fields {
        _ if stored == EXEC || stored == EXEC + 1 => EXEC,
        Fields::Sop {
            dst: Some(Operand::Scalar { code, .. }),
            ..
        } => *code,
        _ => return false,
    };
    let half = stored.wrapping_sub(base);
    if half > u8::from(pair) {
        return false;
    }
    let dwords = 1 + u8::from(pair);
    let operand = |number: usize| match &instruction.fields {
        Fields::Sop { src: source, .. } => match source.get(number) {
            Some(&Operand::Scalar {
                code,
                dwords: this_dwords,
            }) if this_dwords == dwords => instruction.read(Reg::S(code + half)),
            _ => None,
        },
        _ => None,
    };
    let exec_half = Reg::S(EXEC + half);
    if name.starts_with("v_cmpx") && instruction.write(exec_half) == Some(value)
        || name == "s_and_saveexec_b32"
        || name == "s_and_saveexec_b64"
    {
        return within(instruction.read(exec_half));
    }
    match name {
        "s_mov_b32" | "s_andn2_b32" | "s_mov_b64" | "s_andn2_b64" => within(operand(0)),
        "s_and_b32" | "s_and_b64" => within(operand(0)) || within(operand(1)),
        _ => false,
    }
}

/// Whether the substituted entry makes this first-lane read lane-local.
pub(crate) fn own_lane_read(ordinal: u32, displacement: usize) -> bool {
    let mut first = 0;
    for record in table() {
        let finish = first + record.sites.len() as u32;
        if ordinal < finish {
            return record.own_lanes.contains(&displacement);
        }
        first = finish;
    }
    false
}

/// A body run once per instance ([`Range::waterfall`]): each `v_readfirstlane_b32` in it reads
/// a value the same in every lane at one candidate instance, so that the first lane of those
/// the host runs it with gives what the console's first lane gave. The value read is followed
/// back through ALU instructions (their sources and the lane masks they read, not a guarded
/// write's old value) and phis; it must end in constants, scalar loads, first lanes' reads,
/// scalar candidates, scalars the program starts with, the body's listed loads of the
/// candidate instance's fields (ID, contribution, index, base), and vector candidate
/// registers of the instance (its pointer, or [`Meaning::Zero`]). Not the triangle's fields,
/// its t, the ray, or a vector value from before the body; a lane mask is followed to the
/// compare that made it. The read that opens a loop over the lanes' values ([`lane_loop`]: the
/// console compiler's, over the lanes' descriptors) needs no value alike in the lanes: whatever
/// lanes run it, each pass serves the lanes whose value is the one read, so each lane's work in
/// it is done with its own value. (What such a loop leaves in a scalar after it is the last
/// pass's, of a lane the console itself picks by the order its lanes come in: one of the lanes
/// at the instance either way.) Nor does a read the entry makes each lane's own
/// ([`Entry::own_lanes`], `own`: [`own_lane_check`]); but what such a read gives, and a scalar
/// load at an offset it gives (a lane's own descriptor), is no value of the wave's for the
/// other reads.
///
/// A word the body loads from a buffer ([`buffer_sources`]) is followed to its descriptor and
/// offset, and to its index or offset VGPRs where it has them: the same word in every lane
/// where they are. Under a record's index (`idxen`) a listed load of the candidate triangle's
/// geometry is allowed as well: a record of a title buffer at the instance's contribution plus
/// the geometry index (`0fa0a1fcb90a8d21` at 0x1794, read at 0x1a98: the
/// record's +16, a table offset), one record per geometry of the instance. That is no proof:
/// lanes at one instance may have candidates in different geometries, and the console's first
/// lane there reads the record of one of them, that of the first of the lanes it runs the body
/// with at the instance, as the host's reads one of those it runs the body with at the
/// instance: which one is the lanes' order either way, as in the 64-bit form, whose bodies
/// take any lanes together (6d7fe7745ab9c6d8's). So it is allowed only where it picks a
/// descriptor: the read's value is read by nothing but scalar loads, as their offset (a table
/// entry, `s_load_dwordx4 s[16:19], s[10:11], s16` at 0x1aa0). (Nor can the read be the lanes'
/// own, [`own_lane_check`]: a scalar load's address is one for the wave.)
fn first_lane_check(
    site: &Site,
    body: &Body,
    this_program: &Program,
    w: &[bool],
    span: &Range,
    owned: &[usize],
) -> Result<(), String> {
    // (where each value is made: an instruction or a phi)
    let mut definition: HashMap<Value, (usize, Option<usize>)> = HashMap::default();
    for (this_index, block) in this_program.blocks.iter().enumerate() {
        for ph in &block.phis {
            definition.insert(ph.value, (this_index, None));
        }
        for (i, instruction) in block.insts.iter().enumerate() {
            for &(_, item) in &instruction.writes {
                definition.insert(item, (this_index, Some(i)));
            }
        }
    }
    // (`record`: under a buffer load's index, where the candidate's geometry is allowed too)
    let instance_load = |number: usize, record: bool| {
        body.loads.iter().any(|&(location, f)| {
            location == number
                && (matches!(
                    f,
                    Field::InstanceId | Field::Contribution | Field::InstanceIndex | Field::Base
                ) || record && f == Field::Geometry)
        })
    };
    let instance_candidate = |r: Reg| matches!(r, Reg::V(v) if body.candidates.iter().any(|c| c.0 == v && matches!(c.1, Meaning::Instance | Meaning::Zero)));
    // (what the reads the entry makes each lane's own give)
    let own_values: HashSet<Value> = owned
        .iter()
        .filter_map(|&this_owned| unique_inst(this_program, this_owned))
        .flat_map(|(second, i)| {
            this_program.blocks[second].insts[i]
                .writes
                .iter()
                .map(|write| write.1)
        })
        .collect();
    for (this_index, block) in this_program.blocks.iter().enumerate() {
        for (_, instruction) in block
            .insts
            .iter()
            .enumerate()
            .filter(|(i, _)| span.contains(this_index, *i))
        {
            if instruction.name() != "v_readfirstlane_b32"
                || lane_loop(this_program, this_index, instruction)
                || owned.contains(&instruction.machine.offset)
            {
                continue;
            }
            let this_offset = instruction.machine.offset;
            let mut workload: Vec<(Reg, Value, bool)> = instruction
                .reads
                .iter()
                .filter(|r| matches!(r.0, Reg::V(_)))
                .map(|&(item, this_item)| (item, this_item, false))
                .collect();
            let mut visited: HashSet<(Value, bool)> = HashSet::default();
            // (a geometry's record read: allowed only where the read picks a descriptor)
            let mut geometry = false;
            while let Some((reg, v, record)) = workload.pop() {
                if !visited.insert((v, record)) {
                    continue;
                }
                // (a value the program starts with: a scalar's is the wave's)
                let Some(&(db, di)) = definition.get(&v) else {
                    if matches!(reg, Reg::V(_)) {
                        return Err(format!(
                            "body: the first lane's read at {this_offset:#x} reads a vector value the program starts with"
                        ));
                    }
                    continue;
                };
                let inside = match di {
                    Some(i) => span.contains(db, i),
                    None => span.phis(db),
                };
                if !inside
                    && site.candidate(reg)
                    && (matches!(reg, Reg::S(_)) || w[db] && instance_candidate(reg))
                {
                    continue;
                }
                if !inside && matches!(reg, Reg::V(_)) {
                    return Err(format!(
                        "body: the first lane's read at {this_offset:#x} reads {reg:?}, made outside the body, which may differ between lanes at one instance"
                    ));
                }
                let Some(i) = di else {
                    workload.extend(
                        this_program.blocks[db]
                            .phis
                            .iter()
                            .filter(|ph| ph.value == v)
                            .flat_map(|ph| {
                                ph.args
                                    .iter()
                                    .map(move |&argument| (ph.reg, argument, record))
                            }),
                    );
                    continue;
                };
                let d = &this_program.blocks[db].insts[i];
                // (the scalar loads, and what a first lane's read gives, are the wave's)
                if inside && instance_load(d.machine.offset, record) {
                    geometry |= !instance_load(d.machine.offset, false);
                    continue;
                }
                // (not a read the entry makes each lane's own, nor a scalar load at an offset
                // such a read gives: each lane's own descriptor, [`own_lane_check`])
                let lanes_own = owned.contains(&d.machine.offset)
                    || d.reads
                        .iter()
                        .any(|this_read| own_values.contains(&this_read.1));
                if matches!(reg, Reg::S(_))
                    && !lanes_own
                    && (matches!(d.fields, Fields::Smem { .. })
                        || d.name().starts_with("v_readfirstlane")
                        || d.name().starts_with("v_readlane"))
                {
                    continue;
                }
                match &d.fields {
                    // (its sources, the lane masks it reads among them; not a guarded write's
                    // old value, which no lane it runs in keeps)
                    Fields::Valu(valu) if !across_lanes(d) => {
                        let source: Vec<Reg> = valu.src.iter().flat_map(regs_of).collect();
                        workload.extend(
                            d.reads
                                .iter()
                                .filter(|this_read| match this_read.0 {
                                    Reg::V(_) => source.contains(&this_read.0),
                                    r => r != Reg::S(EXEC),
                                })
                                .map(|&(item, this_item)| (item, this_item, record)),
                        );
                    }
                    Fields::Sop { .. } => workload.extend(
                        d.reads
                            .iter()
                            .filter(|this_read| this_read.0 != Reg::S(EXEC))
                            .map(|&(item, this_item)| (item, this_item, record)),
                    ),
                    // (a buffer's word: its descriptor and offsets as they are, its index as a
                    // record's)
                    Fields::Buffer { .. } if inside && buffer_sources(d).is_some() => {
                        let (scalars, index, offsets) = buffer_sources(d).unwrap_or_default();
                        workload.extend(
                            d.reads
                                .iter()
                                .filter(|this_read| {
                                    scalars.contains(&this_read.0) || offsets.contains(&this_read.0)
                                })
                                .map(|&(item, this_item)| (item, this_item, record)),
                        );
                        workload.extend(
                            d.reads
                                .iter()
                                .filter(|this_read| index.contains(&this_read.0))
                                .map(|&(item, this_item)| (item, this_item, true)),
                        );
                    }
                    _ => {
                        return Err(format!(
                            "body: the first lane's read at {this_offset:#x} reads what {} at {:#x} makes, which may differ between lanes at one instance",
                            d.name(),
                            d.machine.offset
                        ));
                    }
                }
            }
            if geometry && !picks_descriptor(this_program, instruction) {
                return Err(format!(
                    "body: the first lane's read at {this_offset:#x} reads a record of the candidate's geometry and is read other than as a scalar load's offset"
                ));
            }
        }
    }
    Ok(())
}

/// Whether what `read` (one instruction writing one SGPR) gives is read only as the offset of
/// scalar loads (`soffset`, not their base), and joins no phi.
fn picks_descriptor(program: &Program, read: &Inst) -> bool {
    let [(Reg::S(_), value)] = read.writes[..] else {
        return false;
    };
    let instructions = program.blocks.iter().flat_map(|block| &block.insts);
    let mut uses = instructions
        .filter_map(|instruction| {
            instruction
                .reads
                .iter()
                .find(|this_read| this_read.1 == value)
                .map(|&(register, _)| (instruction, register))
        })
        .peekable();
    let joined = program
        .blocks
        .iter()
        .flat_map(|block| &block.phis)
        .any(|ph| ph.args.contains(&value));
    !joined
        && uses.peek().is_some()
        && uses.all(|(i, register)| match &i.fields {
            Fields::Smem {
                data: Some(_),
                base,
                soffset,
                ..
            } => {
                i.name().starts_with("s_load")
                    && regs_of(soffset) == [register]
                    && !regs_of(base).contains(&register)
            }
            _ => false,
        })
}

/// A plain buffer load's sources (`buffer_load_*`, not to LDS, without `tfe`): its descriptor
/// and offset SGPRs, the VGPR of its record index (`idxen`), and that of its byte offset
/// (`offen`); none where it has neither: the same word in every lane.
fn buffer_sources(instruction: &Inst) -> Option<(Vec<Reg>, Vec<Reg>, Vec<Reg>)> {
    let Fields::Buffer {
        addr: address,
        rsrc,
        soffset,
        offen,
        idxen,
        lds: false,
        tfe: false,
        ..
    } = &instruction.fields
    else {
        return None;
    };
    if !instruction.name().starts_with("buffer_load") {
        return None;
    }
    let scalars: Vec<Reg> = regs_of(rsrc).into_iter().chain(regs_of(soffset)).collect();
    let address = regs_of(address);
    // (the index first where it has both)
    let (index, displacement) = match (*idxen, *offen) {
        (true, true) => (
            address.iter().take(1).copied().collect(),
            address.iter().skip(1).copied().collect(),
        ),
        (true, false) => (address, Vec::new()),
        (false, true) => (Vec::new(), address),
        (false, false) => (Vec::new(), Vec::new()),
    };
    Some((scalars, index, displacement))
}

/// Whether `inst` makes a lane's value from other lanes': a cross-lane read (DPP, lane reads
/// and writes, permutes, a lane count), a lane mask turned into a number, a sample whose
/// level of detail comes from neighbouring lanes.
fn across_lanes(instruction: &Inst) -> bool {
    let name = instruction.name();
    match &instruction.fields {
        Fields::Valu(valu) => {
            valu.dpp.is_some()
                || [
                    "v_readlane",
                    "v_readfirstlane",
                    "v_writelane",
                    "v_permlane",
                    "v_mbcnt",
                ]
                .iter()
                .any(|item| name.starts_with(item))
        }
        Fields::Sop { .. } => [
            "s_bcnt",
            "s_ff0",
            "s_ff1",
            "s_flbit",
            "s_quadmask",
            "s_wqm",
            "s_bitreplicate",
        ]
        .iter()
        .any(|item| name.starts_with(item)),
        Fields::Image { .. } => {
            let tokens: Vec<&str> = name.split('_').collect();
            (name.starts_with("image_sample") || name.starts_with("image_gather4"))
                && !tokens.iter().any(|t| matches!(*t, "l" | "lz" | "d" | "cd"))
        }
        _ => false,
    }
}

/// J: the walk after J takes the candidate's triangle pointer (its candidate
/// register of meaning [`Meaning::Hit`]) by a select whose lane mask is a compare of the
/// decision register's value at J with a constant, under J's EXEC; which side of the select
/// the candidate is on and the compare's kind give the values that commit, which must be the
/// table's. The candidate's pointer is the one the edge into the body gives: neither the body
/// nor the walk from J to the select writes it.
fn commit_check(content: &Body, program: &Program, span: &Range) -> Result<(), String> {
    let Some(&(cand, _)) = content
        .candidates
        .iter()
        .find(|this_candidate| this_candidate.1 == Meaning::Hit)
    else {
        return Err("commit: no candidate triangle pointer".into());
    };
    let (jb, ji) = span.j;
    let instructions = &program.blocks[jb].insts;
    let mut select = None;
    for (index, inst) in instructions.iter().enumerate().skip(ji) {
        if inst.name() == "v_cndmask_b32"
            && let Fields::Valu(valu) = &inst.fields
            && valu.src[..2].contains(&Operand::Vector {
                reg: cand,
                dwords: 1,
            })
        {
            select = Some((index, inst, valu));
            break;
        }
        if inst.write(Reg::V(cand)).is_some() || inst.write(Reg::S(EXEC)).is_some() {
            return Err(format!(
                "commit: J's block writes the candidate pointer or EXEC at {:#x} before its select",
                inst.machine.offset
            ));
        }
    }
    let Some((k, select, v)) = select else {
        return Err(
            "commit: no select of the candidate's triangle pointer in J's block from J on".into(),
        );
    };
    let plain = |valu: &Valu| {
        valu.abs == 0
            && valu.neg == 0
            && valu.opsel == 0
            && !valu.clamp
            && valu.omod == 0
            && valu.sdwa.is_none()
            && valu.dpp.is_none()
    };
    let vector = Operand::Vector {
        reg: cand,
        dwords: 1,
    };
    if !plain(v) || v.src[0] == v.src[1] {
        return Err(format!(
            "commit: the select at {:#x} is not a plain choice of the candidate's pointer",
            select.machine.offset
        ));
    }
    // (true: the candidate where the mask is set)
    let on_set = v.src[1] == vector;
    let bit_mask = match v.src.get(2) {
        Some(&Operand::Scalar { code, .. }) => Reg::S(code),
        _ => Reg::S(VCC),
    };
    let ok_or_result = select
        .read(bit_mask)
        .ok_or("commit: the select's mask is not read")?;
    let Some((cb, ci, cmp)) = program
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(index, block)| {
            block
                .insts
                .iter()
                .enumerate()
                .map(move |(this_index, inst)| (index, this_index, inst))
        })
        .find(|(_, _, inst)| {
            inst.writes
                .iter()
                .any(|this_write| this_write.1 == ok_or_result)
        })
    else {
        return Err(format!(
            "commit: the mask of the select at {:#x} is not an instruction's",
            select.machine.offset
        ));
    };
    let Fields::Valu(valu) = &cmp.fields else {
        return Err("commit: the select's mask is not a compare".into());
    };
    let eq = match cmp.name() {
        "v_cmp_eq_u32" | "v_cmp_eq_i32" => true,
        "v_cmp_ne_u32" | "v_cmp_ne_i32" => false,
        _ => {
            return Err(format!(
                "commit: the select's mask comes from {} at {:#x}, not an equality compare",
                cmp.name(),
                cmp.machine.offset
            ));
        }
    };
    let this_vector = Operand::Vector {
        reg: content.decision,
        dwords: 1,
    };
    let value = match &valu.src[..] {
        [a, c] | [c, a] if *a == this_vector && plain(valu) => constant(c),
        _ => None,
    };
    let Some(value) = value else {
        return Err(format!(
            "commit: the compare at {:#x} is not of the decision register with a constant",
            cmp.machine.offset
        ));
    };
    // The decision register's value the compare reads is the one at J.
    let read = cmp
        .read(Reg::V(content.decision))
        .ok_or("commit: the compare does not read the decision register")?;
    let at_j = if (cb, ci) == span.j {
        true
    } else if cb == jb && ci > ji && ci < k {
        !instructions[ji..ci]
            .iter()
            .any(|this_instruction| this_instruction.write(Reg::V(content.decision)).is_some())
    } else {
        span.contains(cb, ci)
            && body_value_at_j(program, span, Reg::V(content.decision)) == Some(read)
    };
    if !at_j {
        return Err(format!(
            "commit: the compare at {:#x} does not read the decision register's value at J",
            cmp.machine.offset
        ));
    }
    // (the candidate's pointer as the edge into the body gives it)
    if range_insts(program, span).any(|item| item.write(Reg::V(cand)).is_some()) {
        return Err("commit: the body writes the candidate's triangle pointer".into());
    }
    let commit = if eq == on_set {
        Commit::Eq(value)
    } else {
        Commit::Ne(value)
    };
    if commit != content.commit {
        return Err(format!(
            "commit: the walk commits where the decision register is {commit:?}, the table says {:?}",
            content.commit
        ));
    }
    Ok(())
}

/// The body's instructions.
fn range_insts<'a>(program: &'a Program, span: &'a Range) -> impl Iterator<Item = &'a Inst> + 'a {
    program
        .blocks
        .iter()
        .enumerate()
        .flat_map(move |(index, block)| {
            block
                .insts
                .iter()
                .enumerate()
                .filter(move |(this_index, _)| span.contains(index, *this_index))
                .map(|(_, instruction)| instruction)
        })
}

/// The registers a walk's blocks `w` define (phis and instruction writes). Where the site has
/// a body: those its part outside the body writes, and VCC, which the substituted loop's test
/// writes, unless the substitution keeps VCC around the loop (`vcc_kept`, [`vcc_keeper`]); not
/// the phis, which join what the body left with what came into E (a
/// register only the body writes holds what the body left).
fn walk_defs(
    program: &Program,
    w: &[bool],
    content: Option<&Range>,
    vcc_kept: bool,
) -> HashSet<Reg> {
    let mut defined = HashSet::default();
    for (index, block) in program
        .blocks
        .iter()
        .enumerate()
        .filter(|(index, _)| w[*index])
    {
        if content.is_none() {
            defined.extend(block.phis.iter().map(|ph| ph.reg));
        }
        for (this_index, instruction) in block.insts.iter().enumerate() {
            if content.is_none_or(|this_body| !this_body.contains(index, this_index)) {
                defined.extend(instruction.writes.iter().map(|write| write.0));
            }
        }
    }
    if content.is_some() && !vcc_kept {
        // (both halves of a wave64 program's VCC)
        defined.extend((0..1 + u8::from(program.wave64)).map(|index| Reg::S(VCC + index)));
    }
    defined
}

/// For a site with a body whose walk, body included, never writes VCC: the scalar register K
/// that keeps VCC from E to X' around the substituted loop, whose test writes VCC
/// ([`body_loop`]); `None` where the walk writes VCC itself, and the loop's write is one more
/// write of a register the walk defines. K is the lowest SGPR (for wave64 the lowest even
/// pair) that the walk outside the body writes and the body neither reads nor writes.
/// This is sound: on the console VCC at X is VCC at E, and with the moves it is again; K is
/// a register the walk defines, so the live-out check already refuses any read of it after
/// X, and the body, which neither reads nor writes it, does not see or change it.
fn vcc_keeper(program: &Program, w: &[bool], span: &Range) -> Result<Option<u8>, String> {
    let n = 1 + u8::from(program.wave64);
    let vcc: Vec<Reg> = (0..n).map(|index| Reg::S(VCC + index)).collect();
    let walk = || {
        program
            .blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| w[*index])
            .flat_map(|(index, block)| {
                block
                    .insts
                    .iter()
                    .enumerate()
                    .map(move |(this_index, instruction)| (index, this_index, instruction))
            })
    };
    if walk().any(|(_, _, instruction)| {
        vcc.iter()
            .any(|&this_vcc| instruction.write(this_vcc).is_some())
    }) {
        return Ok(None);
    }
    if range_insts(program, span).any(|instruction| {
        vcc.iter()
            .any(|&this_vcc| instruction.read(this_vcc).is_some())
    }) {
        return Err("VCC: the body reads VCC, which the substituted loop's test writes".into());
    }
    let stored = |register: Reg| {
        walk().any(|(b, i, instruction)| {
            !span.contains(b, i) && instruction.write(register).is_some()
        })
    };
    let in_body = |register: Reg| {
        range_insts(program, span).any(|instruction| {
            instruction.read(register).is_some() || instruction.write(register).is_some()
        })
    };
    (0..VCC)
        .step_by(usize::from(n))
        .find(|&index| (index..index + n).all(|this_index| stored(Reg::S(this_index)) && !in_body(Reg::S(this_index))))
        .map(Some)
        .ok_or_else(|| "VCC: no scalar register the walk defines and the body leaves alone to keep VCC around the loop".into())
}

/// For a body run once per instance: four scalar registers (below VCC) that the walk outside
/// the body writes and the body neither reads nor writes, other than VCC's keeper `vcc`: the
/// lowest. Sound as [`vcc_keeper`]'s K is: the walk defines them, so the live-out check refuses
/// any read of them after X, and the body neither sees nor changes them.
fn waterfall_sgprs(
    program: &Program,
    w: &[bool],
    span: &Range,
    vcc: Option<u8>,
) -> Result<[u8; 4], String> {
    let stored = |register: Reg| {
        program
            .blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| w[*index])
            .any(|(index, block)| {
                block
                    .insts
                    .iter()
                    .enumerate()
                    .any(|(this_index, instruction)| {
                        !span.contains(index, this_index) && instruction.write(register).is_some()
                    })
            })
    };
    let in_body = |register: Reg| {
        range_insts(program, span).any(|instruction| {
            instruction.read(register).is_some() || instruction.write(register).is_some()
        })
    };
    let located: Vec<u8> = (0..VCC)
        .filter(|&index| Some(index) != vcc && stored(Reg::S(index)) && !in_body(Reg::S(index)))
        .take(4)
        .collect();
    located.try_into().map_err(|_| {
        "waterfall: not four scalar registers the walk defines and the body leaves alone".into()
    })
}

/// The highest VGPR any instruction names.
fn highest_vgpr(program: &Program) -> Option<u8> {
    program
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter())
        .flat_map(|item| item.reads.iter().chain(&item.writes))
        .filter_map(|(r, _)| match r {
            Reg::V(v) => Some(*v),
            _ => None,
        })
        .max()
}

/// The one block at `offset` (copies of blocks share an offset: then none).
fn block_at(program: &Program, displacement: usize) -> Option<usize> {
    let mut location = program
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| block.offset == displacement)
        .map(|(index, _)| index);
    let first = location.next()?;
    location.next().is_none().then_some(first)
}

/// The instruction at `offset`, with its block.
fn inst_at(program: &Program, displacement: usize) -> Option<(usize, &Inst)> {
    program
        .blocks
        .iter()
        .enumerate()
        .find_map(|(index, block)| {
            block
                .insts
                .iter()
                .find(|instruction| instruction.machine.offset == displacement)
                .map(|instruction| (index, instruction))
        })
}

/// The registers of an operand (scalars and VGPRs only).
fn regs_of(operand: &Operand) -> Vec<Reg> {
    match *operand {
        Operand::Scalar { code, dwords } => (0..dwords).map(|index| Reg::S(code + index)).collect(),
        Operand::Vector {
            reg: register,
            dwords,
        } => (0..dwords).map(|index| Reg::V(register + index)).collect(),
        _ => Vec::new(),
    }
}

/// The VGPRs whose old value `inst` reads in the lanes it writes, as the lowering reads it:
/// an accumulator (`v_fmac_f32`, `v_mac_*`, `v_dot*c`), `v_writelane_b32` (the other lanes
/// keep theirs), and a write of part of a register (a 16-bit result, an SDWA destination
/// that keeps the other bits, a `_d16` load). [`crate::ir::operand_reads`] leaves them out.
fn old_reads(instruction: &Inst) -> Vec<Reg> {
    let name = instruction.name();
    let keeps = match &instruction.fields {
        Fields::Valu(valu) => {
            name.contains("mac_")
                || name.starts_with("v_dot") && name.contains("c_")
                || name == "v_writelane_b32"
                || match valu.sdwa {
                    Some(this_sdwa) => this_sdwa.dst_sel < 6 && this_sdwa.dst_unused == 2,
                    None => made::partial(name),
                }
        }
        _ => {
            (name.contains("load") || name.contains("read"))
                && (name.ends_with("_d16") || name.ends_with("_d16_hi"))
        }
    };
    if !keeps {
        return Vec::new();
    }
    instruction
        .writes
        .iter()
        .map(|write| write.0)
        .filter(|r| matches!(r, Reg::V(_)))
        .collect()
}

/// The registers `inst` reads as operands, with the old values of [`old_reads`].
fn reads_of(program: &Program, instruction: &Inst) -> Vec<Reg> {
    let mut registers = ir::operand_reads(program, instruction);
    for item in old_reads(instruction) {
        if !registers.contains(&item) {
            registers.push(item);
        }
    }
    registers
}

/// Checks 1 to 3, the ray and t min registers; the walk's blocks.
fn check_site(site: &Site, program: &Program) -> Result<Vec<bool>, String> {
    let ok_or_else_result =
        block_at(program, site.entry).ok_or_else(|| "entry: no single block at E".to_string())?;
    let x = block_at(program, site.exit).ok_or_else(|| "exit: no single block at X".to_string())?;
    // W: reachable from E without passing X.
    let mut w = vec![false; program.blocks.len()];
    let mut workload = vec![ok_or_else_result];
    w[ok_or_else_result] = true;
    let mut reaches_x = false;
    while let Some(b) = workload.pop() {
        for item in program.blocks[b].exit.successors() {
            if item == x {
                reaches_x = true;
                continue;
            }
            if !w[item] {
                w[item] = true;
                workload.push(item);
            }
        }
    }
    if !reaches_x {
        return Err("exit: X is not reached from E".into());
    }
    // 1. One entry, one exit. A block no path from the program's entry reaches has no edges
    // (an `s_nop` after a branch, falling into a loop head).
    let mut reached = vec![false; program.blocks.len()];
    for item in ir::reverse_postorder(&program.blocks) {
        reached[item] = true;
    }
    if !reached[ok_or_else_result] {
        return Err("entry: E is not reached from the program's entry".into());
    }
    for (index, block) in program
        .blocks
        .iter()
        .enumerate()
        .filter(|(index, _)| w[*index])
    {
        if index != ok_or_else_result
            && block
                .preds
                .iter()
                .any(|&predicate| !w[predicate] && reached[predicate])
        {
            return Err("one entry: an edge from outside enters the walk past E".into());
        }
        if block
            .exit
            .successors()
            .iter()
            .any(|&item| !w[item] && item != x)
        {
            return Err("one exit: an edge leaves the walk elsewhere than to X".into());
        }
    }
    let outside: Vec<usize> = program.blocks[ok_or_else_result]
        .preds
        .iter()
        .copied()
        .filter(|&predicate| !w[predicate] && reached[predicate])
        .collect();
    if outside.is_empty() {
        return Err("entry: E is not entered from outside the walk".into());
    }
    let walk = || {
        program
            .blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| w[*index])
            .flat_map(|(_, this_block)| this_block.insts.iter())
    };
    // 2. The node tests: the listed ones, in the listed form.
    let tests: Vec<&Inst> = walk()
        .filter(|item| item.name().starts_with("image_bvh"))
        .collect();
    let (name, node_dwords) = match site.bottom {
        None => ("image_bvh64_intersect_ray", 2),
        Some(_) => ("image_bvh_intersect_ray", 1),
    };
    let listed: Vec<usize> = iter::once(site.test).chain(site.bottom).collect();
    if tests.len() != listed.len()
        || listed.iter().any(|&this_listed| {
            !tests.iter().any(|this_test| {
                this_test.machine.offset == this_listed && this_test.name() == name
            })
        })
    {
        return Err(format!(
            "node tests: not exactly the listed ones in the walk, as {name}"
        ));
    }
    let test = tests
        .iter()
        .find(|this_test| this_test.machine.offset == site.test)
        .expect("found above");
    let Fields::Image { addr: address, .. } = &test.fields else {
        return Err("node tests: not an image instruction".into());
    };
    let registers: Vec<u8> = address
        .iter()
        .flat_map(regs_of)
        .filter_map(|item| match item {
            Reg::V(v) => Some(v),
            _ => None,
        })
        .collect();
    if registers.len() != node_dwords + 10 {
        return Err("ray: the node test names other registers than the listed ones".into());
    }
    for (&named, &r) in registers[node_dwords..node_dwords + 7]
        .iter()
        .zip(&site.ray)
    {
        if r & RAY_SGPR == 0 {
            if u16::from(named) != r {
                return Err("ray: the node test names other registers than the listed ones".into());
            }
            continue;
        }
        // An SGPR the walk copies into the test's register just before the test, and does
        // not write: its value at E is the one every test reads.
        let s = Reg::S(r as u8);
        if r > RAY_SGPR | 0xff || walk().any(|item| item.write(s).is_some()) {
            return Err("ray: the walk writes a listed scalar ray register".into());
        }
        let copied = unique_inst(program, site.test).is_some_and(|(b, i)| {
            let latest = program.blocks[b].insts[..i].iter().rev().find(|instruction| instruction.write(Reg::V(named)).is_some());
            latest.is_some_and(|inst| {
                inst.name() == "v_mov_b32"
                    && matches!(&inst.fields, Fields::Valu(v) if v.abs == 0 && v.neg == 0 && v.sdwa.is_none() && v.dpp.is_none()
                        && v.src.len() == 1 && regs_of(&v.src[0]) == [s])
            })
        });
        if !copied {
            return Err(
                "ray: a listed scalar ray register is not what the node test's register holds"
                    .into(),
            );
        }
    }
    // T min from a register: one the walk does not write, read by the listed test in W.
    if let Tmin::Reg {
        reg: register,
        test,
    } = site.tmin
    {
        if walk().any(|item| item.write(Reg::V(register)).is_some()) {
            return Err("t min: the walk writes its register".into());
        }
        if !walk().any(|item| item.machine.offset == test && item.read(Reg::V(register)).is_some())
        {
            return Err(
                "t min: the listed triangle test is not in the walk or does not read it".into(),
            );
        }
    }
    // Lane flags from a register: one the walk reads and does not write (its value at E is
    // the one every lane's walk takes).
    if let Some(register) = site.lane_flags {
        if walk().any(|item| item.write(Reg::V(register)).is_some()) {
            return Err("lane flags: the walk writes their register".into());
        }
        if !walk().any(|item| item.read(Reg::V(register)).is_some()) {
            return Err("lane flags: the walk does not read their register".into());
        }
    }
    stack_check(site, program, &w, x)?;
    // 3. No store, atomic or export in the walk; LDS writes are its stack, and the exchange
    // that pops it (the top taken, the empty mark put) is the only LDS atomic allowed.
    for inst in walk() {
        let name = inst.name();
        let memory = matches!(
            inst.fields,
            Fields::Smem { .. }
                | Fields::Flat { .. }
                | Fields::Buffer { .. }
                | Fields::Image { .. }
        );
        if matches!(inst.fields, Fields::Exp { .. })
            || memory && (name.contains("store") || name.contains("atomic"))
            || name == "s_sendmsg"
        {
            return Err("side effects: the walk stores, exports or sends".into());
        }
        if let Fields::Ds { gds, .. } = inst.fields {
            let plain = [
                "ds_read",
                "ds_write",
                "ds_swizzle",
                "ds_permute",
                "ds_bpermute",
            ]
            .iter()
            .any(|item| name.starts_with(item));
            if gds || !(plain || name == "ds_wrxchg_rtn_b32") {
                return Err(format!(
                    "side effects: the walk holds an LDS atomic ({name})"
                ));
            }
        }
    }
    Ok(w)
}

/// The stack registers a site lists ([`Meaning::Stack`]): each one the walk writes with
/// `v_writelane_b32`, and one X's block writes, in its first instruction that reads or writes
/// the register or writes EXEC, without reading its old value: in the lanes that run the walk
/// (EXEC at X is EXEC at E) what the query gives in it is never read.
fn stack_check(site: &Site, program: &Program, w: &[bool], x: usize) -> Result<(), String> {
    for &(register, _) in site
        .outputs
        .iter()
        .filter(|output| output.1 == Meaning::Stack)
    {
        let r = Reg::V(register);
        let lane_writes = program
            .blocks
            .iter()
            .enumerate()
            .filter(|(index, _)| w[*index])
            .flat_map(|(_, block)| block.insts.iter());
        if !lane_writes.clone().any(|lane_write| {
            lane_write.name() == "v_writelane_b32" && lane_write.write(r).is_some()
        }) {
            return Err(format!("stack: the walk writes no lane of v{register}"));
        }
        let first = program.blocks[x].insts.iter().find(|instruction| {
            instruction.write(r).is_some()
                || reads_of(program, instruction).contains(&r)
                || instruction.write(Reg::S(EXEC)).is_some()
        });
        let stored = first.is_some_and(|this_first| {
            this_first.write(r).is_some()
                && !reads_of(program, this_first).contains(&r)
                && this_first.write(Reg::S(EXEC)).is_none()
        });
        if !stored {
            return Err(format!(
                "stack: X does not write v{register} before anything reads it"
            ));
        }
    }
    Ok(())
}

/// Whether EXEC at X is EXEC at E, as the query leaves it: X's first instruction sets EXEC
/// from a register without reading it (check 4 then covers that register), or every edge
/// from the walk into X carries EXEC as it was at E. The latter by a must-analysis over W of
/// the registers that hold E's EXEC: a copy carries it, a save of EXEC carries its old value,
/// an AND or OR of two such registers is it again; any other write ends it.
///
/// A wave64 program's lane masks are register pairs (`s_mov_b64`, `s_and_b64`,
/// `s_and_saveexec_b64`...), each named here by its first register: a copy or an AND or OR
/// carries a pair that holds E's EXEC whole, and a write of either register of a pair ends it.
/// A write of one half of EXEC (`exec_lo`, `exec_hi`) is no copy of a mask and ends it. EXEC
/// is the console wave's, all 64 lanes; its lanes are the lanes a query runs in whichever host
/// wave holds them (the lowering keeps each lane's bit as its own condition).
fn exec_kept(program: &Program, w: &[bool], number: usize, x: usize) -> bool {
    let exec = Reg::S(EXEC);
    // (the mask forms of the program's wave size, and how many registers a mask takes)
    let (mov, and, or, width) = if program.wave64 {
        ("s_mov_b64", "s_and_b64", "s_or_b64", 2)
    } else {
        ("s_mov_b32", "s_and_b32", "s_or_b32", 1)
    };
    // The first register of a mask operand or destination: `width` registers in a row.
    let bit_mask = |registers: Vec<Reg>| match registers[..] {
        [r] if width == 1 => Some(r),
        [Reg::S(left), Reg::S(right)] if width == 2 && right == left + 1 => Some(Reg::S(left)),
        _ => None,
    };
    if let Some(first) = program.blocks[x].insts.first()
        && first.name() == mov
        && (0..width).all(|index| first.write(Reg::S(EXEC + index)).is_some())
        && (0..width).all(|index| first.read(Reg::S(EXEC + index)).is_none())
    {
        return true;
    }
    let transfer = |retained: &mut BTreeSet<Reg>, instruction: &Inst| {
        let name = instruction.name();
        let earlier = retained.clone();
        let source: Vec<Option<Reg>> = match &instruction.fields {
            Fields::Sop { src: source, .. } => source
                .iter()
                .map(|this_source| bit_mask(regs_of(this_source)))
                .collect(),
            _ => Vec::new(),
        };
        let held_source = |this_number: usize| {
            source
                .get(this_number)
                .copied()
                .flatten()
                .is_some_and(|value| earlier.contains(&value))
        };
        let dst = match &instruction.fields {
            Fields::Sop {
                dst: Some(target), ..
            } => bit_mask(regs_of(target)),
            _ => None,
        };
        let carried = match name {
            this_name if this_name == mov => held_source(0),
            this_name if this_name == and || this_name == or => held_source(0) && held_source(1),
            // (a save of a mask of the program's width)
            _ if name.contains("saveexec")
                && name.ends_with(if width == 2 { "_b64" } else { "_b32" }) =>
            {
                earlier.contains(&exec)
            }
            _ => false,
        };
        for (r, _) in &instruction.writes {
            retained.remove(r);
            // (the pair whose second register it is)
            if let Reg::S(s) = *r
                && width == 2
                && s > 0
            {
                retained.remove(&Reg::S(s - 1));
            }
        }
        if carried && let Some(target) = dst {
            retained.insert(target);
        }
    };
    let order = ir::reverse_postorder(&program.blocks);
    // `None`: not reached yet (every register).
    let mut b_tree_sets: Vec<Option<BTreeSet<Reg>>> = vec![None; program.blocks.len()];
    let mut modified = true;
    while modified {
        modified = false;
        for &item in order.iter().filter(|&&this_order| w[this_order]) {
            let mut retained: Option<BTreeSet<Reg>> =
                (item == number).then(|| BTreeSet::from([exec]));
            for &predicate in program.blocks[item]
                .preds
                .iter()
                .filter(|&&predicate| w[predicate])
            {
                if let Some(b_tree_set) = &b_tree_sets[predicate] {
                    retained = Some(match retained {
                        None => b_tree_set.clone(),
                        Some(this_retained) => {
                            this_retained.intersection(b_tree_set).copied().collect()
                        }
                    });
                }
            }
            let Some(mut retained) = retained else {
                continue;
            };
            for instruction in &program.blocks[item].insts {
                transfer(&mut retained, instruction);
            }
            if b_tree_sets[item].as_ref() != Some(&retained) {
                b_tree_sets[item] = Some(retained);
                modified = true;
            }
        }
    }
    program.blocks[x]
        .preds
        .iter()
        .filter(|&&predicate| w[predicate])
        .all(|&predicate| {
            b_tree_sets[predicate]
                .as_ref()
                .is_some_and(|b_tree_set| b_tree_set.contains(&exec))
        })
}

/// Whether `inst` reads `r` only as the committed-status test reads a node pointer: a
/// compare of it with 0 for equality, or its bit 2 (`r & 4`), which is 0 for a committed
/// pointer (a triangle's) and for the query's 1 alike. Either gives the same for the walk's
/// pointer and the query's value.
fn status_test(inst: &Inst, register: Reg) -> bool {
    // (a scalar pointer, [`Body::scalars`]: `s_cmp_eq_u32` / `s_cmp_lg_u32` with 0)
    if let (Reg::S(code), Fields::Sop { src: source, .. }) = (register, &inst.fields) {
        let scalar = Operand::Scalar { code, dwords: 1 };
        let zero = Operand::Const(128);
        return matches!(inst.name(), "s_cmp_eq_u32" | "s_cmp_lg_u32")
            && (source[..] == [scalar, zero] || source[..] == [zero, scalar]);
    }
    let Reg::V(reg) = register else { return false };
    let Fields::Valu(valu) = &inst.fields else {
        return false;
    };
    if valu.abs != 0
        || valu.neg != 0
        || valu.opsel != 0
        || valu.clamp
        || valu.omod != 0
        || valu.sdwa.is_some()
        || valu.dpp.is_some()
    {
        return false;
    }
    // (inline constants: code 128 + n is n)
    let constant = match inst.name() {
        "v_cmp_eq_u32" | "v_cmp_ne_u32" | "v_cmpx_eq_u32" | "v_cmpx_ne_u32" | "v_cmp_eq_i32"
        | "v_cmp_ne_i32" | "v_cmpx_eq_i32" | "v_cmpx_ne_i32" => 128,
        "v_and_b32" => 132,
        _ => return false,
    };
    let vector = Operand::Vector { reg, dwords: 1 };
    let c = Operand::Const(constant);
    valu.src[..] == [c, vector] || valu.src[..] == [vector, c]
}

/// Why a check gave up: a condition outgrew the table of [`Bools`], after which every
/// condition built is wrong.
const TOO_LARGE: &str = "lane conditions too large";

/// The block of a read by an instruction that reads other lanes' registers ([`lane_live_in`]
/// follows one lane, and such a read sees another lane's value wherever that lane
/// is): no write on the reading lane's way ends it, and it always counts.
const ANYWHERE: usize = usize::MAX;

/// The reads that may see a register's value: per block holding such reads, the lanes in
/// which one of them still sees it ([`ANYWHERE`] for reads of other lanes' registers).
type Reads = BTreeMap<usize, Bool>;

/// Live registers with the reads that may see them.
type Live = BTreeMap<Reg, Reads>;

/// The program's lane conditions as the lowering emits it, on a copy of
/// the structuriser's booleans in which the checks build their own.
///
/// A condition names lanes by the structuriser's atoms, each a lane's bit of a mask that is a
/// function of one SSA value. Outside loops an atom has one value per lane, so conditions
/// about one lane at different places can be met together. A value defined in a loop has one
/// value per pass: a condition carried from one pass to another (over a back edge), or
/// between a pass and code outside the loop that does not see that pass (backwards to the
/// code before the loop, forwards to the code after it), forgets its atoms born in the loop.
/// It then holds for any value of them, so it takes in every lane it took in before: that
/// errs toward "live" and "derived", never away from them.
struct Lanes<'a> {
    p: &'a Program,
    b: Bools,
    /// Reverse-postorder index of each block (`usize::MAX`: not reached).
    index: Vec<usize>,
    /// Per block, in predecessor order (the order of its phis' arguments): the predecessor,
    /// and whether over its taken edge (the first successor).
    incoming: Vec<Vec<(usize, bool)>>,
    /// Per loop header: its loop's blocks, by reverse-postorder index.
    loops: HashMap<usize, Vec<bool>>,
    /// Per block: the headers of the loops holding it.
    within: Vec<Vec<usize>>,
    /// Per block: its mask joins, each its variable and what each predecessor brings.
    joins: Vec<Vec<(Bool, Vec<Bool>)>>,
    guards: Vec<Vec<Option<Bool>>>,
    reach: Vec<Bool>,
    /// Per block closed by a branch on a lane condition: when a lane takes it.
    when: Vec<Option<Bool>>,
    /// The block defining each value.
    defs: HashMap<Value, usize>,
    /// The first-lane reads of the proven per-lane resource loops: each lane's own value
    /// (`lower.rs`).
    own: HashSet<Value>,
    /// What the lane reads of [`active_lane_reads`] give: a lane of EXEC's.
    active: HashSet<Value>,
    /// Per block: the site whose walk holds it.
    walk_of: Vec<Option<usize>>,
    /// Per site: its walk's blocks, by reverse-postorder index.
    walk_sets: Vec<Vec<bool>>,
    /// The lane's bit of each select's condition (`v_cndmask_b32`, wave32), by the value of
    /// its mask, where the structuriser knows it or the mask is a constant: a select reads
    /// each operand only in the lanes that pick it ([`Self::pick`]).
    selects: HashMap<Value, Bool>,
}

impl<'a> Lanes<'a> {
    /// The conditions of `st`, the structurised `p`, with the compares of the per-lane
    /// resource loops that resource tracking proved (`res`) true in every lane: so
    /// `lower.rs` `valu` emits them, and each lane that enters such a loop runs its body once
    /// and leaves (its retry mask is empty).
    fn new(
        program: &'a Program,
        structured: &Structured,
        resources: Option<&Resources>,
    ) -> Result<Self, String> {
        let mut b = structured.bools.clone();
        let mut proven = Vec::new();
        let mut owned = HashSet::default();
        if let Some(resource) = resources {
            owned.extend(resource.waterfall.reads.iter().copied());
            for &(blk, item) in &resource.waterfall.compares {
                let instruction = &program.blocks[blk].insts[item];
                // (the lane atom of a compare names the low dword of the mask it writes)
                let bit_mask = if instruction.name().starts_with("v_cmpx") {
                    instruction.write(Reg::S(EXEC))
                } else {
                    instruction
                        .writes
                        .iter()
                        .find(|w| matches!(w.0, Reg::S(_)))
                        .map(|this_write| this_write.1)
                };
                if let Some(variable) =
                    bit_mask.and_then(|this_bit_mask| b.var(Atom::Lane(this_bit_mask)))
                {
                    proven.push(variable);
                }
            }
        }
        let lowered =
            |b: &mut Bools, x: Bool| proven.iter().fold(x, |x, &v| b.compose(x, v, Bool::TRUE));
        let guards = structured
            .guards
            .iter()
            .map(|block| {
                block
                    .iter()
                    .map(|g| g.map(|g| lowered(&mut b, g)))
                    .collect()
            })
            .collect();
        let reach = structured
            .reach
            .iter()
            .map(|&r| lowered(&mut b, r))
            .collect();
        let when = structured
            .exits
            .iter()
            .map(|this_exit| match *this_exit {
                LaneExit::Branch { when, .. } => Some(lowered(&mut b, when)),
                _ => None,
            })
            .collect();
        let active = active_lane_reads(program);
        // (a mask written as a constant: no lane's bit, or every lane's)
        let mut selects = HashMap::default();
        if !program.wave64 {
            let mut constants: HashMap<Value, Bool> = HashMap::default();
            for instruction in program.blocks.iter().flat_map(|b| &b.insts) {
                if let (Fields::Sop { src: source, .. }, "s_mov_b32", Some(&(Reg::S(_), w))) = (
                    &instruction.fields,
                    instruction.name(),
                    instruction.writes.first(),
                ) {
                    match source.first().and_then(constant) {
                        Some(0) => drop(constants.insert(w, Bool::FALSE)),
                        Some(u32::MAX) => drop(constants.insert(w, Bool::TRUE)),
                        _ => {}
                    }
                }
            }
            for instruction in program.blocks.iter().flat_map(|b| &b.insts) {
                let Some(m) = select_mask(instruction) else {
                    continue;
                };
                let bit = match structured.masks.get(&m) {
                    Some(&mask) => Some(lowered(&mut b, mask)),
                    None => constants.get(&m).copied(),
                };
                if let Some(x) = bit {
                    selects.insert(m, x);
                }
            }
        }
        let block_count = program.blocks.len();
        let mut definitions = HashMap::default();
        for (blk, block) in program.blocks.iter().enumerate() {
            definitions.extend(block.phis.iter().map(|ph| (ph.value, blk)));
            definitions.extend(
                block
                    .insts
                    .iter()
                    .flat_map(|instruction| instruction.writes.iter())
                    .map(|item| (item.1, blk)),
            );
        }
        // (in the order of the joins' values: the same conditions from run to run)
        let mut masks: Vec<(&Value, &Vec<Bool>)> = structured.phi_masks.iter().collect();
        masks.sort_unstable_by_key(|mask| *mask.0);
        let mut joins = vec![Vec::new(); block_count];
        for (identifier, brought) in masks {
            if let (Some(&blk), Some(variable)) =
                (definitions.get(identifier), b.var(Atom::Phi(*identifier)))
            {
                let brought = brought
                    .iter()
                    .map(|&this_brought| lowered(&mut b, this_brought))
                    .collect();
                joins[blk].push((variable, brought));
            }
        }
        let order = ir::reverse_postorder(&program.blocks);
        let mut index = vec![usize::MAX; block_count];
        for (this_index, &blk) in order.iter().enumerate() {
            index[blk] = this_index;
        }
        let mut incoming = vec![Vec::new(); block_count];
        for (this_index, block) in program.blocks.iter().enumerate() {
            for (k, s) in block.exit.successors().into_iter().enumerate() {
                incoming[s].push((this_index, k == 0));
            }
        }
        // Natural loops: each back edge's header with the blocks that reach the edge's
        // source without passing the header (the graph is reducible: `structure`).
        let mut loops: HashMap<usize, Vec<bool>> = HashMap::default();
        for &item in &order {
            for this_item in program.blocks[item].exit.successors() {
                if index[this_item] > index[item] {
                    continue;
                }
                let set = loops
                    .entry(this_item)
                    .or_insert_with(|| vec![false; order.len()]);
                set[index[this_item]] = true;
                let mut workload = vec![item];
                while let Some(x) = workload.pop() {
                    if index[x] == usize::MAX || mem::replace(&mut set[index[x]], true) {
                        continue;
                    }
                    workload.extend(program.blocks[x].preds.iter().copied());
                }
            }
        }
        let within = (0..block_count)
            .map(|blk| {
                let mut hs: Vec<usize> = loops
                    .iter()
                    .filter(|(_, set)| index[blk] != usize::MAX && set[index[blk]])
                    .map(|(&h, _)| h)
                    .collect();
                hs.sort_unstable();
                hs
            })
            .collect();
        if b.overflowed() {
            return Err("lane conditions too large".into());
        }
        Ok(Lanes {
            p: program,
            b,
            index,
            incoming,
            loops,
            within,
            joins,
            guards,
            reach,
            when,
            defs: definitions,
            own: owned,
            active,
            walk_of: vec![None; block_count],
            walk_sets: Vec::new(),
            selects,
        })
    }

    /// The sites' walks (each the blocks of one).
    fn set_walks(&mut self, walks: &[Vec<bool>]) {
        let reached = self
            .index
            .iter()
            .filter(|&&this_index| this_index != usize::MAX)
            .count();
        self.walk_sets = walks
            .iter()
            .map(|walk| {
                let mut set = vec![false; reached];
                for (block, _) in walk.iter().enumerate().filter(|(_, x)| **x) {
                    if self.index[block] != usize::MAX {
                        set[self.index[block]] = true;
                    }
                }
                set
            })
            .collect();
        for (this_index, walk) in walks.iter().enumerate() {
            for (block, _) in walk.iter().enumerate().filter(|(_, x)| **x) {
                self.walk_of[block] = Some(this_index);
            }
        }
        // Which lanes reach code kept outside the walks is said of the program as it is, in
        // part by the walks' conditions, which the substitution takes away: what is left
        // holds for any value of them (a block's reach only ever says which lanes may run it).
        for block in 0..self.reach.len() {
            if self.walk_of[block].is_none() {
                self.reach[block] = self.forget_walks(self.reach[block]);
            }
        }
    }

    /// `c` with the atoms born in any walk forgotten.
    fn forget_walks(&mut self, c: Bool) -> Bool {
        if c == Bool::FALSE || c == Bool::TRUE {
            return c;
        }
        let walks = &self.walk_sets;
        self.b.forget_where(c, &|i| {
            walks
                .iter()
                .any(|walk| walk.get(i).copied().unwrap_or(false))
        })
    }

    fn or(&mut self, first: Bool, c: Bool) -> Bool {
        self.b.or(first, c)
    }

    fn and(&mut self, first: Bool, c: Bool) -> Bool {
        self.b.and(first, c)
    }

    fn not(&mut self, first: Bool) -> Bool {
        self.b.not(first)
    }

    /// What holds in a lane that leaves block `q` over its taken edge (`taken`) or the other.
    fn edge(&mut self, number: usize, claimed: bool) -> Bool {
        match (self.when[number], self.p.blocks[number].exit) {
            (
                Some(w),
                Exit::Branch {
                    taken: t,
                    not_taken: nt,
                },
            ) if t != nt => {
                if claimed {
                    w
                } else {
                    self.b.not(w)
                }
            }
            _ => Bool::TRUE,
        }
    }

    /// `c` with the atoms born in the loops of `headers` forgotten.
    fn forget_loops(&mut self, c: Bool, headers: &[usize]) -> Bool {
        if headers.is_empty() || c == Bool::FALSE || c == Bool::TRUE {
            return c;
        }
        let loops = &self.loops;
        let inside = |number: &usize, this_number: usize| {
            loops
                .get(number)
                .is_some_and(|set| set.get(this_number).copied().unwrap_or(false))
        };
        self.b
            .forget_where(c, &|i| headers.iter().any(|header| inside(header, i)))
    }

    /// `c` with the atoms born in site `k`'s walk, and in the loops of `headers`, forgotten.
    fn forget_walk(&mut self, c: Bool, number: usize, headers: &[usize]) -> Bool {
        if c == Bool::FALSE || c == Bool::TRUE {
            return c;
        }
        let (loops, walk) = (&self.loops, &self.walk_sets[number]);
        let inside = |this_number: &usize, inner_number: usize| {
            loops
                .get(this_number)
                .is_some_and(|set| set.get(inner_number).copied().unwrap_or(false))
        };
        self.b.forget_where(c, &|i| {
            walk.get(i).copied().unwrap_or(false) || headers.iter().any(|header| inside(header, i))
        })
    }

    /// The headers of the loops holding `from` or `also` and not `to`.
    fn left(&self, origin: usize, also: Option<usize>, destination: usize) -> Vec<usize> {
        let mut hs: Vec<usize> = self.within[origin]
            .iter()
            .chain(also.map_or(&[][..], |this_also| &self.within[this_also][..]))
            .copied()
            .collect();
        hs.retain(|item| !self.within[destination].contains(item));
        hs.sort_unstable();
        hs.dedup();
        hs
    }

    /// Backwards over the edge into block `s` from its `n`-th predecessor: of the lanes at
    /// that predecessor's end, those that go to `s` and for which `c` then holds at `s`.
    fn carry_back(&mut self, c: Bool, number: usize, this_number: usize) -> Bool {
        if c == Bool::FALSE {
            return c;
        }
        let (q, claimed) = self.incoming[number][this_number];
        let c = if self.index[number] <= self.index[q] {
            // back to the previous pass
            self.forget_loops(c, &[number])
        } else {
            // A mask joined at `s` is, in a lane that comes from `q`, the one `q` brings.
            let mut c = c;
            for this_index in 0..self.joins[number].len() {
                let (variable, f) = (
                    self.joins[number][this_index].0,
                    self.joins[number][this_index].1[this_number],
                );
                c = self.b.compose(c, variable, f);
            }
            // into a loop's first pass from before it
            if self.loops.contains_key(&number) {
                self.forget_loops(c, &[number])
            } else {
                c
            }
        };
        let edge_result = self.edge(q, claimed);
        self.b.and(c, edge_result)
    }

    /// Forwards over the same edge: of the lanes at the predecessor's end in which `c` holds
    /// (about a value defined in block `d`), those that arrive at `s` over it.
    fn carry_fwd(&mut self, c: Bool, number: usize, this_number: usize, d: Option<usize>) -> Bool {
        if c == Bool::FALSE {
            return c;
        }
        let (q, claimed) = self.incoming[number][this_number];
        // Out of a walk, which the query replaces: what the walk's code says is gone.
        if let Some(k) = self.walk_of[q].filter(|&item| self.walk_of[number] != Some(item)) {
            let output = self.left(q, d, number);
            return self.forget_walk(c, k, &output);
        }
        let edge_result = self.edge(q, claimed);
        let and_result = self.b.and(c, edge_result);
        let reach = self.reach[q];
        let and_result = self.b.and(and_result, reach);
        if self.index[number] <= self.index[q] {
            // into the next pass
            return self.forget_loops(and_result, &[number]);
        }
        let output = self.left(q, d, number);
        let mut forget_loops_result = self.forget_loops(and_result, &output);
        for this_index in 0..self.joins[number].len() {
            let (variable, f) = (
                self.joins[number][this_index].0,
                self.joins[number][this_index].1[this_number],
            );
            let differ = self.b.xor(variable, f);
            let same = self.b.not(differ);
            forget_loops_result = self.b.and(forget_loops_result, same);
        }
        forget_loops_result
    }

    /// `c`, which says in which lanes value `v` is so, where block `u` reads `v`: out of the
    /// loops holding its definition and not `u`.
    fn at_use(&mut self, c: Bool, value: Value, u: usize) -> Bool {
        match self.defs.get(&value) {
            Some(&definition) if c != Bool::FALSE => {
                let output = self.left(definition, None, u);
                self.forget_loops(c, &output)
            }
            _ => c,
        }
    }

    /// Whether some lane can run instruction `i` of block `blk` with `c` holding.
    fn runs(&mut self, block: usize, number: usize, c: Bool) -> bool {
        if c == Bool::FALSE {
            return false;
        }
        let mut everything = vec![(self.reach[block], true), (c, true)];
        everything.extend(self.guards[block][number].map(|item| (item, true)));
        self.b.meet(&everything)
    }

    /// The lanes in which what `inst` writes to `r` (block `blk`, index `i`) carries what
    /// `of` follows, where its new value carries it in `new`: a vector write under a guard is
    /// a choice per lane, the new value in the guard's lanes and the old one in the others;
    /// a write that keeps part of the old value or adds into it ([`old_reads`]) carries the
    /// old value in every lane. Only lanes that reach the block hold what it writes.
    fn written(
        &mut self,
        hash_map: &HashMap<Value, Bool>,
        instruction: &Inst,
        block: usize,
        number: usize,
        r: Reg,
        updated: Bool,
    ) -> Bool {
        let previous = |s: &mut Self| match instruction.read(r).and_then(|this_instruction| {
            hash_map
                .get(&this_instruction)
                .map(|&item| (this_instruction, item))
        }) {
            Some((v, c)) => s.at_use(c, v, block),
            None => Bool::FALSE,
        };
        let c = match self.guards[block][number] {
            _ if old_reads(instruction).contains(&r) => {
                let previous = previous(self);
                self.b.or(updated, previous)
            }
            Some(g) if matches!(r, Reg::V(_)) => {
                let previous = previous(self);
                let ran = self.b.and(g, updated);
                let ng = self.b.not(g);
                let retained = self.b.and(ng, previous);
                self.b.or(ran, retained)
            }
            _ => updated,
        };
        let reach = self.reach[block];
        self.b.and(c, reach)
    }

    /// The lanes in which the registers `data` that `inst` (in block `blk`) reads carry what
    /// `of` follows (a select's operand only in the lanes that pick it, [`Self::pick`]). An
    /// instruction that reads other lanes' registers carries it in every lane if any lane's
    /// does.
    fn sources(
        &mut self,
        hash_map: &HashMap<Value, Bool>,
        instruction: &Inst,
        block: usize,
        registers: &[Reg],
    ) -> Bool {
        let mut c = Bool::FALSE;
        for &(item, this_item) in &instruction.reads {
            if let Some(&x) = hash_map
                .get(&this_item)
                .filter(|_| registers.contains(&item))
            {
                let mut x = self.at_use(x, this_item, block);
                if let Some(k) = self.pick(instruction, block, item) {
                    x = self.b.and(x, k);
                }
                c = self.b.or(c, x);
            }
        }
        if c != Bool::FALSE && other_lanes(instruction, &self.own) {
            Bool::TRUE
        } else {
            c
        }
    }

    /// The registers among `operands` through which `inst` (in block `blk`) reads a value
    /// `of` gives, each with the lanes in which it does: the lanes `of` gives where `inst`
    /// reads its own lane's register (a select's operand only in the lanes that pick it,
    /// [`Self::pick`]), every lane where it reads other lanes' (a read across lanes is a read
    /// in any lane).
    fn used(
        &mut self,
        hash_map: &HashMap<Value, Bool>,
        instruction: &Inst,
        block: usize,
        operands: &[Reg],
    ) -> Vec<(Reg, Bool)> {
        let anywhere = other_lanes(instruction, &self.own);
        let mut output = Vec::new();
        for &(item, this_item) in instruction
            .reads
            .iter()
            .filter(|(r, _)| operands.contains(r))
        {
            if let Some(&c) = hash_map
                .get(&this_item)
                .filter(|&&inner_item| inner_item != Bool::FALSE)
            {
                if anywhere {
                    output.push((item, Bool::TRUE));
                    continue;
                }
                let mut at_use_result = self.at_use(c, this_item, block);
                if let Some(k) = self.pick(instruction, block, item) {
                    at_use_result = self.b.and(at_use_result, k);
                }
                output.push((item, at_use_result));
            }
        }
        output
    }

    /// For a select of a register into itself (`v_cndmask_b32 v<d>` with `v<d>` one of its
    /// operands, [`Self::pick`]): the register, and the lanes that keep its value.
    fn keeps(&mut self, instruction: &Inst, block: usize) -> Option<(Reg, Bool)> {
        let [(d @ Reg::V(_), _)] = instruction.writes[..] else {
            return None;
        };
        let pick_result = self.pick(instruction, block, d)?;
        Some((d, pick_result))
    }

    /// The lanes in which select `inst` (in block `blk`) reads register `r` as an operand
    /// where it is one of its two operands and not the other, and the select's condition is
    /// known ([`Self::selects`]): the lanes whose bit of the mask picks it (the second operand
    /// where it is set). `None`: any lane that runs it may read `r`.
    fn pick(&mut self, instruction: &Inst, block: usize, register: Reg) -> Option<Bool> {
        let bit_mask = select_mask(instruction)?;
        let select = *self.selects.get(&bit_mask)?;
        let Fields::Valu(valu) = &instruction.fields else {
            return None;
        };
        let (first, second) = (
            regs_of(valu.src.first()?).contains(&register),
            regs_of(valu.src.get(1)?).contains(&register),
        );
        let k = match (first, second) {
            (true, false) => self.b.not(select),
            (false, true) => select,
            _ => return None,
        };
        Some(self.at_use(k, bit_mask, block))
    }

    /// The lanes in which phi `ph` of block `blk` carries what `of` follows.
    fn phi(&mut self, hash_map: &HashMap<Value, Bool>, block: usize, ph: &Phi) -> Bool {
        let mut c = Bool::FALSE;
        for (index, argument) in ph.args.iter().enumerate() {
            if let Some(&x) = hash_map.get(argument) {
                let definition = self.defs.get(argument).copied();
                let x = self.carry_fwd(x, block, index, definition);
                c = self.b.or(c, x);
            }
        }
        c
    }
}

/// Whether `inst` reads other lanes' registers: a cross-lane read (`v_readlane`, a first-lane
/// read other than a proven per-lane resource loop's, which the lowering makes the lane's
/// own), DPP, a lane permute.
fn other_lanes(instruction: &Inst, hash_set: &HashSet<Value>) -> bool {
    let name = instruction.name();
    match &instruction.fields {
        Fields::Valu(valu) => {
            valu.dpp.is_some()
                || name.starts_with("v_readlane")
                || name.starts_with("v_permlane")
                || name.starts_with("v_readfirstlane")
                    && !instruction
                        .writes
                        .iter()
                        .any(|write| hash_set.contains(&write.1))
        }
        Fields::Ds { .. } => matches!(
            name,
            "ds_swizzle_b32" | "ds_permute_b32" | "ds_bpermute_b32"
        ),
        _ => false,
    }
}

/// The value of the mask `v_cndmask_b32` `inst` reads as its condition (a lane takes the
/// second operand where its bit is set); `None` for another instruction, or a DPP select.
fn select_mask(instruction: &Inst) -> Option<Value> {
    let Fields::Valu(valu) = &instruction.fields else {
        return None;
    };
    if instruction.name() != "v_cndmask_b32" || valu.dpp.is_some() {
        return None;
    }
    match *valu.src.get(2)? {
        Operand::Scalar { code, .. } if code != NULL => instruction.read(Reg::S(code)),
        _ => None,
    }
}

/// The values of the `v_readlane_b32` whose lane is the first of a mask ANDed with EXEC
/// (`s_and_b32 sM, x, exec_lo` then `s_ff1_i32_b32 sL, sM` on the lane operand's values,
/// in its block, EXEC unchanged since the AND): like `v_readfirstlane_b32`, it reads a lane
/// EXEC holds, so it sees the register as that lane's own writes under EXEC left it, not
/// an inactive lane's older value. (Where the mask or EXEC is 0 no lane of EXEC is read; the
/// value is then the console's junk either way, and the code that reads it runs for no
/// lane.) For [`lane_live_in`] only: where values are followed the value is still taken as
/// any lane's.
fn active_lane_reads(program: &Program) -> HashSet<Value> {
    let exec = Operand::Scalar {
        code: EXEC,
        dwords: 1,
    };
    let mut output = HashSet::default();
    for block in &program.blocks {
        // (each value's writer in this block, by index; EXEC unchanged from it to the read)
        let hash_map: HashMap<Value, usize> = block
            .insts
            .iter()
            .enumerate()
            .flat_map(|(index, instruction)| {
                instruction
                    .writes
                    .iter()
                    .map(move |this_write| (this_write.1, index))
            })
            .collect();
        let exec_since = |origin: usize, destination: usize| {
            block.insts[origin + 1..destination]
                .iter()
                .any(|instruction| instruction.write(Reg::S(EXEC)).is_some())
        };
        for (index, instruction) in block.insts.iter().enumerate() {
            let Fields::Valu(valu) = &instruction.fields else {
                continue;
            };
            if instruction.name() != "v_readlane_b32" {
                continue;
            }
            let Some(&Operand::Scalar { code, dwords: 1 }) = valu.src.get(1) else {
                continue;
            };
            let Some(&f) = instruction
                .read(Reg::S(code))
                .and_then(|this_instruction| hash_map.get(&this_instruction))
            else {
                continue;
            };
            let ff1 = &block.insts[f];
            let Fields::Sop { src: source, .. } = &ff1.fields else {
                continue;
            };
            let [Operand::Scalar { code: m, dwords: 1 }] = source[..] else {
                continue;
            };
            if ff1.name() != "s_ff1_i32_b32" {
                continue;
            }
            let Some(&a) = ff1.read(Reg::S(m)).and_then(|x| hash_map.get(&x)) else {
                continue;
            };
            let and = &block.insts[a];
            let Fields::Sop { src: source, .. } = &and.fields else {
                continue;
            };
            if and.name() == "s_and_b32" && source.contains(&exec) && !exec_since(a, index) {
                output.extend(instruction.writes.iter().map(|this_write| this_write.1));
            }
        }
    }
    output
}

/// `of` with the lanes `c` added to value `v`'s; whether that changed it.
fn raise(lanes: &mut Lanes, hash_map: &mut HashMap<Value, Bool>, value: Value, c: Bool) -> bool {
    if c == Bool::FALSE {
        return false;
    }
    let previous = hash_map.get(&value).copied().unwrap_or(Bool::FALSE);
    let updated = lanes.or(previous, c);
    if updated == previous {
        return false;
    }
    hash_map.insert(value, updated);
    true
}

/// `r` read in block `at` in the lanes `c`, added to `live`.
fn add_read(lanes: &mut Lanes, alive: &mut Live, register: Reg, location: usize, c: Bool) {
    if c == Bool::FALSE {
        return;
    }
    let or_insert_result = alive
        .entry(register)
        .or_default()
        .entry(location)
        .or_insert(Bool::FALSE);
    *or_insert_result = lanes.or(*or_insert_result, c);
}

/// Registers live into each block as one lane runs the program with each walk (`walks`, with
/// its E, X, site and body in `ends`) a query: E reads the query's inputs and EXEC and goes to
/// the loop head P; P goes to X', which writes the outputs and goes to X, and where the site
/// has a body, to P', which writes the candidate registers and goes to the body's first
/// instruction C; the body's instruction before J goes back to P, and J reads the decision
/// register. Each read that keeps a register live carries the lanes in
/// which it still sees the value (at first the read's guard); a vector write under a guard
/// takes the guard's lanes out of them, and the read goes when none is left; any other write
/// ends it. A select whose condition is known reads each operand only in the lanes that pick
/// it, and a select of a register into itself writes it only in the lanes that pick the other
/// operand ([`Lanes::pick`], [`Lanes::keeps`]); an ALU instruction none of whose results is
/// live reads nothing that is (the liveness of what the program's effects depend on: a
/// value only dead code reads is not live). Carried backwards over an edge, a read keeps the
/// lanes that take the edge ([`Lanes::carry_back`]). A read for which `skip` holds does not
/// count. Each live register
/// comes with its reads ([`may_read`] judges them). Also, per site, what is live at its
/// body's C.
fn lane_live_in(
    program: &Program,
    lanes: &mut Lanes,
    ends: &[End],
    skip: &dyn Fn(&Inst, Reg) -> bool,
) -> Result<(Vec<Live>, Vec<Live>), String> {
    let successors = |lanes: &mut Lanes, alive: &[Live], number: usize| -> Result<Live, String> {
        let edges = match program.blocks[number].exit {
            Exit::Jump(jump) => vec![(jump, true)],
            Exit::Branch {
                taken: claimed,
                not_taken,
            } => vec![(claimed, true), (not_taken, false)],
            Exit::End => Vec::new(),
            Exit::Indirect => return Err("live out: an indirect branch".into()),
        };
        let mut current_time = Live::new();
        for (s, claimed) in edges {
            let position_result = lanes.incoming[s]
                .iter()
                .position(|&item| item == (number, claimed))
                .expect("an edge is an incoming edge");
            for (r, reads) in &alive[s] {
                for (&location, &c) in reads {
                    let c = if location == ANYWHERE {
                        Bool::TRUE
                    } else {
                        lanes.carry_back(c, s, position_result)
                    };
                    add_read(lanes, &mut current_time, *r, location, c);
                }
            }
        }
        Ok(current_time)
    };
    let guarded: Vec<bool> = ends
        .iter()
        .map(|finish| entry_guarded(program, &lanes.guards, finish.e))
        .collect();
    // Live at the loop head P of site `k`, as E (from before the loop) and J (over its back
    // edge) see it: what X' and P' leave live, with what the walk's atoms said forgotten. (One
    // query at E runs no body: nothing its body reads is read there.)
    let head = |lanes: &mut Lanes, alive: &[Live], at_c: &[Live], number: usize| -> Live {
        let finish = &ends[number];
        let mut current_time = alive[finish.x].clone();
        if !guarded[number] {
            current_time.retain(|r, _| !finish.site.output(*r));
        }
        if finish.body.is_some() && !finish.site.opaque_query() {
            for (r, reads) in &at_c[number] {
                if guarded[number] || !finish.site.candidate(*r) {
                    for (&location, &c) in reads {
                        add_read(lanes, &mut current_time, *r, location, c);
                    }
                }
            }
        }
        for reads in current_time.values_mut() {
            for (&location, c) in reads.iter_mut() {
                if location != ANYWHERE {
                    *c = lanes.forget_walk(*c, number, &[]);
                }
            }
        }
        current_time
    };
    let mut alive: Vec<Live> = vec![Default::default(); program.blocks.len()];
    let mut at_c: Vec<Live> = vec![Default::default(); ends.len()];
    let mut modified = true;
    while modified {
        // (past an overflow the conditions are wrong and the loop need not end)
        if lanes.b.overflowed() {
            return Err(TOO_LARGE.into());
        }
        modified = false;
        for index in (0..program.blocks.len()).rev() {
            if let Some(k) = ends.iter().position(|finish| finish.e == index) {
                let mut current_time = head(lanes, &alive, &at_c, k);
                for item in ends[k].site.inputs().into_iter().chain(
                    (0..1 + u8::from(program.wave64)).map(|this_index| Reg::S(EXEC + this_index)),
                ) {
                    add_read(lanes, &mut current_time, item, index, Bool::TRUE);
                }
                if current_time != alive[index] {
                    alive[index] = current_time;
                    modified = true;
                }
                continue;
            }
            if let Some((k, span)) = ends.iter().enumerate().find_map(|(this_index, finish)| {
                finish
                    .body
                    .as_ref()
                    .filter(|this_body| this_body.blocks[index])
                    .map(|this_body| (this_index, this_body))
            }) {
                let origin = if index == span.c.0 { span.c.1 } else { 0 };
                let (destination, mut current_time) = if index == span.j.0 {
                    let mut later = head(lanes, &alive, &at_c, k);
                    let decision = ends[k]
                        .site
                        .body
                        .as_ref()
                        .map_or(0, |content| content.decision);
                    // (the commit at J reads it in J's lanes, as J's instruction would: a write
                    // of it in the body under J's guard ends it, `0fa0a1fcb90a8d21`
                    // at 0x615c)
                    let at_j = lanes.guards[index]
                        .get(span.j.1)
                        .copied()
                        .flatten()
                        .unwrap_or(Bool::TRUE);
                    add_read(lanes, &mut later, Reg::V(decision), index, at_j);
                    (span.j.1, later)
                } else {
                    (
                        program.blocks[index].insts.len(),
                        successors(lanes, &alive, index)?,
                    )
                };
                backward(
                    program,
                    lanes,
                    index,
                    origin..destination,
                    &mut current_time,
                    skip,
                );
                let into = if index == span.c.0 {
                    &mut at_c[k]
                } else {
                    &mut alive[index]
                };
                if current_time != *into {
                    *into = current_time;
                    modified = true;
                }
                continue;
            }
            if lanes.walk_of[index].is_some() {
                continue;
            }
            let mut current_time = successors(lanes, &alive, index)?;
            backward(
                program,
                lanes,
                index,
                0..program.blocks[index].insts.len(),
                &mut current_time,
                skip,
            );
            if current_time != alive[index] {
                alive[index] = current_time;
                modified = true;
            }
        }
    }
    Ok((alive, at_c))
}

/// [`lane_live_in`] over the instructions `range` of block `b`, from `now` (live after them)
/// to live before them.
fn backward(
    program: &Program,
    lanes: &mut Lanes,
    b: usize,
    span: std::ops::Range<usize>,
    current_time: &mut Live,
    skip: &dyn Fn(&Inst, Reg) -> bool,
) {
    let block = &program.blocks[b];
    for item in span.rev() {
        let inst = &block.insts[item];
        let lock_guard = lanes.guards[b][item];
        // (a select of a register into itself writes it only in the lanes that pick the other
        // operand: the others keep it, and its read of itself passes it on)
        let keeps = lanes.keeps(inst, b);
        // (an ALU instruction none of whose results is live reads nothing that matters)
        let dead = matches!(inst.fields, Fields::Valu(_) | Fields::Sop { .. })
            && !inst.writes.is_empty()
            && inst
                .writes
                .iter()
                .all(|(r, _)| !current_time.contains_key(r));
        for (r, _) in &inst.writes {
            if !current_time.contains_key(r) {
                continue;
            }
            let lock_guard = match keeps {
                Some((retained, k)) if retained == *r => {
                    let stored = lanes.not(k);
                    Some(lock_guard.map_or(stored, |g| lanes.and(g, stored)))
                }
                _ => lock_guard,
            };
            let Some(reads) = current_time.get_mut(r) else {
                continue;
            };
            match lock_guard {
                // Under a guard, only the guard's lanes have the old value ended.
                Some(g) if matches!(r, Reg::V(_)) => {
                    let ng = lanes.not(g);
                    for (&location, c) in reads.iter_mut() {
                        if location != ANYWHERE {
                            *c = lanes.and(*c, ng);
                        }
                    }
                    reads.retain(|_, c| *c != Bool::FALSE);
                }
                _ => reads.retain(|&location, _| location == ANYWHERE),
            }
            if reads.is_empty() {
                current_time.remove(r);
            }
        }
        if dead {
            continue;
        }
        // (a read of a lane of EXEC's sees what that lane's last write under the guard left)
        let anywhere = other_lanes(inst, &lanes.own)
            && !inst.name().starts_with("v_readfirstlane")
            && !inst
                .writes
                .iter()
                .any(|write| lanes.active.contains(&write.1));
        for r in reads_of(program, inst) {
            if skip(inst, r) || keeps.is_some_and(|(retained, _)| retained == r) {
                continue;
            }
            if anywhere && matches!(r, Reg::V(_)) {
                add_read(lanes, current_time, r, ANYWHERE, Bool::TRUE);
            } else {
                // (a select reads an operand only in the lanes that pick it)
                let mut this_lock_guard = lock_guard.unwrap_or(Bool::TRUE);
                if let Some(k) = lanes.pick(inst, b, r) {
                    this_lock_guard = lanes.and(this_lock_guard, k);
                }
                add_read(lanes, current_time, r, b, this_lock_guard);
            }
        }
    }
}

/// Whether one of `reads` may see a value a lane holds when it enters X: some lane can enter
/// X (`x_reach`: what holds there, with what the walk and the loops around X say forgotten)
/// and the read's block with what is left of the read's condition holding.
fn may_read(lanes: &mut Lanes, x_reach: Bool, reads: &Reads) -> bool {
    reads.iter().any(|(&location, &c)| {
        location == ANYWHERE || {
            let r = lanes.reach[location];
            lanes.b.meet(&[(x_reach, true), (r, true), (c, true)])
        }
    })
}

/// What holds in every lane entering site `k`'s X (block `x`), for [`may_read`].
fn x_reach(lanes: &mut Lanes, number: usize, x: usize) -> Bool {
    let r = lanes.reach[x];
    let around = lanes.within[x].clone();
    lanes.forget_walk(r, number, &around)
}

/// Whether a lane may reach block `e` outside EXEC (the query would then keep its outputs'
/// old values in that lane): the guard of E's first vector instruction, if no instruction
/// before it writes EXEC; otherwise taken as guarded.
fn entry_guarded(program: &Program, guards: &[Vec<Option<Bool>>], number: usize) -> bool {
    for (index, inst) in program.blocks[number].insts.iter().enumerate() {
        if inst.write(Reg::S(EXEC)).is_some() || guards[number][index].is_some() {
            return true;
        }
        if !matches!(
            inst.fields,
            Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. }
        ) {
            return false;
        }
    }
    true
}

/// The registers whose values an ALU instruction's results carry as data, which the
/// derivation of [`Kept::derive`] follows: its sources, except a compare's (its result is a lane
/// mask) and a select's condition. `None`: not an ALU instruction.
fn data_sources(instruction: &Inst) -> Option<Vec<Reg>> {
    let name = instruction.name();
    let source: &[Operand] = match &instruction.fields {
        Fields::Valu(_) if name.starts_with("v_cmp") => return Some(Vec::new()),
        Fields::Valu(valu) if name == "v_cndmask_b32" => &valu.src[..valu.src.len().min(2)],
        Fields::Valu(valu) => &valu.src,
        Fields::Sop { .. } if name.starts_with("s_cmp") || name.starts_with("s_bitcmp") => {
            return Some(Vec::new());
        }
        // (a carry in is data)
        Fields::Sop { src: source, .. } if matches!(name, "s_addc_u32" | "s_subb_u32") => {
            return Some(source.iter().flat_map(regs_of).chain([Reg::Scc]).collect());
        }
        Fields::Sop { src: source, .. } => source,
        _ => return None,
    };
    Some(source.iter().flat_map(regs_of).collect())
}

/// One step of following `tainted` forward through `block` (phis, then ALU results per
/// [`data_sources`]); whether anything was added.
fn follow(block: &Block, tainted: &mut HashSet<Value>) -> bool {
    let mut modified = false;
    for ph in &block.phis {
        if !tainted.contains(&ph.value) && ph.args.iter().any(|argument| tainted.contains(argument))
        {
            tainted.insert(ph.value);
            modified = true;
        }
    }
    for instruction in &block.insts {
        let Some(payload) = data_sources(instruction) else {
            continue;
        };
        if instruction
            .reads
            .iter()
            .any(|(r, v)| payload.contains(r) && tainted.contains(v))
        {
            for write in &instruction.writes {
                modified |= tainted.insert(write.1);
            }
        }
    }
    modified
}

/// The values the view load at `offset` writes (its descriptor's four dwords).
fn view_words(program: &Program, displacement: usize) -> Result<HashSet<Value>, String> {
    let (_, resource_view) = inst_at(program, displacement)
        .ok_or_else(|| format!("no instruction at the view load {displacement:#x}"))?;
    if resource_view.name() != "s_load_dwordx4" {
        return Err(format!(
            "the view load at {displacement:#x} is not s_load_dwordx4"
        ));
    }
    Ok(resource_view.writes.iter().map(|write| write.1).collect())
}

/// A listed load: of a structure's root, or of a field of the committed hit
/// (after X) or of the candidate (inside a body).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Listed {
    Root,
    Committed(Field),
    Candidate(Field),
}

impl Listed {
    fn field(self) -> Option<Field> {
        match self {
            Listed::Root => None,
            Listed::Committed(f) | Listed::Candidate(f) => Some(f),
        }
    }
}

/// The listed loads of a program's sites: (offset, site, what).
fn listed_loads(sites: &[Site]) -> Vec<(usize, usize, Listed)> {
    let mut output = Vec::new();
    for (index, site) in sites.iter().enumerate() {
        output.extend(site.roots.iter().map(|&root| (root, index, Listed::Root)));
        output.extend(
            site.loads
                .iter()
                .map(|&(item, this_item)| (item, index, Listed::Committed(this_item))),
        );
        if let Some(content) = &site.body {
            output.extend(
                content
                    .loads
                    .iter()
                    .map(|&(item, this_item)| (item, index, Listed::Candidate(this_item))),
            );
        }
    }
    output
}

/// The value of an integer constant operand.
fn constant(operand: &Operand) -> Option<u32> {
    match *operand {
        Operand::Const(c @ 128..=192) => Some(u32::from(c - 128)),
        Operand::Const(c @ 193..=208) => Some((192 - i32::from(c)) as u32),
        Operand::Literal(literal) => Some(literal),
        _ => None,
    }
}

/// The code a substitution keeps, for following values through it: everything outside the
/// walks, and the bodies; each walk taken as its query.
struct Kept<'a> {
    p: &'a Program,
    sites: &'a [Site],
    walks: &'a [Vec<bool>],
    ranges: &'a [Option<Range>],
    order: Vec<usize>,
}

impl Kept<'_> {
    fn inst(&self, number: usize, this_number: usize) -> bool {
        !self.walks.iter().any(|walk| walk[number])
            || self
                .ranges
                .iter()
                .flatten()
                .any(|item| item.contains(number, this_number))
    }

    fn phis(&self, number: usize) -> bool {
        !self.walks.iter().any(|walk| walk[number])
            || self.ranges.iter().flatten().any(|item| item.phis(number))
    }

    /// The kept instructions, with block and index.
    fn insts(&self) -> impl Iterator<Item = (usize, usize, &Inst)> + '_ {
        self.order.iter().flat_map(move |&this_order| {
            self.p.blocks[this_order]
                .insts
                .iter()
                .enumerate()
                .filter(move |(index, _)| self.inst(this_order, *index))
                .map(move |(index, instruction)| (this_order, index, instruction))
        })
    }

    /// The values a walk, taken as its query, passes on: each value entering E (from outside
    /// the walk) in a register the query does not write reaches every write of that register
    /// in the walk, and so does, where the site has a body, the value the body leaves in it at
    /// J (the query's loop takes it round to the next pass and to X). A candidate register is
    /// not passed on: the query writes it before each pass of the body, which reads the
    /// candidate there, and check 4 finds that nothing reads it after X. With each value, the
    /// lanes in which a value it passes on carries what `of` follows.
    fn through(&self, lanes: &mut Lanes, hash_map: &HashMap<Value, Bool>) -> Vec<(Value, Bool)> {
        let mut output = Vec::new();
        for (index, (site, w)) in self.sites.iter().zip(self.walks).enumerate() {
            let Some(e) = block_at(self.p, site.entry) else {
                continue;
            };
            let block = &self.p.blocks[e];
            for ph in &block.phis {
                if !site.meaning(ph.reg).is_none_or(Meaning::reads_entry) || site.candidate(ph.reg)
                {
                    continue;
                }
                let mut c = Bool::FALSE;
                for (this_index, (predicate, argument)) in
                    block.preds.iter().zip(&ph.args).enumerate()
                {
                    if let Some(&x) = hash_map.get(argument).filter(|_| !w[*predicate]) {
                        let definition = lanes.defs.get(argument).copied();
                        let x = lanes.carry_fwd(x, e, this_index, definition);
                        c = lanes.or(c, x);
                    }
                }
                // (round the query's loop from J: what the body's pass said is gone)
                if let Some(span) = &self.ranges[index]
                    && let Some(v) = body_value_at_j(self.p, span, ph.reg)
                    && let Some(&x) = hash_map.get(&v)
                {
                    let x = lanes.forget_walk(x, index, &[]);
                    c = lanes.or(c, x);
                }
                if c == Bool::FALSE {
                    continue;
                }
                // (the walk's own values: a body's are its code's, which is kept)
                for (this_index, wb) in self
                    .p
                    .blocks
                    .iter()
                    .enumerate()
                    .filter(|(this_index, _)| w[*this_index])
                {
                    if !self.phis(this_index) {
                        output.extend(
                            wb.phis
                                .iter()
                                .filter(|this_phis| this_phis.reg == ph.reg)
                                .map(|this_phis| (this_phis.value, c)),
                        );
                    }
                    let walk = wb
                        .insts
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !self.inst(this_index, *i));
                    output.extend(
                        walk.filter_map(|(_, i)| i.write(ph.reg))
                            .map(|item| (item, c)),
                    );
                }
            }
        }
        output
    }

    /// The lanes in which each value of the kept code derives from `seeds`,
    /// followed forward until nothing changes: through phis (over each edge, the lanes
    /// that take it), the data operands of ALU instructions ([`data_sources`]; a select's
    /// only in the lanes that pick them where its condition is known, [`Lanes::pick`]), the old value
    /// of a vector register written under a guard (in the lanes outside the guard,
    /// [`Lanes::written`]) and the walks ([`Self::through`]). Each condition errs toward
    /// "derived": it is the union of what every way to the value gives.
    fn derive(&self, lanes: &mut Lanes, seeds: &HashSet<Value>) -> HashMap<Value, Bool> {
        let mut hash_map: HashMap<Value, Bool> = seeds
            .iter()
            .map(|&random_seed| (random_seed, Bool::TRUE))
            .collect();
        let mut modified = true;
        // (past an overflow the conditions are wrong and the loop need not end: the caller
        // fails on it)
        while modified && !lanes.b.overflowed() {
            modified = false;
            for &item in &self.order {
                let block = &self.p.blocks[item];
                if self.phis(item) {
                    for ph in &block.phis {
                        let phi_result = lanes.phi(&hash_map, item, ph);
                        modified |= raise(lanes, &mut hash_map, ph.value, phi_result);
                    }
                }
                for (index, instruction) in block
                    .insts
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| self.inst(item, *index))
                {
                    let updated = match data_sources(instruction) {
                        Some(payload) => lanes.sources(&hash_map, instruction, item, &payload),
                        None => Bool::FALSE,
                    };
                    for &(this_item, inner_item) in &instruction.writes {
                        let written_result =
                            lanes.written(&hash_map, instruction, item, index, this_item, updated);
                        modified |= raise(lanes, &mut hash_map, inner_item, written_result);
                    }
                }
            }
            for (v, c) in self.through(lanes, &hash_map) {
                modified |= raise(lanes, &mut hash_map, v, c);
            }
        }
        hash_map
    }

    /// Whether `inst` (block `b`, index `i`) reads as an operand a value `of` gives (a
    /// load's old destination value is not its address; its address register may be its
    /// destination), where some lane can run it so: in the lanes `of` gives, or in any lane
    /// for an instruction that reads other lanes' registers.
    fn reads(
        &self,
        lanes: &mut Lanes,
        hash_map: &HashMap<Value, Bool>,
        number: usize,
        this_number: usize,
    ) -> bool {
        let instruction = &self.p.blocks[number].insts[this_number];
        let operands = ir::operand_reads(self.p, instruction);
        let fold_result = lanes
            .used(hash_map, instruction, number, &operands)
            .iter()
            .fold(Bool::FALSE, |u, &(_, c)| lanes.or(u, c));
        lanes.runs(number, this_number, fold_result)
    }
}

/// The value register `r` holds at a body's J where the body wrote it on the way from C
/// (the value of a write or of a phi of the body's); `None` where it holds what entered C.
/// (A block without a phi of `r` has the same value of it from each predecessor.)
fn body_value_at_j(program: &Program, span: &Range, register: Reg) -> Option<Value> {
    let (mut b, mut finish) = span.j;
    for _ in 0..program.blocks.len() {
        let origin = if b == span.c.0 { span.c.1 } else { 0 };
        if let Some(mapping) = program.blocks[b].insts[origin..finish.max(origin)]
            .iter()
            .rev()
            .find_map(|instruction| instruction.write(register))
        {
            return Some(mapping);
        }
        if !span.phis(b) {
            return None;
        }
        if let Some(ph) = program.blocks[b].phis.iter().find(|ph| ph.reg == register) {
            return Some(ph.value);
        }
        b = *program.blocks[b].preds.first()?;
        finish = program.blocks[b].insts.len();
    }
    None
}

/// The values the part of a walk outside its body writes to the registers `regs`.
fn walk_values(
    program: &Program,
    w: &[bool],
    content: Option<&Range>,
    registers: &[Reg],
) -> HashSet<Value> {
    let mut output = HashSet::default();
    let ours = |register: Reg| registers.contains(&register);
    for (index, block) in program
        .blocks
        .iter()
        .enumerate()
        .filter(|(index, _)| w[*index])
    {
        if content.is_none_or(|this_body| !this_body.phis(index)) {
            output.extend(
                block
                    .phis
                    .iter()
                    .filter(|ph| ours(ph.reg))
                    .map(|ph| ph.value),
            );
        }
        for (_, instruction) in block.insts.iter().enumerate().filter(|(this_index, _)| {
            content.is_none_or(|this_body| !this_body.contains(index, *this_index))
        }) {
            output.extend(
                instruction
                    .writes
                    .iter()
                    .filter(|write| ours(write.0))
                    .map(|write| write.1),
            );
        }
    }
    output
}

/// Whether `inst` reads one of `values` as an operand (a load's old destination value is
/// not its address; its address register may be its destination).
fn reads_any(program: &Program, instruction: &Inst, values: &HashSet<Value>) -> bool {
    let operands = ir::operand_reads(program, instruction);
    instruction
        .reads
        .iter()
        .any(|&(item, this_item)| values.contains(&this_item) && operands.contains(&item))
}

/// The checks of the structure's memory:
/// - each site's walk starts from its listed view: in the 64-bit form the node test's node
///   address, in the 32-bit form its descriptor's base, derives from the view load's words;
/// - every memory access in the code kept (outside the walks, and the bodies) whose
///   address derives from a structure view, a node pointer a walk leaves, a candidate's node
///   pointer or a loaded base is a listed load: a root load, a `global_load_dword` or
///   `s_load_dword` outside the walks whose address comes from its own site's view; a
///   committed field load, a `global_load_dword` outside the walks whose address comes from
///   the committed pointers of its site or group; a candidate field load, a
///   `global_load_dword` in its site's body whose address comes from the candidate's
///   pointers;
/// - a node pointer's value is read only by the committed-status test (the pointer itself,
///   not a value made from it), by address arithmetic, and by compares whose results only
///   choose between values (the condition of a select): what derives from it ends in
///   listed loads' addresses;
/// - a field load whose value has bits the query does not give ([`Field::unknown`]) is used
///   only by an AND with a constant, a right shift by a constant or a bit-field extract of
///   constants that drops them.
///
/// Derives: through phis and the data operands of ALU instructions (a compare's result and
/// a select's condition carry nothing), and a walk, taken as its query, passes on what
/// enters E in a register it does not give as an output.
fn memory_check(
    record: &Entry,
    program: &Program,
    lanes: &mut Lanes,
    walks: &[Vec<bool>],
    spans: &[Option<Range>],
) -> Result<(), String> {
    let sites = record.sites;
    let inside = |b: usize| walks.iter().any(|this_walk| this_walk[b]);
    let order = ir::reverse_postorder(&program.blocks);
    let retained = Kept {
        p: program,
        sites,
        walks,
        ranges: spans,
        order: order.clone(),
    };
    // The view each walk starts from.
    let mut views: Vec<HashSet<Value>> = Vec::new();
    for site in sites {
        let data_words = view_words(program, site.view_load())?;
        let mut origin = data_words.clone();
        while order
            .iter()
            .fold(false, |c, &b| follow(&program.blocks[b], &mut origin) | c)
        {}
        let (_, test) = inst_at(program, site.test).expect("checked in check_site");
        let feeds = match (&test.fields, site.bottom) {
            (Fields::Image { addr, .. }, None) => addr.iter().flat_map(regs_of).take(2).any(|r| {
                test.read(r)
                    .is_some_and(|this_test| origin.contains(&this_test))
            }),
            (Fields::Image { rsrc, .. }, Some(_)) => regs_of(rsrc).first().is_some_and(|&r| {
                test.read(r)
                    .is_some_and(|this_test| origin.contains(&this_test))
            }),
            _ => false,
        };
        if !feeds {
            return Err(format!(
                "the node test at {:#x} does not take its nodes from the view loaded at {:#x}",
                site.test,
                site.view_load()
            ));
        }
        views.push(data_words);
    }
    // The listed loads, each where and what it must be.
    let mut hash_map: HashMap<usize, (usize, Listed, usize, usize)> = HashMap::default();
    for (o, k, subject) in listed_loads(sites) {
        let (b, i) = unique_inst(program, o)
            .ok_or_else(|| format!("no single instruction at the listed load {o:#x}"))?;
        let load = &program.blocks[b].insts[i];
        // (a matrix's or corners' elements a load of several dwords, the width checked below)
        let committed = |this_field: Field| {
            load.name() == "global_load_dword"
                || this_field.extended()
                    && matches!(
                        load.name(),
                        "global_load_dwordx2" | "global_load_dwordx3" | "global_load_dwordx4"
                    )
        };
        let succeeded = match subject {
            Listed::Root => {
                !inside(b) && matches!(load.name(), "global_load_dword" | "s_load_dword")
            }
            Listed::Committed(this_committed) => !inside(b) && committed(this_committed),
            Listed::Candidate(_) => {
                spans[k].as_ref().is_some_and(|span| span.contains(b, i))
                    && load.name() == "global_load_dword"
            }
        };
        if !succeeded {
            return Err(match subject {
                Listed::Root => format!(
                    "the root load at {o:#x} is not a global_load_dword or s_load_dword outside the walk"
                ),
                Listed::Committed(_) => {
                    format!("the field load at {o:#x} is not a global_load_dword outside the walks")
                }
                Listed::Candidate(_) => format!(
                    "the candidate's field load at {o:#x} is not a global_load_dword in its body"
                ),
            });
        }
        // One VGPR, or for a matrix's or corners' elements one each, within the 12 or 9.
        let width = match subject.field() {
            Some(Field::ObjectToWorld(object_to_world)) => {
                usize::from(12u8.saturating_sub(object_to_world))
            }
            Some(Field::TriangleVertex(triangle_vertex)) => {
                usize::from(9u8.saturating_sub(triangle_vertex))
            }
            _ => 1,
        };
        if subject != Listed::Root
            && (load.writes.is_empty()
                || load.writes.len() > width
                || load.writes.iter().any(|w| !matches!(w.0, Reg::V(_))))
        {
            return Err(format!(
                "the field load at {o:#x} writes other than its field's VGPRs"
            ));
        }
        if hash_map.insert(o, (k, subject, b, i)).is_some() {
            return Err(format!("the load at {o:#x} is listed twice"));
        }
    }
    let loaded = |choice: &dyn Fn(usize, Listed) -> bool| -> HashSet<Value> {
        hash_map
            .values()
            .filter(|&&(item, subject, _, _)| choice(item, subject))
            .map(|&(_, _, b, item)| program.blocks[b].insts[item].writes[0].1)
            .collect()
    };
    // The node pointers: those the walk's part outside the body leaves in the committed
    // outputs, and in the candidate registers.
    let pointer_registers = |list: &[(u8, Meaning)], register: fn(u8) -> Reg| -> Vec<Reg> {
        list.iter()
            .filter(|this_list| this_list.1.pointer())
            .map(|this_list| register(this_list.0))
            .collect()
    };
    let committed: Vec<HashSet<Value>> = sites
        .iter()
        .enumerate()
        .map(|(index, this_site)| {
            walk_values(
                program,
                &walks[index],
                spans[index].as_ref(),
                &pointer_registers(this_site.outputs, Reg::V),
            )
        })
        .collect();
    let option: Vec<HashSet<Value>> = sites
        .iter()
        .enumerate()
        .map(|(index, this_site)| {
            let registers = this_site.body.as_ref().map_or_else(Vec::new, |b| {
                [
                    pointer_registers(b.candidates, Reg::V),
                    pointer_registers(b.scalars, Reg::S),
                ]
                .concat()
            });
            walk_values(program, &walks[index], spans[index].as_ref(), &registers)
        })
        .collect();
    let bases = loaded(&|_, subject| subject.field() == Some(Field::Base));
    // Every access through an address from the structures is listed: every one some lane
    // can run with its address so derived.
    let mut seeds: HashSet<Value> = views.iter().flatten().copied().collect();
    seeds.extend(committed.iter().flatten());
    seeds.extend(option.iter().flatten());
    seeds.extend(bases.iter());
    let tainted = retained.derive(lanes, &seeds);
    if lanes.b.overflowed() {
        return Err(TOO_LARGE.into());
    }
    let instructions: Vec<(usize, usize)> = retained.insts().map(|(b, i, _)| (b, i)).collect();
    for (b, i) in instructions {
        let inst = &program.blocks[b].insts[i];
        if !retained.reads(lanes, &tainted, b, i) {
            continue;
        }
        let memory = matches!(
            inst.fields,
            Fields::Smem { .. }
                | Fields::Flat { .. }
                | Fields::Buffer { .. }
                | Fields::Image { .. }
                | Fields::Ds { .. }
        );
        if memory && !hash_map.contains_key(&inst.machine.offset) {
            return Err(format!(
                "an unlisted access at {:#x} ({}) through an address from a structure view or a node pointer",
                inst.machine.offset,
                inst.name()
            ));
        }
        if matches!(inst.fields, Fields::Exp { .. }) {
            return Err(format!(
                "an export at {:#x} of a structure address",
                inst.machine.offset
            ));
        }
    }
    // Each listed load's address from its own site: a root from its view (followed outside
    // the walks), a field from its site's (or group's) pointers and the bases loaded through
    // them.
    let group = |number: usize| -> Vec<usize> { sites[number].members(number) };
    for (&o, &(k, subject, b, i)) in &hash_map {
        let (origin, whose) = match subject {
            Listed::Root => (views[k].clone(), "view"),
            Listed::Committed(_) => {
                let g = group(k);
                let mut hash_set: HashSet<Value> = g
                    .iter()
                    .flat_map(|&item| committed[item].iter().copied())
                    .collect();
                hash_set.extend(loaded(&|s, w| {
                    g.contains(&s) && w == Listed::Committed(Field::Base)
                }));
                (hash_set, "committed pointers")
            }
            Listed::Candidate(_) => {
                let mut origin = option[k].clone();
                origin.extend(loaded(&|s, w| {
                    s == k && w == Listed::Candidate(Field::Base)
                }));
                (origin, "candidate's pointers")
            }
        };
        let derived = if subject == Listed::Root {
            let mut origin = origin;
            while order
                .iter()
                .filter(|&&b| !inside(b))
                .fold(false, |c, &b| follow(&program.blocks[b], &mut origin) | c)
            {}
            reads_any(program, &program.blocks[b].insts[i], &origin)
        } else {
            let origin = retained.derive(lanes, &origin);
            retained.reads(lanes, &origin, b, i)
        };
        if !derived {
            return Err(match subject {
                Listed::Root => format!(
                    "the root load at {o:#x} does not take its address from its site's view"
                ),
                _ => {
                    format!("the load at {o:#x} does not take its address from its site's {whose}")
                }
            });
        }
    }
    // (what compares with constants say, only for the programs whose sites give matrix or
    // corner fields: [`Facts`])
    let known_facts = sites.iter().any(Site::extended_fields).then(Facts::default);
    pointer_uses(
        program,
        &retained,
        lanes,
        &hash_map,
        &committed,
        &option,
        &bases,
        known_facts,
    )?;
    unknown_bits(program, &retained, lanes, &hash_map)
}

/// The uses of the node pointers' values (committed and candidate) and of the bases loaded
/// through them ([`memory_check`]). What derives from them is followed by [`Kept::derive`],
/// each value with the lanes in which it does; a use counts only if
/// some lane can run it with that condition holding.
fn pointer_uses(
    program: &Program,
    retained: &Kept,
    lanes: &mut Lanes,
    hash_map: &HashMap<usize, (usize, Listed, usize, usize)>,
    committed: &[HashSet<Value>],
    option: &[HashSet<Value>],
    bases: &HashSet<Value>,
    mut known_facts: Option<Facts>,
) -> Result<(), String> {
    // Values made from a pointer; those that are not the pointer itself (a copy, or a join
    // with values not made from one); compare results that only choose. Each with its lanes.
    let mut created: HashMap<Value, Bool> = committed
        .iter()
        .chain(option)
        .flatten()
        .chain(bases)
        .map(|&item| (item, Bool::TRUE))
        .collect();
    let mut inexact: HashMap<Value, Bool> = bases.iter().map(|&base| (base, Bool::TRUE)).collect();
    let mut chooser: HashMap<Value, Bool> = HashMap::default();
    // Values that are a node pointer's kind ([`pointer_kind`]) where it is the pointer
    // itself; a compare of one that is a kind test reads it as the status test reads the
    // pointer. (As the facts, only for the programs whose sites give matrix or corner fields.)
    let mut kinds: HashMap<Value, Bool> = HashMap::default();
    let compare = |instruction: &Inst| {
        instruction.name().starts_with("v_cmp")
            || instruction.name().starts_with("s_cmp")
            || instruction.name().starts_with("s_bitcmp")
    };
    let select_condition = |instruction: &Inst, register: Reg| {
        (instruction.name() == "v_cndmask_b32" || instruction.name().starts_with("s_cselect"))
            && data_sources(instruction).is_some_and(|this_value| !this_value.contains(&register))
    };
    let union = |lanes: &mut Lanes, everything: &[(Reg, Bool)]| {
        everything
            .iter()
            .fold(Bool::FALSE, |u, &(_, c)| lanes.or(u, c))
    };
    let mut modified = true;
    while modified && !lanes.b.overflowed() {
        modified = false;
        for &b in &retained.order {
            let block = &program.blocks[b];
            if retained.phis(b) {
                for ph in &block.phis {
                    let phi_result = lanes.phi(&created, b, ph);
                    modified |= raise(lanes, &mut created, ph.value, phi_result);
                    let phi_result = lanes.phi(&inexact, b, ph);
                    modified |= raise(lanes, &mut inexact, ph.value, phi_result);
                    // (a mask joined from a chooser's lanes chooses in them)
                    let phi_result = lanes.phi(&chooser, b, ph);
                    modified |= raise(lanes, &mut chooser, ph.value, phi_result);
                    let phi_result = lanes.phi(&kinds, b, ph);
                    modified |= raise(lanes, &mut kinds, ph.value, phi_result);
                }
            }
            for (index, inst) in block
                .insts
                .iter()
                .enumerate()
                .filter(|(index, _)| retained.inst(b, *index))
            {
                // (no lane runs `inst` against what its guard's compares are known by)
                let known = known_facts.as_mut().map_or(Bool::TRUE, |this_facts| {
                    this_facts.at(program, retained, lanes, b, index)
                });
                let operands = reads_of(program, inst);
                let read = lanes.used(&created, inst, b, &operands);
                let conditions: Vec<(Reg, Bool)> = lanes
                    .used(&chooser, inst, b, &operands)
                    .into_iter()
                    .filter(|&(r, _)| select_condition(inst, r))
                    .collect();
                let chosen = union(lanes, &conditions);
                if let Some(r) = pointer_kind(inst).filter(|_| known_facts.is_some()) {
                    let everything = lanes.used(&created, inst, b, &[r]);
                    let everything = union(lanes, &everything);
                    let not_itself = lanes.used(&inexact, inst, b, &[r]);
                    let not_itself = union(lanes, &not_itself);
                    let itself = lanes.not(not_itself);
                    let updated = lanes.and(everything, itself);
                    for &(item, this_item) in &inst.writes {
                        let written_result = lanes.written(&kinds, inst, b, index, item, updated);
                        modified |= raise(lanes, &mut kinds, this_item, written_result);
                    }
                }
                // (each read a status test, or a kind test of a kind in every lane it is read)
                let mut tests = Vec::with_capacity(read.len());
                for &(r, item) in &read {
                    let test = status_test(inst, r)
                        || known_facts.is_some() && kind_test(inst, r) && {
                            let map_or_result = lanes
                                .used(&kinds, inst, b, &[r])
                                .first()
                                .map_or(Bool::FALSE, |u| u.1);
                            let another = lanes.not(map_or_result);
                            lanes.and(item, another) == Bool::FALSE
                        };
                    tests.push(test);
                }
                let (mut new_made, mut new_inexact) = (Bool::FALSE, Bool::FALSE);
                if !read.is_empty() && compare(inst) && !tests.iter().all(|&this_test| this_test) {
                    // (a compare's lane bit, where it runs)
                    let union_result = union(lanes, &read);
                    let c = match lanes.guards[b][index] {
                        Some(g) => lanes.and(g, union_result),
                        None => union_result,
                    };
                    for write in &inst.writes {
                        modified |= raise(lanes, &mut chooser, write.1, c);
                    }
                } else if tests.iter().any(|&this_test| !this_test)
                    && data_sources(inst)
                        .is_some_and(|this_value| read.iter().any(|(r, _)| this_value.contains(r)))
                    || chosen != Bool::FALSE
                {
                    // (a copy of the pointer itself is the pointer)
                    let duplicate = inst.name() == "v_mov_b32"
                        && matches!(inst.fields, Fields::Valu(ref v) if v.sdwa.is_none() && v.dpp.is_none());
                    let everything = union(lanes, &read);
                    new_made = lanes.or(everything, chosen);
                    let not_itself = if duplicate {
                        let origin = lanes.used(&inexact, inst, b, &operands);
                        union(lanes, &origin)
                    } else {
                        everything
                    };
                    new_inexact = lanes.or(not_itself, chosen);
                }
                // (a guarded write keeps the old value in the other lanes, made or not)
                let new_made = lanes.and(new_made, known);
                let new_inexact = lanes.and(new_inexact, known);
                for &(r, item) in &inst.writes {
                    let written_result = lanes.written(&created, inst, b, index, r, new_made);
                    modified |= raise(lanes, &mut created, item, written_result);
                    let written_result = lanes.written(&inexact, inst, b, index, r, new_inexact);
                    modified |= raise(lanes, &mut inexact, item, written_result);
                }
            }
        }
        for (v, c) in retained.through(lanes, &created) {
            modified |= raise(lanes, &mut created, v, c);
        }
        for (v, c) in retained.through(lanes, &inexact) {
            modified |= raise(lanes, &mut inexact, v, c);
        }
        for (v, c) in retained.through(lanes, &chooser) {
            modified |= raise(lanes, &mut chooser, v, c);
        }
        for (v, c) in retained.through(lanes, &kinds) {
            modified |= raise(lanes, &mut kinds, v, c);
        }
    }
    if lanes.b.overflowed() {
        return Err(TOO_LARGE.into());
    }
    let instructions: Vec<(usize, usize)> = retained.insts().map(|(b, i, _)| (b, i)).collect();
    let mut runs = |lanes: &mut Lanes, b: usize, number: usize, c: Bool| match known_facts.as_mut()
    {
        Some(this_facts) => this_facts.runs(program, retained, lanes, b, number, c),
        None => lanes.runs(b, number, c),
    };
    for (b, i) in instructions {
        let instruction = &program.blocks[b].insts[i];
        let operands = reads_of(program, instruction);
        let this_offset = instruction.machine.offset;
        for (r, c) in lanes.used(&chooser, instruction, b, &operands) {
            if !select_condition(instruction, r) && runs(lanes, b, i, c) {
                return Err(format!(
                    "a compare of a node pointer's value chooses other than between values: {r:?} at {this_offset:#x} ({})",
                    instruction.name()
                ));
            }
        }
        for (r, c) in lanes.used(&created, instruction, b, &operands) {
            if !runs(lanes, b, i, c) {
                continue;
            }
            let succeeded = if status_test(instruction, r) {
                let map_or_result = lanes
                    .used(&inexact, instruction, b, &[r])
                    .first()
                    .map_or(Bool::FALSE, |u| u.1);
                !lanes.runs(b, i, map_or_result)
            } else {
                compare(instruction)
                    || data_sources(instruction).is_some_and(|this_value| this_value.contains(&r))
                    || hash_map
                        .get(&this_offset)
                        .is_some_and(|&(_, subject, _, _)| subject != Listed::Root)
            };
            if !succeeded {
                return Err(format!(
                    "a node pointer's value is used other than by the status test or as a listed load's address: {r:?} at {this_offset:#x} ({})",
                    instruction.name()
                ));
            }
        }
    }
    Ok(())
}

/// What [`pointer_uses`] knows of the compares of a register with a constant that guard an
/// instruction, where it would otherwise find a use: a lane in which the register holds a
/// constant, the same one in every lane that reaches the compare by the same path, compares
/// as that constant does. (A use the guard keeps from the lanes that hold a pointer's value,
/// by a mark the program writes as a constant beside it, is no use.) Only for the programs
/// whose sites give matrix or corner fields; the others are checked as before.
#[derive(Default)]
struct Facts {
    /// Per compare result: what its lane bit is known by.
    known: HashMap<Value, Bool>,
    /// Per constant: the lanes in which each value is it, and in which it is another.
    by_constant: HashMap<u32, (HashMap<Value, Bool>, HashMap<Value, Bool>)>,
}

impl Facts {
    /// [`Lanes::runs`], with what the compares guarding instruction `i` of block `blk` are
    /// known by.
    fn runs(
        &mut self,
        program: &Program,
        retained: &Kept,
        lanes: &mut Lanes,
        block: usize,
        number: usize,
        c: Bool,
    ) -> bool {
        if !lanes.runs(block, number, c) {
            return false;
        }
        let known = self.at(program, retained, lanes, block, number);
        let mut everything = vec![(lanes.reach[block], true), (c, true), (known, true)];
        everything.extend(lanes.guards[block][number].map(|item| (item, true)));
        lanes.b.meet(&everything)
    }

    /// What the compares of instruction `i` of block `blk`'s guard and its block's reach are
    /// known by, together: true in every lane.
    fn at(
        &mut self,
        program: &Program,
        retained: &Kept,
        lanes: &mut Lanes,
        block: usize,
        number: usize,
    ) -> Bool {
        let mut atoms =
            lanes.guards[block][number].map_or_else(Vec::new, |value| lanes.b.support(value));
        atoms.extend(lanes.b.support(lanes.reach[block]));
        let mut known = Bool::TRUE;
        for atom in atoms {
            if let Atom::Lane(lane) = atom {
                let compare_result = self.compare(program, retained, lanes, lane);
                known = lanes.and(known, compare_result);
            }
        }
        known
    }

    /// What the lane bit of compare result `v` is known by: where the compare is a plain
    /// `v_cmp(x)_eq`/`_ne` (u32, i32) of a VGPR with a constant, the bit is the compare's in
    /// the lanes in which the VGPR is known to hold the constant or another.
    fn compare(
        &mut self,
        program: &Program,
        retained: &Kept,
        lanes: &mut Lanes,
        value: Value,
    ) -> Bool {
        if let Some(&f) = self.known.get(&value) {
            return f;
        }
        let compare_fact_result = self
            .compare_fact(program, retained, lanes, value)
            .unwrap_or(Bool::TRUE);
        self.known.insert(value, compare_fact_result);
        compare_fact_result
    }

    fn compare_fact(
        &mut self,
        program: &Program,
        retained: &Kept,
        lanes: &mut Lanes,
        value: Value,
    ) -> Option<Bool> {
        let block = *lanes.defs.get(&value)?;
        let instruction = program.blocks[block]
            .insts
            .iter()
            .find(|instruction| instruction.writes.iter().any(|write| write.1 == value))?;
        let Fields::Valu(valu) = &instruction.fields else {
            return None;
        };
        if valu.abs != 0
            || valu.neg != 0
            || valu.opsel != 0
            || valu.clamp
            || valu.omod != 0
            || valu.sdwa.is_some()
            || valu.dpp.is_some()
        {
            return None;
        }
        let eq = match instruction.name() {
            "v_cmp_eq_u32" | "v_cmpx_eq_u32" | "v_cmp_eq_i32" | "v_cmpx_eq_i32" => true,
            "v_cmp_ne_u32" | "v_cmpx_ne_u32" | "v_cmp_ne_i32" | "v_cmpx_ne_i32" => false,
            _ => return None,
        };
        let (k, register) = match valu.src[..] {
            [
                x,
                Operand::Vector {
                    reg: register,
                    dwords: 1,
                },
            ]
            | [
                Operand::Vector {
                    reg: register,
                    dwords: 1,
                },
                x,
            ] => (constant(&x)?, register),
            _ => return None,
        };
        let u = instruction.read(Reg::V(register))?;
        let (is, another) = self.constant(program, retained, lanes, k);
        let is = is.get(&u).copied().unwrap_or(Bool::FALSE);
        let is = lanes.at_use(is, u, block);
        let another = another.get(&u).copied().unwrap_or(Bool::FALSE);
        let another = lanes.at_use(another, u, block);
        let bit = lanes.b.var(Atom::Lane(value))?;
        let (yes, no) = if eq { (is, another) } else { (another, is) };
        // (where it is known true the bit is set, where known false it is clear)
        let nyes = lanes.not(yes);
        let or_result = lanes.or(nyes, bit);
        let nbit = lanes.not(bit);
        let nno = lanes.not(no);
        let result = lanes.or(nno, nbit);
        Some(lanes.and(or_result, result))
    }

    /// The lanes in which each value of the kept code holds constant `k`, and those in which
    /// it holds another constant: written by a plain `v_mov_b32` of a constant or copied.
    fn constant(
        &mut self,
        program: &Program,
        retained: &Kept,
        lanes: &mut Lanes,
        number: u32,
    ) -> &(HashMap<Value, Bool>, HashMap<Value, Bool>) {
        self.by_constant.entry(number).or_insert_with(|| {
            let (mut hash_map, mut another): (HashMap<Value, Bool>, HashMap<Value, Bool>) = (HashMap::default(), HashMap::default());
            let mut modified = true;
            while modified && !lanes.b.overflowed() {
                modified = false;
                for &item in &retained.order {
                    let block = &program.blocks[item];
                    if retained.phis(item) {
                        for ph in &block.phis {
                            let phi_result = lanes.phi(&hash_map, item, ph);
                            modified |= raise(lanes, &mut hash_map, ph.value, phi_result);
                            let phi_result = lanes.phi(&another, item, ph);
                            modified |= raise(lanes, &mut another, ph.value, phi_result);
                        }
                    }
                    for (index, inst) in block.insts.iter().enumerate().filter(|(index, _)| retained.inst(item, *index)) {
                        let plain = inst.name() == "v_mov_b32"
                            && matches!(inst.fields, Fields::Valu(ref v) if v.sdwa.is_none() && v.dpp.is_none() && v.abs == 0 && v.neg == 0 && !v.clamp && v.omod == 0);
                        let source = match &inst.fields {
                            Fields::Valu(valu) if plain => valu.src.first().copied(),
                            _ => None,
                        };
                        let (new_is, new_other) = match source {
                            Some(operation) if constant(&operation).is_some() => {
                                if constant(&operation) == Some(number) { (Bool::TRUE, Bool::FALSE) } else { (Bool::FALSE, Bool::TRUE) }
                            }
                            Some(Operand::Vector { reg: register, dwords: 1 }) => {
                                let x = lanes.used(&hash_map, inst, item, &[Reg::V(register)]);
                                let y = lanes.used(&another, inst, item, &[Reg::V(register)]);
                                (x.first().map_or(Bool::FALSE, |u| u.1), y.first().map_or(Bool::FALSE, |u| u.1))
                            }
                            _ => (Bool::FALSE, Bool::FALSE),
                        };
                        for &(this_item, inner_item) in &inst.writes {
                            let written_result = lanes.written(&hash_map, inst, item, index, this_item, new_is);
                            modified |= raise(lanes, &mut hash_map, inner_item, written_result);
                            let written_result = lanes.written(&another, inst, item, index, this_item, new_other);
                            modified |= raise(lanes, &mut another, inner_item, written_result);
                        }
                    }
                }
                for (v, c) in retained.through(lanes, &hash_map) {
                    modified |= raise(lanes, &mut hash_map, v, c);
                }
                for (v, c) in retained.through(lanes, &another) {
                    modified |= raise(lanes, &mut another, v, c);
                }
            }
            (hash_map, another)
        })
    }
}

/// The register `inst` takes a node pointer's kind of, the pointer's low three bits (`r & 7`,
/// a plain `v_and_b32`): a triangle's pointer has kind 0 to 3 (which of a node's triangles),
/// the query's 1 has kind 1.
fn pointer_kind(instruction: &Inst) -> Option<Reg> {
    let Fields::Valu(valu) = &instruction.fields else {
        return None;
    };
    if instruction.name() != "v_and_b32"
        || valu.abs != 0
        || valu.neg != 0
        || valu.opsel != 0
        || valu.clamp
        || valu.omod != 0
        || valu.sdwa.is_some()
        || valu.dpp.is_some()
    {
        return None;
    }
    // (inline constant 7: code 135)
    match valu.src[..] {
        [
            Operand::Const(135),
            Operand::Vector {
                reg: register,
                dwords: 1,
            },
        ]
        | [
            Operand::Vector {
                reg: register,
                dwords: 1,
            },
            Operand::Const(135),
        ] => Some(Reg::V(register)),
        _ => None,
    }
}

/// Whether `inst` reads `r` only as a kind test: a plain compare of it with a constant whose
/// result is the same for every triangle's kind, 0 to 3 ([`pointer_kind`]), so that the
/// query's pointer gives what the walk's gives.
fn kind_test(instruction: &Inst, register: Reg) -> bool {
    let Reg::V(reg) = register else { return false };
    let Fields::Valu(valu) = &instruction.fields else {
        return false;
    };
    if valu.abs != 0
        || valu.neg != 0
        || valu.opsel != 0
        || valu.clamp
        || valu.omod != 0
        || valu.sdwa.is_some()
        || valu.dpp.is_some()
    {
        return false;
    }
    let name = instruction.name();
    let Some(remainder) = name
        .strip_prefix("v_cmpx_")
        .or_else(|| name.strip_prefix("v_cmp_"))
    else {
        return false;
    };
    let Some((operation, ty)) = remainder.split_once('_') else {
        return false;
    };
    if !matches!(ty, "u32" | "i32") {
        return false;
    }
    let vector = Operand::Vector { reg, dwords: 1 };
    let (left, right) = match valu.src[..] {
        [x, y] if x == vector && y != vector => (None, constant(&y)),
        [x, y] if y == vector && x != vector => (constant(&x), None),
        _ => return false,
    };
    let Some(k) = left.or(right) else {
        return false;
    };
    // (both operands as the compare takes them, the kind in its place)
    let result = |number: u32| {
        let (x, y) = if left.is_none() {
            (number, k)
        } else {
            (k, number)
        };
        let (sx, sy) = (x as i32, y as i32);
        match (operation, ty) {
            ("eq", _) => x == y,
            ("ne", _) => x != y,
            ("lt", "u32") => x < y,
            ("le", "u32") => x <= y,
            ("gt", "u32") => x > y,
            ("ge", "u32") => x >= y,
            ("lt", _) => sx < sy,
            ("le", _) => sx <= sy,
            ("gt", _) => sx > sy,
            ("ge", _) => sx >= sy,
            _ => return None,
        }
        .into()
    };
    let first: Option<bool> = result(0);
    first.is_some() && (1..4).all(|index| result(index) == first)
}

/// [`memory_check`]'s last item: no use of a field load keeps bits the query does not give.
///
/// The loaded value is followed as it is, with the lanes in which each value holds it (the
/// load's own value where the load runs): into phis and, in the lanes outside its guard,
/// through a vector write under a guard (the old value kept), and through the walks
/// ([`Kept::through`]); not through any instruction that computes from it, each of which is
/// a use. A use counts where some lane can run it with the value there. A use that drops the
/// unknown bits ends there; a right shift of it by a constant keeps those it shifts down, an
/// integer add or subtract of it ([`low_bits`]) has unknown bits from the lowest of them up,
/// and the result of either is followed in turn as the load's is.
fn unknown_bits(
    program: &Program,
    retained: &Kept,
    lanes: &mut Lanes,
    hash_map: &HashMap<usize, (usize, Listed, usize, usize)>,
) -> Result<(), String> {
    // (a body the query does not run, kept by a site for the other checks, gives no field)
    let ran = |number: usize, what: Listed| {
        !matches!(what, Listed::Candidate(_)) || !retained.sites[number].opaque_query()
    };
    let mut loads: Vec<(usize, Listed, usize, usize)> = hash_map
        .iter()
        .filter(|(_, l)| ran(l.0, l.1))
        .map(|(&o, &(_, subject, second, i))| (o, subject, second, i))
        .collect();
    loads.sort_unstable_by_key(|this_load| this_load.0);
    let instructions: Vec<(usize, usize)> =
        retained.insts().map(|(second, i, _)| (second, i)).collect();
    // (a load's value, or a right shift of it by a constant or an integer add or subtract of
    // it ([`low_bits`]), whose result is followed in turn with the bits it keeps of those the
    // query does not give: each with the field's load)
    let mut workload: Vec<(usize, Field, usize, usize, u32)> = Vec::new();
    for (o, subject, second, i) in loads {
        let Some(field) = subject.field() else {
            continue;
        };
        if field.unknown() != 0 {
            workload.push((o, field, second, i, field.unknown()));
        }
    }
    let mut visited: HashSet<(usize, usize, u32)> = HashSet::default();
    while let Some((o, field, second, i, unknown)) = workload.pop() {
        if !visited.insert((second, i, unknown)) {
            continue;
        }
        // (the load's own value holds the field where it runs; elsewhere its old value)
        let mut holds: HashMap<Value, Bool> = HashMap::default();
        let mut modified = true;
        while modified && !lanes.b.overflowed() {
            modified = false;
            for &blk in &retained.order {
                let block = &program.blocks[blk];
                if retained.phis(blk) {
                    for ph in &block.phis {
                        let phi_result = lanes.phi(&holds, blk, ph);
                        modified |= raise(lanes, &mut holds, ph.value, phi_result);
                    }
                }
                for (index, inst) in block
                    .insts
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| retained.inst(blk, *index))
                {
                    let updated = if (blk, index) == (second, i) {
                        Bool::TRUE
                    } else {
                        Bool::FALSE
                    };
                    for &(item, this_item) in &inst.writes {
                        let written_result = lanes.written(&holds, inst, blk, index, item, updated);
                        modified |= raise(lanes, &mut holds, this_item, written_result);
                    }
                }
            }
            for (v, c) in retained.through(lanes, &holds) {
                modified |= raise(lanes, &mut holds, v, c);
            }
        }
        if lanes.b.overflowed() {
            return Err(TOO_LARGE.into());
        }
        for &(blk, location) in &instructions {
            let inst = &program.blocks[blk].insts[location];
            let operands = reads_of(program, inst);
            let mut read = Vec::new();
            for (r, c) in lanes.used(&holds, inst, blk, &operands) {
                if lanes.runs(blk, location, c) {
                    read.push(r);
                }
            }
            for item in read {
                let Fields::Valu(valu) = &inst.fields else {
                    return Err(format!(
                        "the field load at {o:#x} ({field:?}) is read at {:#x} other than by an ALU instruction",
                        inst.machine.offset
                    ));
                };
                let current = |operand: &Operand| regs_of(operand).first() == Some(&item);
                let plain = valu.abs == 0
                    && valu.neg == 0
                    && valu.opsel == 0
                    && valu.sdwa.is_none()
                    && valu.dpp.is_none();
                let callback = |number: usize| valu.src.get(number).and_then(constant);
                let drops = plain
                    && match (inst.name(), &valu.src[..]) {
                        ("v_and_b32", [a, c]) if current(a) => {
                            constant(c).is_some_and(|this_value| this_value & unknown == 0)
                        }
                        ("v_and_b32", [c, a]) if current(a) => {
                            constant(c).is_some_and(|this_value| this_value & unknown == 0)
                        }
                        ("v_lshrrev_b32", [_, a]) if current(a) => {
                            callback(0).is_some_and(|this_value| {
                                this_value < 32 && unknown >> this_value == 0
                            })
                        }
                        ("v_bfe_u32", [a, _, _]) if current(a) => {
                            match (callback(1), callback(2)) {
                                (Some(off), Some(width)) if off < 32 && width < 32 => {
                                    (unknown >> off) & ((1u32 << width) - 1) == 0
                                }
                                _ => false,
                            }
                        }
                        _ => false,
                    };
                if drops {
                    continue;
                }
                // (a right shift that keeps some of them: its result's uses must drop those)
                let shifted = match (inst.name(), &valu.src[..]) {
                    ("v_lshrrev_b32", [_, a]) if plain && current(a) && inst.writes.len() == 1 => {
                        callback(0)
                            .filter(|&this_item| (1..32).contains(&this_item))
                            .map(|this_item| unknown >> this_item)
                    }
                    _ => None,
                };
                // (an add or subtract: its result's unknown bits from the lowest of them up)
                let added = low_bits(inst, valu, unknown).filter(|_| valu.src.iter().any(current));
                if let Some(remainder) = shifted.or(added) {
                    workload.push((o, field, blk, location, remainder));
                    continue;
                }
                return Err(format!(
                    "the field load at {o:#x} ({field:?}): its use at {:#x} ({}) may keep bits the query does not give",
                    inst.machine.offset,
                    inst.name()
                ));
            }
        }
    }
    Ok(())
}

/// The unknown bits of the result of `inst` where an operand has the unknown bits `unknown`:
/// for a plain 32-bit integer add or subtract (no clamp: it wraps), whose result's bit k
/// comes from the operands' bits 0 to k only, every bit from the lowest of them up.
/// `None`: the instruction is not one of them.
fn low_bits(inst: &Inst, valu: &Valu, unknown: u32) -> Option<u32> {
    let plain = valu.abs == 0 && valu.neg == 0 && valu.opsel == 0 && !valu.clamp && valu.omod == 0;
    let plain = plain && valu.sdwa.is_none() && valu.dpp.is_none() && valu.src.len() == 2;
    (plain
        && matches!(
            inst.name(),
            "v_add_nc_u32" | "v_sub_nc_u32" | "v_subrev_nc_u32"
        )
        && unknown != 0)
        .then(|| !((1u32 << unknown.trailing_zeros()) - 1))
}

/// `p` with the substitution [`plan`] verified on it, in SSA form anew.
pub(crate) fn apply(chosen_plan: &Plan, program: &Program) -> Result<Program, ShaderError> {
    ir::rebuilt(program, |blocks| {
        edit(chosen_plan, blocks, program.wave64, program.vgprs)
    })
}

/// [`apply`] on the blocks without phis (registers named, values renamed afterwards).
fn edit(
    chosen_plan: &Plan,
    blocks: &mut Vec<Block>,
    wave64: bool,
    vgprs: u16,
) -> Result<(), &'static str> {
    let find = |blocks: &[Block], displacement: usize| {
        blocks.iter().position(|block| block.offset == displacement)
    };
    for planned in &chosen_plan.sites {
        let site = planned.site;
        let ok_or_result = find(blocks, site.entry).ok_or("E")?;
        let x = find(blocks, site.exit).ok_or("X")?;
        if let Some(span) = planned.body.as_ref().filter(|_| !site.opaque_query()) {
            for &root in site.roots {
                replace_load(blocks, root, Source::Const(1), wave64, vgprs)?;
            }
            body_loop(planned, span, blocks, wave64, vgprs)?;
        } else {
            let synthetic_result = planned.synthetic(Kind::Query);
            // (one query at E lists field loads only where it gives extended fields)
            for &(item, field) in site.loads {
                replace_load(
                    blocks,
                    item,
                    field_source(field, planned.fields),
                    wave64,
                    vgprs,
                )?;
            }
            blocks[ok_or_result].insts = vec![synthetic_result.inst(site.entry, wave64)];
            blocks[ok_or_result].exit = Exit::Jump(x);
            for &root in site.roots {
                replace_load(blocks, root, Source::Const(1), wave64, vgprs)?;
            }
        }
    }
    // (a program whose spares are only extended fields' blocks sets them too)
    if let Some(planned) = chosen_plan
        .sites
        .iter()
        .find(|this_site| this_site.body.is_some() || this_site.site.extended_fields())
    {
        init(planned, chosen_plan.spares, blocks, wave64);
    }
    drop_unreachable(blocks);
    Ok(())
}

/// The program's spare registers, `n` from the shared ones, 0 at its start.
fn init(planned: &Planned, number: u8, blocks: &mut [Block], wave64: bool) {
    let synthetic = Synthetic {
        kind: Kind::Init,
        site: planned.ordinal,
        spare: planned.spare,
        fields: number,
    };
    let begin = blocks[0].offset;
    blocks[0].insts.insert(0, synthetic.inst(begin, wave64));
}

/// What a listed load becomes.
#[derive(Clone, Copy)]
enum Source {
    Const(u8),
    Reg(u8),
}

/// What a listed load of `field` becomes, the query's field registers from `fields`.
fn field_source(field: Field, fields: u8) -> Source {
    field
        .slot()
        .map_or(Source::Const(field.constant()), |value| {
            Source::Reg(fields + value)
        })
}

/// The listed load at `offset` (in every block holding it) replaced by a copy of `from`
/// into its destination: `v_mov_b32` or `s_mov_b32`; a load of several dwords by one copy a
/// dword, of `from` and the registers after it.
fn replace_load(
    blocks: &mut [Block],
    displacement: usize,
    source: Source,
    wave64: bool,
    vgprs: u16,
) -> Result<(), &'static str> {
    let mut located = false;
    for block in blocks.iter_mut() {
        let mut i = 0;
        while i < block.insts.len() {
            if block.insts[i].machine.offset != displacement {
                i += 1;
                continue;
            }
            located = true;
            let writes: Vec<Reg> = block.insts[i].writes.iter().map(|write| write.0).collect();
            if writes.is_empty() {
                return Err("listed load destination");
            }
            let mut copies = Vec::with_capacity(writes.len());
            for (index, target) in writes.into_iter().enumerate() {
                let src = match source {
                    // (inline constants 0 to 64 are codes 128 to 192)
                    Source::Const(k) if k <= 64 => 128 + u32::from(k),
                    Source::Reg(register) if usize::from(register) + index < 256 => {
                        256 + u32::from(register) + index as u32
                    }
                    _ => return Err("listed load replacement"),
                };
                let machine = match (target, source) {
                    // v_mov_b32 v<dst>, src
                    (Reg::V(target), _) => Instruction {
                        offset: displacement,
                        encoding: Encoding::Vop1,
                        opcode: 1,
                        words: vec![0x7E00_0000 | u32::from(target) << 17 | 1 << 9 | src],
                    },
                    // s_mov_b32 s<dst>, constant
                    (Reg::S(target), Source::Const(_)) if target < 106 => Instruction {
                        offset: displacement,
                        encoding: Encoding::Sop1,
                        opcode: 3,
                        words: vec![0xBE80_0000 | u32::from(target) << 16 | 3 << 8 | src],
                    },
                    _ => return Err("listed load destination"),
                };
                copies.push(
                    ir::inst_of(machine, wave64, vgprs)
                        .map_err(|_| "listed load replacement")?
                        .ok_or("listed load replacement")?,
                );
            }
            let copy_count = copies.len();
            block.insts.splice(i..=i, copies);
            i += copy_count;
        }
    }
    if located { Ok(()) } else { Err("listed load") }
}

/// An instruction we encode, checked to decode as `name`.
fn encoded(
    data_words: Vec<u32>,
    encoding: Encoding,
    opcode: u16,
    name: &str,
    displacement: usize,
    wave64: bool,
    vgprs: u16,
) -> Result<Inst, &'static str> {
    let machine = Instruction {
        offset: displacement,
        encoding,
        opcode,
        words: data_words,
    };
    let instruction = ir::inst_of(machine, wave64, vgprs)
        .map_err(|_| "an instruction the substitution encodes")?
        .ok_or("an instruction the substitution encodes")?;
    if instruction.name() != name {
        return Err("an instruction the substitution encodes decodes otherwise");
    }
    Ok(instruction)
}

/// The substitution of a site with a candidate body: E traces the ray and goes to
/// the loop head P; P steps the query and, where it has a candidate, goes to P' (the
/// candidate's registers) and the body from C; the body goes from J to the commit and back
/// to P; where the query is done, P goes to X' (the committed hit's registers) and X. The
/// listed field loads become copies of the field registers.
fn body_loop(
    planned: &Planned,
    span: &Range,
    blocks: &mut Vec<Block>,
    wave64: bool,
    vgprs: u16,
) -> Result<(), &'static str> {
    let site = planned.site;
    let content = site.body.as_ref().ok_or("body")?;
    let (e, x) = (planned.e, planned.x);
    let synthetic_result = planned.synthetic(Kind::Candidate);
    for &(item, field) in site.loads {
        replace_load(
            blocks,
            item,
            field_source(field, planned.fields),
            wave64,
            vgprs,
        )?;
    }
    for &(item, field) in content.loads {
        replace_load(
            blocks,
            item,
            field_source(field, synthetic_result.spare + CANDIDATE_FIELDS),
            wave64,
            vgprs,
        )?;
    }
    let block_count = blocks.len();
    let (head, cand, commit, output) = (
        block_count,
        block_count + 1,
        block_count + 2,
        block_count + 3,
    );
    let block = |displacement: usize, instructions: Vec<Inst>, exit: Exit| Block {
        offset: displacement,
        preds: Vec::new(),
        phis: Vec::new(),
        insts: instructions,
        exit,
    };
    // The body from C to J.
    let (c, j) = (span.c, span.j);
    let into = if c.1 == 0 {
        c.0
    } else {
        let finish = if c.0 == j.0 {
            j.1
        } else {
            blocks[c.0].insts.len()
        };
        let tail = blocks[c.0].insts[c.1..finish].to_vec();
        let exit = if c.0 == j.0 {
            Exit::Jump(commit)
        } else {
            blocks[c.0].exit
        };
        blocks.push(block(content.c, tail, exit));
        block_count + 4
    };
    if c.1 == 0 || c.0 != j.0 {
        blocks[j.0].insts.truncate(j.1);
        blocks[j.0].exit = Exit::Jump(commit);
    }
    // E, P, P', the commit and X'; where the walk never writes VCC, K keeps it from E to X'
    // (s_mov_b32 / s_mov_b64 s<K>, vcc at E, and back at X').
    let (operation, name) = if wave64 {
        (4, "s_mov_b64")
    } else {
        (3, "s_mov_b32")
    };
    let vcc = u32::from(VCC);
    let mov = |target: u32, source: u32, displacement: usize| {
        encoded(
            vec![0xBE80_0000 | target << 16 | operation << 8 | source],
            Encoding::Sop1,
            operation as u16,
            name,
            displacement,
            wave64,
            vgprs,
        )
    };
    let (save, restore) = match planned.vcc {
        Some(this_vcc) => (
            vec![mov(u32::from(this_vcc), vcc, site.entry)?],
            vec![mov(vcc, u32::from(this_vcc), site.exit)?],
        ),
        None => (Vec::new(), Vec::new()),
    };
    blocks[e].insts = vec![planned.synthetic(Kind::Trace).inst(site.entry, wave64)];
    blocks[e].insts.extend(save);
    blocks[e].exit = Exit::Jump(head);
    let flag = u32::from(planned.synthetic(Kind::Proceed).spare + PROCEED);
    // v_cmp_ne_u32_e32 vcc, 0, v<flag>; s_cbranch_vccz (to X')
    let test = encoded(
        vec![0x7C00_0000 | 0xC5 << 17 | flag << 9 | 128],
        Encoding::Vopc,
        0xC5,
        "v_cmp_ne_u32",
        site.entry,
        wave64,
        vgprs,
    )?;
    let branch = encoded(
        vec![0xBF80_0000 | 6 << 16],
        Encoding::Sopp,
        6,
        "s_cbranch_vccz",
        site.entry,
        wave64,
        vgprs,
    )?;
    let proceed = planned.synthetic(Kind::Proceed).inst(site.entry, wave64);
    let commit = planned.synthetic(Kind::Commit).inst(content.j, wave64);
    let mut added = vec![
        block(
            site.entry,
            vec![proceed, test, branch],
            Exit::Branch {
                taken: output,
                not_taken: cand,
            },
        ),
        block(
            content.c,
            vec![synthetic_result.inst(content.c, wave64)],
            Exit::Jump(into),
        ),
        block(content.j, vec![commit], Exit::Jump(head)),
        block(
            site.exit,
            [
                vec![planned.synthetic(Kind::Committed).inst(site.exit, wave64)],
                restore,
            ]
            .concat(),
            Exit::Jump(x),
        ),
    ];
    if let Some(registers) = planned.waterfall {
        // Once per instance: P' narrows EXEC to the lanes with a candidate (EXEC saved); W
        // takes the first lane's candidate instance (its index, a candidate field) and the
        // lanes at it into the body; after the commit the lanes left go round again; then
        // EXEC is put back and the loop goes on at P. The console's waterfall form.
        if wave64 {
            return Err("a waterfall body in a wave64 program");
        }
        let [stored, left, first, lanes] = registers.map(u32::from);
        let lookup_key = u32::from(synthetic_result.spare + CANDIDATE_FIELDS)
            + u32::from(Field::InstanceIndex.slot().ok_or("key")?);
        let exec = 126u32;
        let location = |data_words: Vec<u32>,
                        encoding: Encoding,
                        opcode: u16,
                        name: &str,
                        displacement: usize| {
            encoded(
                data_words,
                encoding,
                opcode,
                name,
                displacement,
                wave64,
                vgprs,
            )
        };
        let (wf, back) = (
            block_count + 4 + usize::from(c.1 != 0),
            block_count + 5 + usize::from(c.1 != 0),
        );
        // s_mov_b32 s<saved>, exec_lo; v_cmpx_ne_u32 exec_lo, 0, v<flag>
        added[1].insts.push(location(
            vec![0xBE80_0300 | stored << 16 | exec],
            Encoding::Sop1,
            3,
            "s_mov_b32",
            content.c,
        )?);
        added[1].insts.push(location(
            vec![0x7C00_0000 | 0xD5 << 17 | flag << 9 | 128],
            Encoding::Vopc,
            0xD5,
            "v_cmpx_ne_u32",
            content.c,
        )?);
        added[1].exit = Exit::Jump(wf);
        // v_readfirstlane_b32 s<first>, v<key>; v_cmp_eq_u32 s<lanes>, s<first>, v<key>;
        // s_and_saveexec_b32 s<left>, s<lanes>
        let w_instructions = vec![
            location(
                vec![0x7E00_0400 | first << 17 | (256 + lookup_key)],
                Encoding::Vop1,
                2,
                "v_readfirstlane_b32",
                content.c,
            )?,
            location(
                vec![0xD4C2_0000 | lanes, first | (256 + lookup_key) << 9],
                Encoding::Vop3,
                0xC2,
                "v_cmp_eq_u32",
                content.c,
            )?,
            location(
                vec![0xBE80_3C00 | left << 16 | lanes],
                Encoding::Sop1,
                0x3C,
                "s_and_saveexec_b32",
                content.c,
            )?,
        ];
        // after the commit: s_andn2_b32 exec_lo, s<left>, exec_lo; s_cbranch_execnz (to W)
        added[2].insts.push(location(
            vec![0x8000_0000 | 0x14 << 23 | exec << 16 | exec << 8 | left],
            Encoding::Sop2,
            0x14,
            "s_andn2_b32",
            content.j,
        )?);
        added[2].insts.push(location(
            vec![0xBF89_0000],
            Encoding::Sopp,
            9,
            "s_cbranch_execnz",
            content.j,
        )?);
        added[2].exit = Exit::Branch {
            taken: wf,
            not_taken: back,
        };
        // s_mov_b32 exec_lo, s<saved>
        let b_instructions = vec![location(
            vec![0xBEFE_0300 | stored],
            Encoding::Sop1,
            3,
            "s_mov_b32",
            content.j,
        )?];
        let tail: Vec<Block> = blocks.drain(block_count..).collect();
        blocks.append(&mut added);
        blocks.extend(tail);
        blocks.push(block(content.c, w_instructions, Exit::Jump(into)));
        blocks.push(block(content.j, b_instructions, Exit::Jump(head)));
        debug_assert_eq!(blocks.len(), back + 1);
        return Ok(());
    }
    // (C's tail, if C was inside its block, after them)
    let tail: Vec<Block> = blocks.drain(block_count..).collect();
    blocks.append(&mut added);
    blocks.extend(tail);
    Ok(())
}

/// Removes the blocks no longer reached from the entry, keeping the others in order.
fn drop_unreachable(blocks: &mut Vec<Block>) {
    let mut visited = vec![false; blocks.len()];
    let mut workload = vec![0];
    visited[0] = true;
    while let Some(b) = workload.pop() {
        for item in blocks[b].exit.successors() {
            if !visited[item] {
                visited[item] = true;
                workload.push(item);
            }
        }
    }
    let mut updated = vec![usize::MAX; blocks.len()];
    let mut n = 0;
    for (index, &s) in visited.iter().enumerate() {
        if s {
            updated[index] = n;
            n += 1;
        }
    }
    let previous = mem::take(blocks);
    for (index, mut block) in previous.into_iter().enumerate() {
        if !visited[index] {
            continue;
        }
        block.exit = match block.exit {
            Exit::Jump(jump) => Exit::Jump(updated[jump]),
            Exit::Branch {
                taken: claimed,
                not_taken,
            } => Exit::Branch {
                taken: updated[claimed],
                not_taken: updated[not_taken],
            },
            another => another,
        };
        blocks.push(block);
    }
}

/// Passes a loop the entry lists may take ([`unrolled`]).
const UNROLLED_PASSES: usize = 16;

/// `p` with each loop the entry lists ([`Entry::unrolled`]) taken pass by pass; `None` where it
/// lists none. A listed loop ([`loop_passes`]) is copied once per pass, each copy's latch going
/// on to the next copy's head and the last copy's out; in each copy, an `s_cselect_b32` whose
/// SCC that pass knows becomes an `s_mov_b32` of the operand it picks, and a branch on such an
/// SCC a jump. The same program: each pass runs as before, the choices it makes on scalars
/// the program fixes made already; the checks then follow each pass's values apart (a
/// select on an `s_cselect_b32` of EXEC reads its operands only in the lanes that pick them,
/// [`Lanes::pick`]).
fn unrolled(record: &Entry, program: &Program) -> Result<Option<Program>, String> {
    if record.unrolled.is_empty() {
        return Ok(None);
    }
    let mut this_program = program.clone();
    for &head in record.unrolled {
        let location = |reason: &str| format!("the loop at {head:#x}: {reason}");
        let passes = loop_passes(&this_program, head).map_err(location)?;
        let (wave64, vgprs) = (this_program.wave64, this_program.vgprs);
        this_program = ir::rebuilt(&this_program, |blocks| {
            unroll_edit(&passes, blocks, wave64, vgprs)
        })
        .map_err(|error| location(&error.to_string()))?;
    }
    Ok(Some(this_program))
}

/// A loop to take pass by pass ([`unrolled`]).
#[derive(Debug)]
struct Passes {
    /// Its blocks, the head first.
    blocks: Vec<usize>,
    latch: usize,
    /// The block the latch leaves to.
    out: usize,
    /// Per pass: per (block, instruction) of an `s_cselect_b32` or a block's closing branch on
    /// SCC whose SCC the pass knows, its value.
    known: Vec<HashMap<(usize, usize), bool>>,
}

/// The loop of `p` whose head is the block at `offset`, with what each of its passes knows: a
/// loop with one back edge, from its latch, the only block that leaves the loop (one way to
/// the head, the other out, on SCC), entered only at its head, and whose pass count the
/// program fixes. Each phi of an SGPR at the head that comes in from before the loop with one
/// constant starts known; each pass knows the scalars made of known ones and constants
/// ([`scalar_value`]), the next pass's phis by what comes over the back edge. The latch's SCC
/// must be known in every pass, and say "out" within [`UNROLLED_PASSES`].
fn loop_passes(p: &Program, displacement: usize) -> Result<Passes, &'static str> {
    let block_count = p.blocks.len();
    let heads: Vec<usize> = (0..block_count)
        .filter(|&this_index| p.blocks[this_index].offset == displacement)
        .collect();
    let [h] = heads[..] else {
        return Err("no one block at the head");
    };
    let order = ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; block_count];
    for (this_index, &b) in order.iter().enumerate() {
        index[b] = this_index;
    }
    let latches: Vec<usize> = p.blocks[h]
        .preds
        .iter()
        .copied()
        .filter(|&predicate| index[predicate] != usize::MAX && index[predicate] >= index[h])
        .collect();
    let [l] = latches[..] else {
        return Err("not one back edge");
    };
    let mut inside = vec![false; block_count];
    inside[h] = true;
    let mut workload = vec![l];
    while let Some(x) = workload.pop() {
        if !mem::replace(&mut inside[x], true) {
            workload.extend(p.blocks[x].preds.iter().copied());
        }
    }
    let blocks: Vec<usize> = iter::once(h)
        .chain((0..block_count).filter(|&this_index| inside[this_index] && this_index != h))
        .collect();
    let mut none = None;
    for &this_block in &blocks {
        if this_block != h
            && p.blocks[this_block]
                .preds
                .iter()
                .any(|&predicate| !inside[predicate])
        {
            return Err("entered other than at its head");
        }
        for item in p.blocks[this_block]
            .exit
            .successors()
            .into_iter()
            .filter(|&item| !inside[item])
        {
            if this_block != l || none.replace(item).is_some() {
                return Err("left other than from its latch");
            }
        }
    }
    let output = none.ok_or("never left")?;
    let Exit::Branch { taken: claimed, .. } = p.blocks[l].exit else {
        return Err("the latch does not branch");
    };
    let branch = p.blocks[l]
        .insts
        .last()
        .ok_or("the latch does not branch")?;
    // (the SCC that goes round again)
    let again = match branch.name() {
        "s_cbranch_scc1" => claimed == h,
        "s_cbranch_scc0" => claimed != h,
        _ => return Err("the latch does not branch on SCC"),
    };
    let mut definitions: HashMap<Value, (usize, usize)> = HashMap::default();
    for (this_index, block) in p.blocks.iter().enumerate() {
        for (i, instruction) in block.insts.iter().enumerate() {
            for &(_, item) in &instruction.writes {
                definitions.insert(item, (this_index, i));
            }
        }
    }
    let back = p.blocks[h]
        .preds
        .iter()
        .position(|&predicate| predicate == l)
        .ok_or("the back edge")?;
    let phis: Vec<&Phi> = p.blocks[h]
        .phis
        .iter()
        .filter(|ph| matches!(ph.reg, Reg::S(_)))
        .collect();
    let mut environment: HashMap<Value, u32> = HashMap::default();
    for ph in &phis {
        let origin: Vec<Option<u32>> = ph
            .args
            .iter()
            .enumerate()
            .filter(|&(this_index, _)| this_index != back)
            .map(|(_, &argument)| scalar_value(p, &definitions, argument, &HashMap::default(), 64))
            .collect();
        if let Some(&Some(c)) = origin.first()
            && origin.iter().all(|&this_origin| this_origin == Some(c))
        {
            environment.insert(ph.value, c);
        }
    }
    let mut known = Vec::new();
    for _ in 0..UNROLLED_PASSES {
        let mut current_time = HashMap::default();
        for &b in &blocks {
            let instructions = &p.blocks[b].insts;
            for (this_index, inst) in instructions.iter().enumerate() {
                let decides = inst.name() == "s_cselect_b32"
                    || this_index + 1 == instructions.len()
                        && matches!(inst.name(), "s_cbranch_scc0" | "s_cbranch_scc1")
                        && matches!(p.blocks[b].exit, Exit::Branch { .. });
                if let Some(scc) = inst
                    .read(Reg::Scc)
                    .filter(|_| decides)
                    .and_then(|instruction| {
                        scalar_value(p, &definitions, instruction, &environment, 64)
                    })
                {
                    current_time.insert((b, this_index), scc != 0);
                }
            }
        }
        let scc = *current_time
            .get(&(l, p.blocks[l].insts.len() - 1))
            .ok_or("the latch's SCC is not known in every pass")?;
        known.push(current_time);
        if scc != again {
            return Ok(Passes {
                blocks,
                latch: l,
                out: output,
                known,
            });
        }
        environment = phis
            .iter()
            .filter_map(|ph| {
                scalar_value(p, &definitions, ph.args[back], &environment, 64)
                    .map(|item| (ph.value, item))
            })
            .collect();
    }
    Err("more passes than are taken apart")
}

/// The value of scalar value `v` (SCC as 0 or 1) where it is fixed: made by scalar ALU
/// instructions (moves, adds, shifts, bitwise operations, selects, compares) of constants and
/// of the values `env` knows, followed back `depth` steps at most.
fn scalar_value(
    program: &Program,
    definitions: &HashMap<Value, (usize, usize)>,
    value: Value,
    environment: &HashMap<Value, u32>,
    depth: u32,
) -> Option<u32> {
    if let Some(&c) = environment.get(&value) {
        return Some(c);
    }
    let &(get_result, result) = definitions.get(&value).filter(|_| depth > 0)?;
    let instruction = &program.blocks[get_result].insts[result];
    let Fields::Sop { src: source, .. } = &instruction.fields else {
        return None;
    };
    let argument = |number: usize| -> Option<u32> {
        match *source.get(number)? {
            Operand::Scalar { code, dwords: 1 } => scalar_value(
                program,
                definitions,
                instruction.read(Reg::S(code))?,
                environment,
                depth - 1,
            ),
            ref operation => constant(operation),
        }
    };
    let name = instruction.name();
    if instruction.write(Reg::Scc) == Some(value) {
        let (first, c) = (argument(0)?, argument(1)?);
        let (x, y) = (first as i32, c as i32);
        let r = match name {
            "s_cmp_eq_u32" | "s_cmp_eq_i32" => first == c,
            "s_cmp_lg_u32" | "s_cmp_lg_i32" => first != c,
            "s_cmp_lt_u32" => first < c,
            "s_cmp_le_u32" => first <= c,
            "s_cmp_gt_u32" => first > c,
            "s_cmp_ge_u32" => first >= c,
            "s_cmp_lt_i32" => x < y,
            "s_cmp_le_i32" => x <= y,
            "s_cmp_gt_i32" => x > y,
            "s_cmp_ge_i32" => x >= y,
            _ => return None,
        };
        return Some(u32::from(r));
    }
    let argument_result = argument(0)?;
    Some(match name {
        "s_mov_b32" => argument_result,
        "s_add_i32" | "s_add_u32" => argument_result.wrapping_add(argument(1)?),
        "s_sub_i32" | "s_sub_u32" => argument_result.wrapping_sub(argument(1)?),
        "s_mul_i32" => argument_result.wrapping_mul(argument(1)?),
        "s_lshl_b32" => argument_result << (argument(1)? & 31),
        "s_lshr_b32" => argument_result >> (argument(1)? & 31),
        "s_ashr_i32" => ((argument_result as i32) >> (argument(1)? & 31)) as u32,
        "s_and_b32" => argument_result & argument(1)?,
        "s_or_b32" => argument_result | argument(1)?,
        "s_xor_b32" => argument_result ^ argument(1)?,
        "s_cselect_b32" => {
            let scc = scalar_value(
                program,
                definitions,
                instruction.read(Reg::Scc)?,
                environment,
                depth - 1,
            )?;
            if scc != 0 {
                argument_result
            } else {
                argument(1)?
            }
        }
        _ => return None,
    })
}

/// [`unrolled`]'s edit of the blocks (without phis) for one loop.
fn unroll_edit(
    passes: &Passes,
    blocks: &mut Vec<Block>,
    wave64: bool,
    vgprs: u16,
) -> Result<(), &'static str> {
    let total = passes.known.len();
    let (base, size) = (blocks.len(), passes.blocks.len());
    let place: HashMap<usize, usize> = passes
        .blocks
        .iter()
        .enumerate()
        .map(|(index, &block)| (block, index))
        .collect();
    // (copy `k` of loop block `b`; copy 0 is the block itself)
    let duplicate = |number: usize, this_number: usize| {
        if number == 0 {
            this_number
        } else {
            base + (number - 1) * size + place[&this_number]
        }
    };
    let within = |number: usize, this_number: usize| {
        if place.contains_key(&this_number) {
            duplicate(number, this_number)
        } else {
            this_number
        }
    };
    for index in 1..total {
        for &block in &passes.blocks {
            let mut this_block = blocks[block].clone();
            this_block.exit = match this_block.exit {
                Exit::Jump(jump) => Exit::Jump(within(index, jump)),
                Exit::Branch {
                    taken: claimed,
                    not_taken,
                } => Exit::Branch {
                    taken: within(index, claimed),
                    not_taken: within(index, not_taken),
                },
                another => another,
            };
            blocks.push(this_block);
        }
    }
    for (index, known) in passes.known.iter().enumerate() {
        for (&(b, i), &scc) in known {
            let location = duplicate(index, b);
            let instruction = &blocks[location].insts[i];
            if instruction.name() == "s_cselect_b32" {
                blocks[location].insts[i] = picked(instruction, scc, wave64, vgprs)?;
            } else if b != passes.latch {
                let Exit::Branch {
                    taken: claimed,
                    not_taken,
                } = blocks[location].exit
                else {
                    return Err("a branch taken apart");
                };
                let destination = if scc == (instruction.name() == "s_cbranch_scc1") {
                    claimed
                } else {
                    not_taken
                };
                blocks[location].insts.pop();
                blocks[location].exit = Exit::Jump(destination);
            }
        }
        // (the latch: on to the next pass's head, or out after the last)
        let duplicate_result = duplicate(index, passes.latch);
        blocks[duplicate_result].insts.pop();
        blocks[duplicate_result].exit = Exit::Jump(if index + 1 < total {
            duplicate(index + 1, passes.blocks[0])
        } else {
            passes.out
        });
    }
    Ok(())
}

/// `s_cselect_b32` `inst` as the `s_mov_b32` of the operand it picks where SCC is `scc`.
fn picked(instruction: &Inst, scc: bool, wave64: bool, vgprs: u16) -> Result<Inst, &'static str> {
    let data_words = &instruction.machine.words;
    let w = *data_words.first().ok_or("a select taken apart")?;
    let code = if scc { w & 0xFF } else { w >> 8 & 0xFF };
    let mut output = vec![0xBE80_0300 | (w >> 16 & 0x7F) << 16 | code];
    // (a literal follows)
    if code == 255 {
        output.push(*data_words.get(1).ok_or("a select taken apart")?);
    }
    encoded(
        output,
        Encoding::Sop1,
        3,
        "s_mov_b32",
        instruction.machine.offset,
        wave64,
        vgprs,
    )
}

/// `p`, the program in `c`, with its sites substituted when it is listed and every check
/// passes; the outcome is logged by program.
pub fn substituted(
    container: &Container,
    native: &NativeProgram,
    program: &Program,
) -> Option<Program> {
    let _zone = velo_tracy::zone!("shader: ray-query sites");
    if !host_ray_queries() {
        return None;
    }
    let digest = by_hash::hash(container);
    match plan(digest, native, program)? {
        Err(reason) => {
            note(digest, &format!("translated with its walks: {reason}"));
            None
        }
        Ok((chosen_plan, unrolled)) => {
            match apply(&chosen_plan, unrolled.as_ref().unwrap_or(program)) {
                Ok(q) if !loops_kept(native, unrolled.as_ref().unwrap_or(program), &q) => {
                    note(
                        digest,
                        "translated with its walks: a per-lane resource loop proven on the program is not proven with the queries",
                    );
                    None
                }
                Ok(q) => {
                    note(
                        digest,
                        &format!(
                            "{} sites as host ray queries, {}",
                            chosen_plan.len(),
                            chosen_plan.mode()
                        ),
                    );
                    Some(q)
                }
                Err(error) => {
                    note(
                        digest,
                        &format!("translated with its walks: the substitution: {error}"),
                    );
                    None
                }
            }
        }
    }
}

/// Reports candidate sites for the offline command.
pub fn report_offline(container: &Container, native: &NativeProgram, program: &Program) {
    let digest = by_hash::hash(container);
    // The sites as the finder reads them, said for every program with a node test (`derive`): a line each.
    // (`VELO_SITES_DERIVE=brief`: the verdict alone, as `velo sites` asks.)
    static DERIVE: OnceLock<u8> = OnceLock::new();
    let derive =
        *DERIVE.get_or_init(
            || match env::var("VELO_SITES_DERIVE").as_deref().map(str::trim) {
                Ok("1") => 1,
                Ok("brief") => 2,
                _ => 0,
            },
        );
    if derive != 0 {
        derive::dump(digest, program);
        for text_line in derive::report(digest, native, program) {
            if derive == 1 {
                eprintln!("RT-DERIVE {digest:016x}: {text_line}");
            } else if let Some(verdict) = text_line.strip_prefix("check: the entry as found: ") {
                println!("sites {digest:016x}: {verdict}");
            }
        }
    }
}

/// Whether every per-lane resource loop whose compare resource tracking proves on `p`, as
/// [`plan`] took it, is proven on `q`, `p` with its sites substituted,
/// which is the program the lowering emits. Copies of a block share their instructions'
/// offsets and need not be proven alike, so every instruction of `q` at the offset of a
/// compare proven on `p` must be proven on `q`.
fn loops_kept(native: &NativeProgram, program: &Program, this_program: &Program) -> bool {
    let proven = |program: &Program| -> Option<BTreeSet<(usize, usize)>> {
        let current_state = structure::structure(program).ok()?;
        let res =
            crate::resource::track(program, &native.layout, native.stage, Some(&current_state))
                .ok()?;
        Some(res.waterfall.compares.iter().copied().collect())
    };
    let Some(earlier) = proven(program) else {
        return true;
    };
    let offsets: BTreeSet<usize> = earlier
        .iter()
        .map(|&(item, this_item)| program.blocks[item].insts[this_item].machine.offset)
        .collect();
    let Some(later) = proven(this_program) else {
        return offsets.is_empty();
    };
    this_program
        .blocks
        .iter()
        .enumerate()
        .all(|(index, block)| {
            block
                .insts
                .iter()
                .enumerate()
                .all(|(this_index, instruction)| {
                    !offsets.contains(&instruction.machine.offset)
                        || later.contains(&(index, this_index))
                })
        })
}

/// One line about program `hash` in the log.
pub(crate) fn note(digest: u64, contents: &str) {
    eprintln!("RT-HOST {digest:016x}: {contents}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir;

    const BODY: Body = Body {
        c: 0x100,
        j: 0x200,
        decision: 9,
        commit: Commit::Eq(u32::MAX),
        candidates: &[(10, Meaning::T), (11, Meaning::Hit)],
        loads: &[],
        scalars: &[(40, Meaning::Instance), (41, Meaning::Offset)],
    };

    fn site(
        record: usize,
        loads: &'static [(usize, Field)],
        content: Option<Body>,
        group: &'static [usize],
    ) -> Site {
        Site {
            entry: record,
            exit: record + 0x400,
            test: record + 0x10,
            bottom: Some(record + 0x20),
            ray: [1, 2, 3, 4, 5, 6, 7],
            view: 0x10,
            roots: &[],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(20, Meaning::Hit)],
            loads,
            body: content,
            group,
        }
    }

    #[test]
    fn builtin_inventory_and_candidate_counters() {
        assert_eq!(LISTED.len(), 64);
        assert_eq!(
            LISTED.iter().map(|entry| entry.sites.len()).sum::<usize>(),
            397
        );
        assert_eq!(
            LISTED
                .iter()
                .map(|entry| entry.hash)
                .collect::<HashSet<_>>()
                .len(),
            64
        );
        let mut total = 0;
        for (ordinal, site) in LISTED.iter().flat_map(|listed| listed.sites).enumerate() {
            if site.opaque_query() {
                continue;
            }
            let trace = Synthetic {
                kind: Kind::Trace,
                site: ordinal as u32,
                spare: 128,
                fields: 160,
            };
            let step = Synthetic {
                kind: Kind::Proceed,
                ..trace
            };
            assert!(!trace.candidate_fields().contains(&trace.proceed_count()));
            assert_ne!(step.proceed(), step.proceed_count());
            assert!(trace.effects(1).1.contains(&step.proceed_count()));
            assert!(step.operand_reads(1).contains(&step.proceed_count()));
            assert!(step.effects(1).1.contains(&step.proceed_count()));
            total += 1;
        }
        assert!(total > 0 && total < 397);
    }

    #[test]
    fn the_table_fits_the_count_buffer() {
        let sites: usize = table().iter().map(|item| item.sites.len()).sum();
        assert!(
            sites as u32 <= RT_COUNTS / 4,
            "{sites} sites, room for {}",
            RT_COUNTS / 4
        );
    }

    #[test]
    fn every_entry_has_whole_groups_and_its_spares() {
        for item in table() {
            group_check(item.sites).unwrap_or_else(|reason| panic!("{:#x}: {reason}", item.hash));
            // (a program's registers end at v128 at the latest in the table)
            spares_of(item.sites, 128)
                .unwrap_or_else(|reason| panic!("{:#x}: {reason}", item.hash));
        }
    }

    #[test]
    fn sites_share_the_candidate_spares() {
        const LOADS: &[(usize, Field)] = &[(0x900, Field::Base)];
        // Two groups with committed field loads and a lone site without: one shared block
        // and one committed block per group.
        let sites = [
            site(0x1000, LOADS, Some(BODY), &[1]),
            site(0x2000, &[], Some(BODY), &[0]),
            site(0x3000, &[], Some(BODY), &[]),
            site(0x4000, LOADS, Some(BODY), &[]),
        ];
        let (fields, n) = spares_of(&sites, 100).unwrap();
        assert_eq!(n, SHARED_SPARES + 2 * FIELD_REGS);
        assert_eq!(fields[0], fields[1]);
        assert_eq!(u16::from(fields[0]), 100 + u16::from(SHARED_SPARES));
        assert_eq!(u16::from(fields[2]), 100 + u16::from(CANDIDATE_FIELDS));
        assert_eq!(fields[3], fields[0] + FIELD_REGS);
        // Eighteen sites with bodies and loads, in six groups: under v256 from v88.
        let many: Vec<Site> = (0..18)
            .map(|index| {
                site(
                    0x1000 * (index + 1),
                    if index % 3 == 0 { LOADS } else { &[] },
                    Some(BODY),
                    &[],
                )
            })
            .collect();
        assert!(spares_of(&many, 88).is_ok());
        // Past v255: refused.
        assert_eq!(
            spares_of(&many, 219).unwrap().1,
            SHARED_SPARES + 6 * FIELD_REGS
        );
        assert!(spares_of(&many, 220).is_err());
        // No body: no spares.
        let plain = [site(0x1000, &[], None, &[])];
        assert_eq!(spares_of(&plain, 100).unwrap().1, 0);
    }

    #[test]
    fn groups_name_each_other() {
        assert!(
            group_check(&[
                site(0x1000, &[], Some(BODY), &[1]),
                site(0x2000, &[], Some(BODY), &[0])
            ])
            .is_ok()
        );
        // (itself; a site the program does not have; not named back; twice)
        assert!(group_check(&[site(0x1000, &[], Some(BODY), &[0])]).is_err());
        assert!(group_check(&[site(0x1000, &[], Some(BODY), &[3])]).is_err());
        assert!(
            group_check(&[
                site(0x1000, &[], Some(BODY), &[1]),
                site(0x2000, &[], Some(BODY), &[])
            ])
            .is_err()
        );
        assert!(
            group_check(&[
                site(0x1000, &[], Some(BODY), &[1, 1]),
                site(0x2000, &[], Some(BODY), &[0])
            ])
            .is_err()
        );
        // Committed field loads in a group with a site without a body: refused.
        const LOADS: &[(usize, Field)] = &[(0x900, Field::Base)];
        assert!(
            group_check(&[
                site(0x1000, LOADS, Some(BODY), &[1]),
                site(0x2000, &[], None, &[0])
            ])
            .is_err()
        );
    }

    /// One query at E with committed field loads: refused where its query writes no field
    /// registers, taken where it gives extended fields (the instance, hit kind or barycentrics
    /// as outputs: its query writes the committed field block, [`spares_of`], and the loads
    /// become copies of it, as the deferred gathers' sites need).
    #[test]
    fn a_query_without_a_body_lists_field_loads_only_with_extended_fields() {
        const LOADS: &[(usize, Field)] = &[(0x900, Field::Geometry), (0x940, Field::Primitive)];
        let plain = site(0x1000, LOADS, None, &[]);
        assert!(!writes_fields(&plain) && !plain.extended_fields());
        assert!(group_check(std::slice::from_ref(&plain)).is_err());
        assert!(meanings_check(&plain).is_err());
        let mut extended = site(0x1000, LOADS, None, &[]);
        extended.outputs = &[
            (20, Meaning::Hit),
            (21, Meaning::Instance),
            (22, Meaning::HitKind),
        ];
        assert!(extended.opaque_query() && extended.extended_fields() && writes_fields(&extended));
        assert!(group_check(std::slice::from_ref(&extended)).is_ok());
        assert!(meanings_check(&extended).is_ok());
        let sites = [extended];
        let (fields, n) = spares_of(&sites, 100).unwrap();
        assert_eq!(
            (fields[0], n),
            (100 + SHARED_SPARES, SHARED_SPARES + EXTENDED_FIELD_REGS)
        );
        // (in a group with a site whose query gives none: refused, as before)
        let mut site_result = site(0x1000, LOADS, None, &[1]);
        site_result.outputs = sites[0].outputs;
        assert!(group_check(&[site_result, site(0x2000, &[], None, &[0])]).is_err());
        // The deferred gathers' sites are such queries (wave64 and wave32), and the distant LOD
        // light's four (`b0f711280e298008`).
        for digest in [
            0xc446_97c4_f620_d86e,
            0xbe1e_7049_f0bd_75d0,
            0x645f_9200_02a6_a43f,
            0x47c4_6db3_87f3_0d7e,
        ] {
            let this_site = &table()
                .iter()
                .find(|item| item.hash == digest)
                .expect("the deferred gather's entry")
                .sites[0];
            assert!(
                this_site.body.is_none()
                    && !this_site.loads.is_empty()
                    && this_site.extended_fields()
                    && writes_fields(this_site)
            );
        }
        let lod = table()
            .iter()
            .find(|item| item.hash == 0xb0f7_1128_0e29_8008)
            .expect("the distant LOD light's entry");
        assert_eq!(lod.sites.len(), 4);
        assert!(lod.sites.iter().all(|this_site| this_site.body.is_none()
            && !this_site.loads.is_empty()
            && this_site.extended_fields()
            && this_site.group.is_empty()));
        assert!(group_check(lod.sites).is_ok());
    }

    /// A lone query without a body may list committed field loads where it gives the extended
    /// fields (its instance pointer, hit kind or barycentrics: `645f920002a6a43f`
    /// and `47c46db387f30d7e`);
    /// not where it gives the hit, zero and t only.
    #[test]
    fn a_lone_query_lists_loads_only_with_extended_fields() {
        const LOADS: &[(usize, Field)] = &[(0x900, Field::Base)];
        let mut site_result = site(0x1000, LOADS, None, &[]);
        assert!(group_check(std::slice::from_ref(&site_result)).is_err());
        site_result.outputs = &[(20, Meaning::Hit), (21, Meaning::Instance)];
        assert!(site_result.extended_fields());
        assert!(group_check(std::slice::from_ref(&site_result)).is_ok());
    }

    /// The candidate's face (`Meaning::Facing`) is read only by an ordered compare with 0 as
    /// floats, without modifiers (`v_cmp_lt_f32 vcc_lo, 0, v56` of 0fa0a1fcb90a8d21 at 0x6158),
    /// and is no output.
    #[test]
    fn the_face_is_read_only_by_its_sign() {
        let data_words: [u32; 10] = [
            0x7C02_7080, // v_cmp_lt_f32 vcc_lo, 0, v56
            0x7C02_70F2, // v_cmp_lt_f32 vcc_lo, 1.0, v56
            0x7C04_7080, // v_cmp_eq_f32 vcc_lo, 0, v56
            0x7C02_7139, // v_cmp_lt_f32 vcc_lo, v57, v56
            0xD404_0003, // v_cmp_gt_f32 s3, v56, 0
            0x0001_0138,
            0xD404_0003, // v_cmp_gt_f32 s3, -v56, 0
            0x2001_0138,
            0x1E70_6F0D, // v_min_f32 v56, v13, v55
            0xBF81_0000, // s_endpgm
        ];
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let build_result = ir::build(&code, false, 128).expect("ir::build");
        let sign = |displacement: usize| {
            let (b, i) = unique_inst(&build_result, displacement).expect("the compare");
            sign_compare(&build_result.blocks[b].insts[i], &[Reg::V(56)])
        };
        assert!(sign(0) && sign(16));
        assert!(!sign(4) && !sign(8) && !sign(12) && !sign(24) && !sign(32));
        let mut site_result = site(0x1000, &[], Some(BODY), &[]);
        site_result.outputs = &[(20, Meaning::Hit), (8, Meaning::Facing)];
        assert!(meanings_check(&site_result).is_err());
        site_result.body = None;
        site_result.outputs = &[
            (20, Meaning::Hit),
            (21, Meaning::Instance),
            (8, Meaning::Facing),
        ];
        assert!(meanings_check(&site_result).is_err());
    }

    /// A buffer load's sources for the first-lane check: its descriptor and scalar offset, and
    /// its record index where it indexes (`idxen`) and its byte offset where it offsets by one
    /// (`offen`) (0fa0a1fcb90a8d21 at 0x1bec, 0x1ab4 and 0x1b18).
    #[test]
    fn a_buffer_load_reads_its_address_where_it_indexes() {
        let data_words: [u32; 7] = [
            0xE030_2034, // buffer_load_dword v73, v69, s[40:43], 0 idxen offset:52
            0x800A_4945,
            0xE030_000C, // buffer_load_dword v72, v0, s[16:19], 0 offset:12
            0x8004_4800,
            0xE034_1000, // buffer_load_dwordx2 v[71:72], v71, s[16:19], 0 offen
            0x8004_4747,
            0xBF81_0000, // s_endpgm
        ];
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let build_result = ir::build(&code, false, 128).expect("ir::build");
        let sources = |displacement: usize| {
            let (b, i) = unique_inst(&build_result, displacement).expect("the instruction");
            buffer_sources(&build_result.blocks[b].insts[i])
        };
        let (scalars, index, displacement) = sources(0).expect("a buffer load");
        assert!(scalars.contains(&Reg::S(40)) && scalars.contains(&Reg::S(43)));
        assert_eq!((index, displacement), (vec![Reg::V(69)], vec![]));
        let (scalars, index, displacement) = sources(8).expect("a buffer load");
        assert!(scalars.contains(&Reg::S(16)) && index.is_empty() && displacement.is_empty());
        let (_, index, displacement) = sources(16).expect("a buffer load");
        assert_eq!((index, displacement), (vec![], vec![Reg::V(71)]));
        assert!(sources(24).is_none());
    }

    /// A first lane's read of a geometry's record is allowed where it only picks a descriptor:
    /// read as a scalar load's offset (0fa0a1fcb90a8d21 at 0x1a98 and 0x1aa0), not as a vector
    /// operand.
    #[test]
    fn a_geometry_record_read_only_picks_a_descriptor() {
        let build = |use_: &[u32]| {
            // v_readfirstlane_b32 s16, v72; the use; s_endpgm
            let data_words: Vec<u32> = [&[0x7E20_0548], use_, &[0xBF81_0000]].concat();
            let code: Vec<u8> = data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect();
            ir::build(&code, false, 128).expect("ir::build")
        };
        // s_load_dwordx4 s[16:19], s[10:11], s16
        let load = build(&[0xF408_0405, 0x2000_0000]);
        assert_eq!(load.blocks[0].insts[1].name(), "s_load_dwordx4");
        assert!(picks_descriptor(&load, &load.blocks[0].insts[0]));
        // v_mov_b32 v77, s16
        let vector = build(&[0x7E9A_0210]);
        assert_eq!(vector.blocks[0].insts[1].name(), "v_mov_b32");
        assert!(!picks_descriptor(&vector, &vector.blocks[0].insts[0]));
    }

    /// The 32-bit V-buffers (0fa0 and 08e5, and their forms with a structure within a radius,
    /// 381e and 8e5d): every walk but the last culls back faces under the first lane's mask
    /// in an SGPR and runs its alpha-test body once per candidate instance (its node and
    /// offset among the body's scalars), giving the extended fields; a group's loads are
    /// listed with its first site. The last walk takes every triangle as not opaque and reads
    /// its candidate's face by its sign.
    #[test]
    fn the_32_bit_v_buffer_sites() {
        let entries: [(u64, u8, usize); 4] = [
            (0x0fa0_a1fc_b90a_8d21, 12, 3),
            (0x08e5_0a38_1bf0_a55d, 12, 3),
            (0x381e_f164_94cc_782d, 69, 7),
            (0x8e5d_070d_8d47_93ea, 70, 7),
        ];
        for (digest, bit_mask, n) in entries {
            let table_result = table()
                .iter()
                .find(|item| item.hash == digest)
                .expect("the entry");
            assert_eq!(table_result.sites.len(), n, "{digest:#x}");
            let (latest, walks) = table_result.sites.split_last().expect("sites");
            for (index, walk) in walks.iter().enumerate() {
                let content = walk.body.as_ref().expect("a body");
                assert!(walk.bottom.is_some() && !walk.opaque_query() && walk.extended_fields());
                assert_eq!(
                    (walk.flags, walk.mask),
                    (CULL_BACK_FACING_TRIANGLES, mask_s(bit_mask))
                );
                assert_eq!(
                    content
                        .scalars
                        .iter()
                        .filter(|scalar| scalar.1 == Meaning::Instance)
                        .count(),
                    1
                );
                assert_eq!(
                    content
                        .scalars
                        .iter()
                        .filter(|scalar| scalar.1 == Meaning::Offset)
                        .count(),
                    3
                );
                assert!(meanings_check(walk).is_ok());
                assert_eq!(
                    walk.loads.is_empty(),
                    walk.group.iter().any(|&this_group| this_group < index),
                    "{digest:#x} site {index}"
                );
            }
            let content = latest.body.as_ref().expect("a body");
            assert!(
                latest.bottom.is_some() && !latest.extended_fields() && latest.group.is_empty()
            );
            assert_eq!((latest.flags, latest.mask), (FORCE_NON_OPAQUE, 0xff));
            assert_eq!(
                content
                    .candidates
                    .iter()
                    .filter(|option| option.1 == Meaning::Facing)
                    .count(),
                1
            );
            assert!(meanings_check(latest).is_ok());
            assert_eq!(
                table_result.unread,
                if n == 7 { &[47u8][..] } else { &[][..] }
            );
        }
    }

    #[test]
    fn lane_flags_are_a_ray_input() {
        let mut site_result = site(0x1000, &[], None, &[]);
        assert!(!site_result.ray_inputs().contains(&Reg::V(43)));
        site_result.lane_flags = Some(43);
        assert!(site_result.ray_inputs().contains(&Reg::V(43)));
        assert!(site_result.inputs().contains(&Reg::V(43)));
        // (the trace's synthetic instruction reads it: the 8RPP sun shadows' first far walk)
        let first: usize = table()
            .iter()
            .take_while(|item| item.hash != 0x7ec1_22fc_9eed_f367)
            .map(|item| item.sites.len())
            .sum();
        let far = &table()
            .iter()
            .find(|item| item.hash == 0x7ec1_22fc_9eed_f367)
            .unwrap()
            .sites[2];
        let register = Reg::V(far.lane_flags.unwrap());
        for category in [Kind::Trace, Kind::Query] {
            let synthetic = Synthetic {
                kind: category,
                site: first as u32 + 2,
                spare: 200,
                fields: 0,
            };
            assert!(synthetic.operand_reads(1).contains(&register));
        }
    }

    #[test]
    fn scalar_candidates_are_candidates() {
        let site_result = site(0x1000, &[], Some(BODY), &[]);
        assert!(
            site_result.candidate(Reg::S(40))
                && site_result.candidate(Reg::S(41))
                && site_result.candidate(Reg::V(10))
        );
        assert!(!site_result.candidate(Reg::S(42)));
        // (a node offset only in scalars; an instance pointer, its offset or 0 there)
        assert!(meanings_check(&site_result).is_ok());
    }

    /// The view from the view heap of the first site of `002e93a6cc2aa355`, `_Quarter`,
    /// `_Eighth` and `_Full` takes no structure slot; the second site's view, from a table,
    /// takes slot 0. Likewise for each trace of `_FullAdaptive`.
    #[test]
    fn heap_views_take_no_structure_slot() {
        for digest in [
            0x002e_93a6_cc2a_a355,
            0x0e64_f14f_ae06_0d04,
            0x96cc_b14e_f981_fd85,
            0x07c9_3bfb_77fe_cebb,
        ] {
            assert!(heap_views(digest));
            let first = first_ordinal(digest);
            let table_result = table().iter().find(|item| item.hash == digest).unwrap();
            assert_eq!(table_result.sites.len(), 2);
            assert!(table_result.sites[0].heap_view() && !table_result.sites[1].heap_view());
            assert_eq!(table_result.sites[0].view_load() & HEAP_VIEW, 0);
            assert_eq!(view_slot(first), None);
            assert_eq!(view_slot(first + 1), Some(0));
            assert_eq!(
                program_views(table_result.sites),
                vec![table_result.sites[1].view]
            );
        }
        // `dbdbf36298727135`: each of its two traces a heap copy and a fixed copy,
        // the fixed copies of one view load (slot 0)
        let digest = 0xdbdb_f362_9872_7135;
        assert!(heap_views(digest));
        let first = first_ordinal(digest);
        let table_result = table().iter().find(|item| item.hash == digest).unwrap();
        assert_eq!(table_result.sites.len(), 4);
        let from_heap: Vec<bool> = table_result.sites.iter().map(Site::heap_view).collect();
        assert_eq!(from_heap, [true, false, true, false]);
        assert_eq!(table_result.sites[1].view, table_result.sites[3].view);
        let slots: Vec<Option<u32>> = (first..first + 4).map(view_slot).collect();
        assert_eq!(slots, [None, Some(0), None, Some(0)]);
        assert_eq!(
            program_views(table_result.sites),
            vec![table_result.sites[1].view]
        );
        // (no other entry has one)
        assert_eq!(
            table().iter().filter(|item| heap_views(item.hash)).count(),
            5
        );
        assert!(!heap_views(0x7ec1_22fc_9eed_f367));
        let mut site_result = site(0x1000, &[], None, &[]);
        site_result.view = heap(0x1ce8);
        assert!(site_result.heap_view() && site_result.view_load() == 0x1ce8);
    }

    /// A body reads a committed output as it was at E only where a commit ends the walk.
    #[test]
    fn committed_outputs_are_at_entry_in_a_body_before_any_commit() {
        let mut site_result = site(0x1000, &[], Some(BODY), &[]);
        site_result.outputs = &[
            (20, Meaning::Hit),
            (21, Meaning::HitKind),
            (22, Meaning::Zero),
            (23, Meaning::CommittedTOrEntry),
        ];
        assert!(
            site_result.entry_in_body(Reg::V(20))
                && site_result.entry_in_body(Reg::V(21))
                && site_result.entry_in_body(Reg::V(23))
        );
        // (a count, a register that is no output, a scalar)
        assert!(
            !site_result.entry_in_body(Reg::V(22))
                && !site_result.entry_in_body(Reg::V(24))
                && !site_result.entry_in_body(Reg::S(20))
        );
        site_result.flags = CULL_BACK_FACING_TRIANGLES;
        assert!(!site_result.entry_in_body(Reg::V(21)));
    }

    /// The registers an entry leaves unread: none of its sites' outputs (whose values after X
    /// are the query's).
    #[test]
    fn unread_registers_are_no_outputs() {
        for item in table() {
            assert!(
                item.unread.iter().all(|&this_unread| item
                    .sites
                    .iter()
                    .all(|site| !site.output(Reg::V(this_unread)))),
                "{:#x}",
                item.hash
            );
        }
        // (Half's, Full's, Fullres's and FullAdaptive's; the two V-buffers with a structure
        // within a radius)
        assert_eq!(table().iter().filter(|e| !e.unread.is_empty()).count(), 6);
    }

    /// The console compiler's loop over the lanes' values, as the shadow programs read a
    /// texture's size (`002e93a6cc2aa355` at 0x3148): a first lane's read that opens it,
    /// and not without its compare or its retry.
    #[test]
    fn a_loop_over_the_lanes_values() {
        const READ: u32 = 0x7E04_0545; // v_readfirstlane_b32 s2, v69
        const CMPX: u32 = 0x7DA4_8A02; // v_cmpx_eq_u32 exec_lo, s2, v69
        const RETRY: u32 = 0xBE81_4701; // s_andn2_wrexec_b32 s1, s1
        const NOP: u32 = 0xBF80_0000;
        let build = |compare: u32, retry: u32| {
            let data_words = [
                0xBE80_037E, // s_mov_b32 s0, exec_lo
                0xBE81_037E, // s_mov_b32 s1, exec_lo
                READ,
                compare,
                0xF40C_0203, // s_load_dwordx8 s[8:15], s[6:7], s2
                0x0400_0000,
                0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
                0xD54E_0046, // v_alignbit_b32 v70, s10, s9, 30
                0x0278_120A,
                retry,
                0xBF89_FFF7, // s_cbranch_execnz to the read
                0xBEFE_0300, // s_mov_b32 exec_lo, s0
                0xBF81_0000, // s_endpgm
            ];
            let code: Vec<u8> = data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect();
            ir::build(&code, false, 128).expect("ir::build")
        };
        let opens = |program: &Program| {
            let (b, i) = unique_inst(program, 8).expect("the read");
            assert_eq!(program.blocks[b].insts[i].name(), "v_readfirstlane_b32");
            lane_loop(program, b, &program.blocks[b].insts[i])
        };
        assert!(opens(&build(CMPX, RETRY)));
        assert!(!opens(&build(NOP, RETRY)));
        assert!(!opens(&build(CMPX, NOP)));
    }

    /// The lanes' own reads an entry lists lie in its sites' candidate bodies; the loops it
    /// takes pass by pass lie after its walks. Only the shadow programs at a quarter and an
    /// eighth list any.
    #[test]
    fn own_lanes_lie_in_bodies() {
        for item in table() {
            for &own_lane in item.own_lanes {
                assert!(
                    item.sites
                        .iter()
                        .filter_map(|site| site.body.as_ref())
                        .any(|this_item| (this_item.c..this_item.j).contains(&own_lane)),
                    "{:#x}: {own_lane:#x}",
                    item.hash
                );
            }
            for &location in item.unrolled {
                assert!(
                    item.sites.iter().all(|site| location > site.exit),
                    "{:#x}: {location:#x}",
                    item.hash
                );
            }
        }
        let listing: Vec<u64> = table()
            .iter()
            .filter(|item| !item.own_lanes.is_empty() || !item.unrolled.is_empty())
            .map(|item| item.hash)
            .collect();
        assert_eq!(
            listing,
            [
                0x0e64_f14f_ae06_0d04,
                0x96cc_b14e_f981_fd85,
                0xcaf9_6a32_2914_5fa6
            ]
        );
    }

    /// A first lane's read the entry makes the lane's own: a vector instruction's operand in the
    /// body is a per-lane use; a scalar instruction's is not.
    #[test]
    fn a_lanes_own_read_is_used_per_lane() {
        let build = |data_words: &[u32]| {
            let code: Vec<u8> = data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect();
            ir::build(&code, false, 128).expect("ir::build")
        };
        let check = |program: &Program| {
            let instruction_count = program.blocks[0].insts.len();
            let span = Range {
                c: (0, 0),
                j: (0, instruction_count),
                blocks: vec![true; program.blocks.len()],
                waterfall: true,
            };
            own_lane_check(program, &span, &[0])
        };
        // v_readfirstlane_b32 s8, v1; v_mad_u32_u24 v2, s8, v2, v3; s_endpgm
        let vector = build(&[0x7E10_0501, 0xD543_0002, 0x040E_0408, 0xBF81_0000]);
        assert_eq!(vector.blocks[0].insts[1].name(), "v_mad_u32_u24");
        assert_eq!(check(&vector), Ok(()));
        // v_readfirstlane_b32 s8, v1; s_add_i32 s9, s8, 1; s_endpgm
        let scalar = build(&[0x7E10_0501, 0x8109_8108, 0xBF81_0000]);
        assert_eq!(scalar.blocks[0].insts[1].name(), "s_add_i32");
        assert!(check(&scalar).is_err());
        // (not listed: not checked)
        let instruction_count = scalar.blocks[0].insts.len();
        let span = Range {
            c: (0, 0),
            j: (0, instruction_count),
            blocks: vec![true; scalar.blocks.len()],
            waterfall: true,
        };
        assert_eq!(own_lane_check(&scalar, &span, &[]), Ok(()));
    }

    /// In a body run once per instance, what a read the entry makes the lane's own gives is no
    /// value of the wave's for another first lane's read: not through a vector copy, nor
    /// through a scalar load at an offset it gives (a lane's own descriptor) and what loads
    /// through that.
    #[test]
    fn a_lanes_own_value_is_not_the_waves() {
        let content = Body {
            c: 0,
            j: 0x100,
            decision: 9,
            commit: Commit::Eq(u32::MAX),
            candidates: &[],
            loads: &[],
            scalars: &[],
        };
        let site_result = site(0x200, &[], None, &[]);
        let check = |data_words: &[u32], owned: &[usize]| {
            let program_result = program(&[data_words, &[0xBF81_0000]].concat(), false);
            let instruction_count = program_result.blocks[0].insts.len();
            let span = Range {
                c: (0, 0),
                j: (0, instruction_count),
                blocks: vec![true; program_result.blocks.len()],
                waterfall: true,
            };
            first_lane_check(
                &site_result,
                &content,
                &program_result,
                &vec![true; program_result.blocks.len()],
                &span,
                owned,
            )
        };
        // v_mov_b32 v1, s20; v_readfirstlane_b32 s8, v1; v_mov_b32 v2, s8;
        // v_readfirstlane_b32 s9, v2
        let duplicate = [0x7E02_0214, 0x7E10_0501, 0x7E04_0208, 0x7E12_0502];
        assert_eq!(check(&duplicate, &[]), Ok(()));
        assert!(
            check(&duplicate, &[4])
                .unwrap_err()
                .contains("at 0xc reads what v_readfirstlane_b32 at 0x4 makes")
        );
        // v_mov_b32 v77, s20; v_readfirstlane_b32 s0, v77; s_load_dwordx4 s[0:3], s[8:9], s0;
        // s_waitcnt lgkmcnt(0); buffer_load_dword v77, v0, s[0:3], 0 offset:12;
        // v_readfirstlane_b32 s14, v77
        let choice = [
            0x7E9A_0214,
            0x7E00_054D,
            0xF408_0004,
            0x0000_0000,
            0xBF8C_C07F,
            0xE030_000C,
            0x8000_4D00,
            0x7E1C_054D,
        ];
        assert_eq!(check(&choice, &[]), Ok(()));
        assert!(
            check(&choice, &[4])
                .unwrap_err()
                .contains("reads what s_load_dwordx4 at 0x8 makes")
        );
    }

    /// A lane's own read in a wave64 program: its uses' EXEC within the read's in each half of
    /// the pair, followed through the 64-bit forms (`s_and_saveexec_b64`, `s_mov_b64`); a half
    /// written from elsewhere is not.
    #[test]
    fn a_lanes_own_read_in_wave64() {
        let check = |between: &[u32]| {
            // v_readfirstlane_b32 s8, v1; s_and_saveexec_b64 s[0:1], s[2:3]; between;
            // v_mad_u32_u24 v2, s8, v2, v3; s_endpgm
            let data_words: Vec<u32> = [
                &[0x7E10_0501, 0xBE80_2402],
                between,
                &[0xD543_0002, 0x040E_0408, 0xBF81_0000],
            ]
            .concat();
            let program_result = program(&data_words, true);
            let instruction_count = program_result.blocks[0].insts.len();
            let span = Range {
                c: (0, 0),
                j: (0, instruction_count),
                blocks: vec![true; program_result.blocks.len()],
                waterfall: false,
            };
            own_lane_check(&program_result, &span, &[0])
        };
        // (the AND's EXEC; EXEC put back as saved, by the pair or by its low half)
        assert_eq!(check(&[]), Ok(()));
        assert_eq!(check(&[0xBEFE_0400]), Ok(())); // s_mov_b64 exec, s[0:1]
        assert_eq!(check(&[0xBEFE_0300]), Ok(())); // s_mov_b32 exec_lo, s0
        // (a pair or a high half not known within the read's)
        assert!(check(&[0xBEFE_0402]).is_err()); // s_mov_b64 exec, s[2:3]
        assert!(
            check(&[0xBEFF_0302])
                .unwrap_err()
                .contains("EXEC not known within")
        ); // s_mov_b32 exec_hi, s2
    }

    /// A lane's own read that picks a descriptor (caf96a3229145fa6 at 0x2de8): the load it is
    /// the offset of lies in the body after it, and the descriptor's dwords are read only as a
    /// buffer load's resource.
    #[test]
    fn a_lanes_own_descriptor_pick() {
        const READ: u32 = 0x7E00_054D; // v_readfirstlane_b32 s0, v77
        const LOAD: [u32; 2] = [0xF408_0004, 0x0000_0000]; // s_load_dwordx4 s[0:3], s[8:9], s0
        const WAIT: u32 = 0xBF8C_C07F; // s_waitcnt lgkmcnt(0)
        const FETCH: [u32; 2] = [0xE030_000C, 0x8000_4D00]; // buffer_load_dword v77, v0, s[0:3], 0 offset:12
        let build = |then: &[u32], wave64: bool| {
            let data_words: Vec<u32> = [&[READ], &LOAD[..], &[WAIT], then, &[0xBF81_0000]].concat();
            program(&data_words, wave64)
        };
        let check = |this_program: &Program, entire: bool| {
            let n = if entire {
                this_program.blocks[0].insts.len()
            } else {
                1
            };
            let span = Range {
                c: (0, 0),
                j: (0, n),
                blocks: vec![true; this_program.blocks.len()],
                waterfall: false,
            };
            own_lane_check(this_program, &span, &[0])
        };
        for wave64 in [false, true] {
            let fetch = build(&FETCH, wave64);
            assert!(picks_descriptor(&fetch, &fetch.blocks[0].insts[0]));
            assert_eq!(check(&fetch, true), Ok(()), "wave64 {wave64}");
            // (the load outside the body)
            assert!(
                check(&fetch, false)
                    .unwrap_err()
                    .contains("descriptor load")
            );
            // (a dword read as a number: s_mov_b32 s5, s1)
            let number = build(&[0xBE85_0301], wave64);
            assert!(
                check(&number, true)
                    .unwrap_err()
                    .contains("other than as a buffer load's resource")
            );
            // (a dword as a buffer load's offset: buffer_load_dword v77, v0, s[4:7], s0 offset:12)
            let displacement = build(&[0xE030_000C, 0x0001_4D00], wave64);
            assert!(
                check(&displacement, true)
                    .unwrap_err()
                    .contains("other than as a buffer load's resource")
            );
        }
    }

    /// A loop whose pass count its scalars fix, taken pass by pass: one copy per pass, each
    /// select on the pass's compare made the move of the operand it picks, no back edge.
    #[test]
    fn a_fixed_loop_is_taken_pass_by_pass() {
        let build = |initial: u32, step: u32, finish: u32| {
            let data_words = [
                initial,     // s_mov_b32 s4, ..
                0xBF06_8004, // s_cmp_eq_u32 s4, 0 (the head, at 4)
                0x8505_807E, // s_cselect_b32 s5, exec_lo, 0
                0xD501_0002, // v_cndmask_b32 v2, v2, v1, s5
                0x0016_0302,
                step,        // s_add_i32 s4, s4, ..
                finish,      // s_cmp_eq_u32 s4, ..
                0xBF84_FFF9, // s_cbranch_scc0 to the head
                0xBF81_0000, // s_endpgm
            ];
            let code: Vec<u8> = data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect();
            ir::build(&code, false, 128).expect("ir::build")
        };
        let record = |unrolled: &'static [usize]| Entry {
            hash: 0,
            unread: &[],
            own_lanes: &[],
            unrolled,
            sites: &[],
        };
        // s4 from 0 by 1 to 2: two passes, the select picking EXEC in the first and 0 in the second
        let build_result = build(0xBE84_0380, 0x8104_8104, 0xBF06_8204);
        let passes = loop_passes(&build_result, 4).expect("a fixed loop");
        assert_eq!(passes.known.len(), 2);
        let (h, i) = unique_inst(&build_result, 8).expect("the select");
        assert_eq!(
            (passes.known[0].get(&(h, i)), passes.known[1].get(&(h, i))),
            (Some(&true), Some(&false))
        );
        let unrolled_result = unrolled(&record(&[4]), &build_result)
            .expect("unrolled")
            .expect("a program");
        let location = |number: usize| -> Vec<&Inst> {
            unrolled_result
                .blocks
                .iter()
                .flat_map(|this_block| &this_block.insts)
                .filter(|item| item.machine.offset == number)
                .collect()
        };
        let moves = location(8);
        assert_eq!(moves.len(), 2);
        assert!(
            moves
                .iter()
                .all(|this_moves| this_moves.name() == "s_mov_b32")
        );
        assert_eq!(
            moves
                .iter()
                .filter(|this_moves| this_moves.read(Reg::S(EXEC)).is_some())
                .count(),
            1
        );
        assert_eq!(location(12).len(), 2);
        assert!(location(28).is_empty());
        let order = ir::reverse_postorder(&unrolled_result.blocks);
        let place = |number: usize| {
            order
                .iter()
                .position(|&this_order| this_order == number)
                .expect("reached")
        };
        assert!(
            unrolled_result
                .blocks
                .iter()
                .enumerate()
                .all(|(index, block)| {
                    block
                        .exit
                        .successors()
                        .iter()
                        .all(|&item| place(item) > place(index))
                })
        );
        assert_eq!(
            unrolled(&record(&[]), &build_result).expect("nothing to take apart"),
            None
        );
        // s4 from s0: no fixed count; s4 from 0 by 2 never 3: no end within the passes taken apart
        assert!(loop_passes(&build(0xBE84_0300, 0x8104_8104, 0xBF06_8204), 4).is_err());
        assert!(loop_passes(&build(0xBE84_0380, 0x8104_8204, 0xBF06_8304), 4).is_err());
        assert!(unrolled(&record(&[8]), &build_result).is_err());
    }

    /// Words of a program, built as wave64 or not.
    fn program(data_words: &[u32], wave64: bool) -> Program {
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        ir::build(&code, wave64, 128).expect("ir::build")
    }

    /// The loop over the lanes' values in a wave64 program (`07c93bfb77fecebb` at
    /// 0x2738): the masks are pairs, `s_andn2_wrexec_b64` retries, and the 32-bit retry is no
    /// such loop there.
    #[test]
    fn a_loop_over_the_lanes_values_in_wave64() {
        const RETRY: u32 = 0xBE84_3A04; // s_andn2_wrexec_b64 s[4:5], s[4:5]
        let build = |retry: u32| {
            program(
                &[
                    0xBE80_047E, // s_mov_b64 s[0:1], exec
                    0xBE84_047E, // s_mov_b64 s[4:5], exec
                    0x7E04_0545, // v_readfirstlane_b32 s2, v69
                    0x7DA4_8A02, // v_cmpx_eq_u32 exec, s2, v69
                    0xF40C_0203, // s_load_dwordx8 s[8:15], s[6:7], s2
                    0x0400_0000,
                    0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
                    0xD54E_0046, // v_alignbit_b32 v70, s10, s9, 30
                    0x0278_120A,
                    retry,
                    0xBF89_FFF7, // s_cbranch_execnz to the read
                    0xBEFE_0400, // s_mov_b64 exec, s[0:1]
                    0xBF81_0000, // s_endpgm
                ],
                true,
            )
        };
        let opens = |this_program: &Program| {
            let (b, i) = unique_inst(this_program, 8).expect("the read");
            assert_eq!(
                this_program.blocks[b].insts[i].name(),
                "v_readfirstlane_b32"
            );
            lane_loop(this_program, b, &this_program.blocks[b].insts[i])
        };
        let build_result = build(RETRY);
        assert_eq!(
            build_result
                .blocks
                .iter()
                .flat_map(|block| &block.insts)
                .find(|item| item.machine.offset == 0x24)
                .unwrap()
                .name(),
            "s_andn2_wrexec_b64"
        );
        assert!(opens(&build_result));
        // (s_andn2_wrexec_b32 s4, s4: half of the mask)
        assert!(!opens(&build(0xBE84_4704)));
        // Such a read in a wave64 body passes; one that opens no loop does not, nor a body run
        // once per instance.
        let block_count = build_result.blocks.len();
        let mut span = Range {
            c: (0, 0),
            j: (block_count - 1, usize::MAX),
            blocks: vec![true; block_count],
            waterfall: false,
        };
        assert!(wave64_body_check(&build_result, &span, &[], &[]).is_ok());
        let plain = program(&[0x7E04_0545, 0xBF81_0000], true); // v_readfirstlane_b32 s2, v69
        let single = Range {
            c: (0, 0),
            j: (0, usize::MAX),
            blocks: vec![true; plain.blocks.len()],
            waterfall: false,
        };
        let reason = wave64_body_check(&plain, &single, &[], &[]).unwrap_err();
        assert!(
            reason.starts_with("wave64: the first lane's read at 0x0"),
            "{reason}"
        );
        // (one resource tracking proves per lane passes)
        let read = plain.blocks[0].insts[0].writes[0].1;
        assert!(wave64_body_check(&plain, &single, &[read], &[]).is_ok());
        // (nor one the entry makes the lane's own)
        assert!(wave64_body_check(&plain, &single, &[], &[0]).is_ok());
        span.waterfall = true;
        assert!(
            wave64_body_check(&build_result, &span, &[], &[])
                .unwrap_err()
                .contains("once per instance")
        );
    }

    /// EXEC at X in a wave64 program: X restoring the pair, or the walk carrying E's EXEC in
    /// pairs; not a restore of one half.
    #[test]
    fn exec_at_x_in_wave64() {
        let build = |restore: u32, first_in_x: u32| {
            program(
                &[
                    0xBE94_047E, // s_mov_b64 s[20:21], exec
                    0xBF82_0000, // s_branch to E
                    0xBE80_2402, // E: s_and_saveexec_b64 s[0:1], s[2:3]
                    restore,
                    0xBF82_0000, // s_branch to X
                    first_in_x,  // X
                    0xBF81_0000, // s_endpgm
                ],
                true,
            )
        };
        let retained = |this_program: &Program| {
            let (e, x) = (
                block_at(this_program, 8).expect("E"),
                block_at(this_program, 0x14).expect("X"),
            );
            let w: Vec<bool> = (0..this_program.blocks.len())
                .map(|index| index == e)
                .collect();
            exec_kept(this_program, &w, e, x)
        };
        const NOP: u32 = 0xBE85_0380; // s_mov_b32 s5, 0
        // (the walk puts back the pair saveexec saved)
        assert!(retained(&build(0xBEFE_0400, NOP))); // s_mov_b64 exec, s[0:1]
        // (only exec_lo: exec_hi is still the AND's)
        assert!(!retained(&build(0xBEFE_0300, NOP))); // s_mov_b32 exec_lo, s0
        // (a pair that does not hold E's EXEC)
        assert!(!retained(&build(0xBEFE_0402, NOP))); // s_mov_b64 exec, s[2:3]
        // X restoring a pair without reading EXEC (Full's X at 0x4398), whatever the walk did
        assert!(retained(&build(0xBEFE_0402, 0xBEFE_0414))); // s_mov_b64 exec, s[20:21]
        assert!(!retained(&build(0xBEFE_0402, 0xBEFE_0314))); // s_mov_b32 exec_lo, s20
    }

    /// The candidate loop of a substituted site: the loop head holding `Proceed` and the
    /// blocks of its back edges; not what lies before or after it.
    #[test]
    fn candidate_loops_are_the_proceed_loops() {
        let mut program_result = program(
            &[
                0xBE80_0380, // s_mov_b32 s0, 0
                0x8000_8100, // P: s_add_u32 s0, s0, 1
                0xBF06_8200, // s_cmp_eq_u32 s0, 2
                0xBF85_0002, // s_cbranch_scc1 to the end
                0xBE81_0380, // s_mov_b32 s1, 0
                0xBF82_FFFB, // s_branch to P
                0xBF81_0000, // s_endpgm
            ],
            true,
        );
        let (head, back, finish) = (
            block_at(&program_result, 4).unwrap(),
            block_at(&program_result, 0x10).unwrap(),
            block_at(&program_result, 0x18).unwrap(),
        );
        let begin = block_at(&program_result, 0).unwrap();
        assert!(
            candidate_loops(&program_result).iter().all(|&item| !item),
            "no Proceed, no candidate loop"
        );
        let proceed = Synthetic {
            kind: Kind::Proceed,
            site: 0,
            spare: 0,
            fields: 0,
        };
        program_result.blocks[head].insts[0].machine = proceed.machine(4);
        let inside = candidate_loops(&program_result);
        assert!(inside[head] && inside[back]);
        assert!(!inside[finish]);
        assert!(!inside[begin]);
    }

    #[test]
    fn wave64_groups_are_whole_console_waves() {
        for threads in [1, 32, 64, 128, 256, 1024] {
            assert!(whole_waves(threads).is_ok(), "{threads}");
        }
        for threads in [33, 48, 96, 160] {
            assert!(whole_waves(threads).is_err(), "{threads}");
        }
    }

    #[test]
    fn far_constants_are_d3d_flags() {
        // What the far sun-shadow walks or with their lanes' flags: 0x204.
        assert_eq!(
            ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            0x204
        );
        assert_eq!(CULL_NON_OPAQUE, 0x80);
    }

    /// A VOP2 instruction `name` (opcode `op`) `v<dst> = src0 op v<src1>`, src0 a VGPR.
    fn vop2(operation: u16, name: &str, target: u32, src0: u32, src1: u32) -> Inst {
        let data_word = u32::from(operation) << 25 | target << 17 | src1 << 9 | (256 + src0);
        encoded(
            vec![data_word],
            Encoding::Vop2,
            operation,
            name,
            0x100,
            false,
            256,
        )
        .expect("encodes")
    }

    #[test]
    fn an_add_keeps_unknown_bits_from_the_lowest_up() {
        // (v_add_nc_u32 v25, v27, v25 of 17829ac71aab4e8d at 0x1894: the committed contribution
        // plus the geometry index, then ANDed with 0x3fff)
        let add = vop2(0x25, "v_add_nc_u32", 25, 27, 25);
        let Fields::Valu(valu) = &add.fields else {
            panic!("a VALU instruction")
        };
        assert_eq!(
            low_bits(&add, valu, Field::Contribution.unknown()),
            Some(0xff00_0000)
        );
        assert_eq!(
            low_bits(&add, valu, Field::Geometry.unknown()),
            Some(u32::MAX)
        );
        let sub = vop2(0x26, "v_sub_nc_u32", 25, 27, 25);
        let Fields::Valu(valu) = &sub.fields else {
            panic!("a VALU instruction")
        };
        assert_eq!(low_bits(&sub, valu, 0xff00_0000), Some(0xff00_0000));
        // (a bitwise operation, a float add: not one of them)
        let and = vop2(0x1b, "v_and_b32", 25, 27, 25);
        let Fields::Valu(valu) = &and.fields else {
            panic!("a VALU instruction")
        };
        assert_eq!(low_bits(&and, valu, 0xff00_0000), None);
        let fadd = vop2(0x03, "v_add_f32", 25, 27, 25);
        let Fields::Valu(valu) = &fadd.fields else {
            panic!("a VALU instruction")
        };
        assert_eq!(low_bits(&fadd, valu, 0xff00_0000), None);
    }

    #[test]
    fn scalar_ray_elements_are_ray_inputs() {
        let mut site_result = site(0x1000, &[], None, &[]);
        site_result.ray = [36, 24, 30, 32, ray_s(61), 63, ray_s(60)];
        let inputs = site_result.ray_inputs();
        assert!(
            inputs.contains(&Reg::S(61))
                && inputs.contains(&Reg::S(60))
                && inputs.contains(&Reg::V(63))
        );
        assert!(!inputs.contains(&Reg::V(61)) && !inputs.contains(&Reg::V(60)));
        assert_eq!(ray_reg(36), Reg::V(36));
        assert_eq!(ray_reg(ray_s(106)), Reg::S(106));
    }

    #[test]
    fn a_stack_register_is_an_output_of_a_query_without_a_body() {
        let mut site_result = site(0x1000, &[], None, &[]);
        site_result.outputs = &[(20, Meaning::Hit), (8, Meaning::Stack)];
        assert!(meanings_check(&site_result).is_ok());
        assert!(site_result.inputs().contains(&Reg::V(8)));
        let mut result = site(0x1000, &[], Some(BODY), &[]);
        result.outputs = &[(20, Meaning::Hit), (8, Meaning::Stack)];
        assert!(meanings_check(&result).is_err());
    }

    /// The four distant-shadow programs: every walk listed, the contact rays (one query each,
    /// their direction partly or wholly in scalars) and the near and far walks with their bodies.
    #[test]
    fn the_distant_shadow_sites() {
        let record = |digest: u64| {
            table()
                .iter()
                .find(|item| item.hash == digest)
                .expect("the distant shadows' entry")
        };
        let (plain, leak, leak_temporal, temporal) = (
            record(0xa1b2_0bc4_7e3c_9597),
            record(0xe8c9_6235_8d86_2e3f),
            record(0xafee_a48b_bb99_13ad),
            record(0x1782_9ac7_1aab_4e8d),
        );
        assert_eq!(
            (
                plain.sites.len(),
                leak.sites.len(),
                leak_temporal.sites.len(),
                temporal.sites.len()
            ),
            (4, 5, 3, 2)
        );
        for contact in [&leak.sites[0], &leak_temporal.sites[0]] {
            assert!(contact.body.is_none() && contact.opaque_query());
            assert_eq!(
                contact.flags,
                ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_NON_OPAQUE
            );
            assert_eq!(contact.mask, 0x10);
        }
        assert_eq!(leak.sites[0].ray[4..], [ray_s(46), ray_s(45), ray_s(74)]);
        assert_eq!(leak_temporal.sites[0].ray[4..], [ray_s(61), 63, ray_s(60)]);
        assert!(
            leak_temporal.sites[0]
                .outputs
                .contains(&(8, Meaning::Stack))
        );
        let walks = plain
            .sites
            .iter()
            .chain(&leak.sites[1..])
            .chain(&leak_temporal.sites[1..])
            .chain(temporal.sites);
        for walk in walks {
            assert!(walk.body.is_some() && !walk.opaque_query() && walk.group.is_empty());
            assert_eq!(
                walk.flags,
                ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES
            );
            assert_eq!(walk.mask, 0xa0);
            assert!(walk.ray.iter().all(|&this_ray| this_ray & RAY_SGPR == 0));
        }
        // (no other entry's ray has a scalar element, nor any other site a stack output)
        let others = table().iter().filter(|item| {
            ![plain.hash, leak.hash, leak_temporal.hash, temporal.hash].contains(&item.hash)
        });
        for item in others.flat_map(|another| another.sites.iter()) {
            assert!(item.ray.iter().all(|&this_ray| this_ray & RAY_SGPR == 0));
            assert!(item.outputs.iter().all(|output| output.1 != Meaning::Stack));
        }
    }

    /// The V-buffer's entry asks for what its walks give: six queries that run their alpha
    /// tests (their bodies) and give matrix and corner fields at X' (sites 4 and 5 through
    /// their groups' loads, listed with sites 1 and 3), the seventh's body run without them.
    #[test]
    fn the_v_buffer_sites_give_matrix_and_corner_fields() {
        let first = table()
            .iter()
            .take_while(|item| item.hash != 0x6d7f_e774_5ab9_c6d8)
            .map(|item| item.sites.len())
            .sum::<usize>();
        let vbuffer = table()
            .iter()
            .find(|item| item.hash == 0x6d7f_e774_5ab9_c6d8)
            .expect("the V-buffer's entry");
        assert_eq!(vbuffer.sites.len(), 7);
        for item in &vbuffer.sites[..6] {
            assert!(item.body.is_some() && !item.opaque_query() && item.extended_fields());
            assert_eq!(item.flags, CULL_BACK_FACING_TRIANGLES);
            assert_eq!(item.mask, mask_s(52));
            assert_eq!(item.committed_field_count(), EXTENDED_FIELD_REGS);
            // (no body is run once per instance: the 64-bit form)
            assert!(
                item.bottom.is_none()
                    && item
                        .body
                        .as_ref()
                        .is_some_and(|this_body| this_body.scalars.is_empty())
            );
            assert!(meanings_check(item).is_ok());
        }
        assert!(vbuffer.sites[4].loads.is_empty() && vbuffer.sites[5].loads.is_empty());
        let synthetic = Synthetic {
            kind: Kind::Committed,
            site: first as u32 + 4,
            spare: 82,
            fields: 88,
        };
        assert_eq!(
            synthetic.committed_fields().len(),
            usize::from(EXTENDED_FIELD_REGS)
        );
        assert!(has_body(first + 4) && has_bodies(0x6d7f_e774_5ab9_c6d8));
        let latest = &vbuffer.sites[6];
        assert!(latest.body.is_some() && !latest.opaque_query() && !latest.extended_fields());
        assert_eq!(latest.committed_field_count(), FIELD_REGS);
        for (left, right) in [(1, 4), (3, 5)] {
            assert_eq!(vbuffer.sites[left].group, &[right]);
            assert_eq!(vbuffer.sites[right].group, &[left]);
        }
        // (the shared spares, a block of 26 for each of sites 0 and 2 and the two groups,
        // none for site 6, which lists no committed loads)
        let (fields, n) = spares_of(vbuffer.sites, 100).unwrap();
        assert_eq!(n, SHARED_SPARES + 4 * EXTENDED_FIELD_REGS);
        assert_eq!((fields[1], fields[3]), (fields[4], fields[5]));
        assert_eq!(fields[6], 100 + CANDIDATE_FIELDS);
        // (no other entry's site asks for them but the ray-binning V-buffer's, 6d7f's sites 1,
        // 3 and 6 without the far structure: `the_ray_binning_v_buffer_sites_are_6d7f_s`; the
        // 32-bit V-buffers': `the_32_bit_v_buffer_sites`; and the deferred gathers' lone queries
        // without a body, wave32 and wave64:
        // `a_query_without_a_body_lists_field_loads_only_with_extended_fields`; the distant LOD
        // light's four lone queries, which give the instance; the closest-depth rays' lone query,
        // which gives the hit kind)
        const EXTENDED: [u64; 12] = [
            0x6d7f_e774_5ab9_c6d8,
            0x41d9_4341_5588_0e8a,
            0x0fa0_a1fc_b90a_8d21,
            0x08e5_0a38_1bf0_a55d,
            0x381e_f164_94cc_782d,
            0x8e5d_070d_8d47_93ea,
            0x645f_9200_02a6_a43f,
            0x47c4_6db3_87f3_0d7e,
            0xc446_97c4_f620_d86e,
            0xbe1e_7049_f0bd_75d0,
            0xb0f7_1128_0e29_8008,
            0x0273_7aba_304c_298a,
        ];
        let others = table()
            .iter()
            .filter(|item| !EXTENDED.contains(&item.hash))
            .flat_map(|item| item.sites.iter());
        assert!(others.clone().all(|another| !another.extended_fields()
            && (another.body.is_none() || !another.opaque_query())));
        // (an instance mask from a scalar: the V-buffers' and caf96a3229145fa6's, s41)
        let collision = table()
            .iter()
            .find(|item| item.hash == 0xcaf9_6a32_2914_5fa6)
            .expect("caf96a3229145fa6's entry");
        assert!(
            collision
                .sites
                .iter()
                .all(|this_site| this_site.mask == mask_s(41))
        );
        assert!(
            others
                .clone()
                .filter(|another| !collision
                    .sites
                    .iter()
                    .any(|this_site| std::ptr::eq(this_site, *another)))
                .all(|another| another.mask & MASK_SGPR == 0)
        );
        assert_eq!(Field::ObjectToWorld(0).slot(), Some(5));
        assert_eq!(Field::ObjectToWorld(11).slot(), Some(16));
        assert_eq!(Field::TriangleVertex(0).slot(), Some(17));
        assert_eq!(Field::TriangleVertex(8).slot(), Some(25));
        assert_eq!(Field::TriangleOrder.slot(), None);
        assert_eq!(Field::TriangleOrder.constant(), 0x09);
        assert_eq!(Field::Scale.constant(), 0);
        let this_synthetic = Synthetic {
            kind: Kind::Query,
            site: first as u32,
            spare: 82,
            fields: 88,
        };
        assert_eq!(
            this_synthetic.committed_fields().len(),
            usize::from(EXTENDED_FIELD_REGS)
        );
        assert_eq!(this_synthetic.committed_fields().last(), Some(&Reg::V(113)));
        let this_synthetic = Synthetic {
            kind: Kind::Query,
            site: first as u32 + 6,
            spare: 82,
            fields: 88,
        };
        assert_eq!(
            this_synthetic.committed_fields().len(),
            usize::from(FIELD_REGS)
        );
    }

    /// The screen probes without a far structure ask for what f22a's matching walks do: its
    /// site 2 (a record-tested body, committed instance and triangle fields after X) as site 0,
    /// its sites 4 and 5 (every triangle non-opaque, a back face commits) as sites 1 and 2.
    #[test]
    fn the_screen_probe_sites_are_f22a_without_its_far_structure() {
        let record = |digest: u64| {
            table()
                .iter()
                .find(|item| item.hash == digest)
                .expect("the screen probes' entry")
        };
        let (probes, far) = (record(0x9ac4_b1d1_24bf_5473), record(0xf22a_76fc_b967_ee59));
        assert_eq!(probes.sites.len(), 3);
        for (s, f) in probes
            .sites
            .iter()
            .zip([&far.sites[1], &far.sites[3], &far.sites[4]])
        {
            assert!(
                s.body.is_some() && !s.opaque_query() && s.group.is_empty() && s.bottom.is_none()
            );
            assert_eq!(
                (s.flags, s.lane_flags, s.mask),
                (f.flags, f.lane_flags, f.mask)
            );
            assert!(matches!(s.tmin, Tmin::Const(t) if t == 0.0));
            let meanings = |site: &Site| {
                site.outputs
                    .iter()
                    .map(|output| output.1)
                    .collect::<Vec<_>>()
            };
            assert_eq!(meanings(s), meanings(f));
            let fields = |l: &[(usize, Field)]| l.iter().map(|item| item.1).collect::<Vec<_>>();
            assert_eq!(fields(s.loads), fields(f.loads));
            let (b, fb) = (s.body.as_ref().unwrap(), f.body.as_ref().unwrap());
            assert_eq!(b.commit, fb.commit);
            let kinds = |c: &[(u8, Meaning)]| c.iter().map(|item| item.1).collect::<Vec<_>>();
            assert_eq!(kinds(b.candidates), kinds(fb.candidates));
            assert_eq!(fields(b.loads), fields(fb.loads));
            assert!(b.scalars.is_empty());
            assert!(meanings_check(s).is_ok());
        }
        assert_eq!(probes.sites[0].flags, CULL_BACK_FACING_TRIANGLES);
        assert_eq!(probes.sites[0].mask, 0xda);
        assert_eq!(
            probes.sites[0].body.as_ref().unwrap().commit,
            Commit::Eq(u32::MAX)
        );
        for item in &probes.sites[1..] {
            assert_eq!((item.flags, item.mask), (FORCE_NON_OPAQUE, 0xff));
            assert_eq!(item.body.as_ref().unwrap().commit, Commit::Ne(0xfe));
            assert!(item.loads.is_empty());
        }
        // (sites 1 and 2 trace one view, loaded once before site 1; site 0 another)
        assert_eq!(probes.sites[1].view, probes.sites[2].view);
        assert_ne!(probes.sites[0].view, probes.sites[1].view);
        // (the shared spares and one committed block, for site 0's loads)
        let (_, n) = spares_of(probes.sites, 100).unwrap();
        assert_eq!(n, SHARED_SPARES + FIELD_REGS);
        assert!(has_bodies(0x9ac4_b1d1_24bf_5473));
    }

    /// The wave64 screen probes are the wave32 ones in other registers: f76a's sites are 9ac4's
    /// and d5f6's are f22a's (their flags, masks, t min, meanings, fields, commits and groups,
    /// and which of them trace one view), and each Shared program, whose code differs from its
    /// Mixed twin's only in the two salt words at 0x0 and 0xc, has its twin's sites.
    #[test]
    fn the_wave64_screen_probe_sites_are_9ac4_s_and_f22a_s() {
        let record = |digest: u64| {
            table()
                .iter()
                .find(|item| item.hash == digest)
                .expect("a screen probes' entry")
        };
        let shape = |entry: &Entry| {
            let fields = |l: &[(usize, Field)]| l.iter().map(|item| item.1).collect::<Vec<_>>();
            let kinds = |c: &[(u8, Meaning)]| c.iter().map(|item| item.1).collect::<Vec<_>>();
            let sites: Vec<String> = entry
                .sites
                .iter()
                .map(|this_site| {
                    let this_body = this_site.body.as_ref().expect("a body");
                    let content = (
                        this_body.commit,
                        kinds(this_body.candidates),
                        fields(this_body.loads),
                        this_body.scalars.len(),
                    );
                    let site = (
                        this_site.flags,
                        this_site.lane_flags,
                        this_site.mask,
                        this_site.tmin,
                        this_site.bottom,
                        this_site.group,
                    );
                    format!(
                        "{site:?} {:?} {:?} {content:?}",
                        kinds(this_site.outputs),
                        fields(this_site.loads)
                    )
                })
                .collect();
            let one_view = |this_site: &Site| {
                entry
                    .sites
                    .iter()
                    .map(|item| this_site.view == item.view)
                    .collect::<Vec<_>>()
            };
            let views: Vec<Vec<bool>> = entry.sites.iter().map(one_view).collect();
            (sites, views, entry.unread)
        };
        assert_eq!(
            shape(record(0xf76a_be01_1ea6_78b3)),
            shape(record(0x9ac4_b1d1_24bf_5473))
        );
        assert_eq!(
            shape(record(0xd5f6_125b_5272_3fc9)),
            shape(record(0xf22a_76fc_b967_ee59))
        );
        let twins = [
            (0x0f93_82de_7390_1605, 0xf76a_be01_1ea6_78b3),
            (0xca91_c139_2fd0_98a4, 0xd5f6_125b_5272_3fc9),
        ];
        for (twin, of) in twins {
            let (left, right) = (record(twin), record(of));
            assert_eq!(format!("{:?}", left.sites), format!("{:?}", right.sites));
            assert_eq!(left.unread, right.unread);
        }
    }

    /// The ray-binning V-buffer's entry is 6d7f's sites 1, 3 and 6 (their walks in other
    /// registers, without the far structure): two alpha-tested queries on the two paths of s6,
    /// a group whose loads (after each X and at their join) are listed with site 0, and the
    /// third view's query, whose body keeps the nearest front face.
    #[test]
    fn the_ray_binning_v_buffer_sites_are_6d7f_s() {
        let first = table()
            .iter()
            .take_while(|item| item.hash != 0x41d9_4341_5588_0e8a)
            .map(|item| item.sites.len())
            .sum::<usize>();
        let binning = table()
            .iter()
            .find(|item| item.hash == 0x41d9_4341_5588_0e8a)
            .expect("the ray-binning V-buffer's entry");
        let vbuffer = table()
            .iter()
            .find(|item| item.hash == 0x6d7f_e774_5ab9_c6d8)
            .expect("the V-buffer's entry");
        assert_eq!(binning.sites.len(), 3);
        let fields = |l: &[(usize, Field)]| l.iter().map(|item| item.1).collect::<Vec<_>>();
        let meanings = |l: &[(u8, Meaning)]| l.iter().map(|item| item.1).collect::<Vec<_>>();
        for (k, of) in [(0, 1), (1, 3), (2, 6)] {
            let (s, v) = (&binning.sites[k], &vbuffer.sites[of]);
            assert!(meanings_check(s).is_ok());
            assert!(s.bottom.is_none() && !s.opaque_query());
            assert!(s.flags == v.flags && matches!(s.tmin, Tmin::Const(t) if t == 0.0));
            assert_eq!(meanings(s.outputs), meanings(v.outputs));
            let (second, w) = (s.body.as_ref().unwrap(), v.body.as_ref().unwrap());
            assert_eq!(
                (
                    second.commit,
                    meanings(second.candidates),
                    fields(second.loads)
                ),
                (w.commit, meanings(w.candidates), fields(w.loads))
            );
            assert!(second.scalars.is_empty());
        }
        let (left, right) = (&binning.sites[0], &binning.sites[1]);
        assert!(
            left.mask == mask_s(40) && right.mask == mask_s(40) && binning.sites[2].mask == 0xff
        );
        assert_eq!((left.group, right.group), (&[1][..], &[0][..]));
        assert!(right.loads.is_empty() && left.extended_fields() && right.extended_fields());
        // (each walk's loads after its X, then the join's base and primitive: 6d7f's site 1's)
        assert_eq!(left.loads.len(), 32);
        let later = fields(&left.loads[..15]);
        assert_eq!(later, fields(&left.loads[15..30]));
        assert_eq!(
            [later, fields(&left.loads[30..])].concat(),
            fields(vbuffer.sites[1].loads)
        );
        assert_eq!(
            (left.loads[6], left.loads[7]),
            ((0x1f34, Field::Scale), (0x1f3c, Field::TriangleOrder))
        );
        // (one block of 26 for the group; the third writes into the shared candidate fields)
        let latest = &binning.sites[2];
        assert!(!latest.extended_fields() && latest.committed_field_count() == FIELD_REGS);
        let (spares, n) = spares_of(binning.sites, 100).unwrap();
        assert_eq!(n, SHARED_SPARES + EXTENDED_FIELD_REGS);
        assert_eq!(
            (spares[0], spares[1], spares[2]),
            (
                100 + SHARED_SPARES,
                100 + SHARED_SPARES,
                100 + CANDIDATE_FIELDS
            )
        );
        // (two structure views: table +0x80 for the group, +0xe0 for the third)
        let views: Vec<_> = (0..3)
            .map(|index| view_slot((first + index) as u32))
            .collect();
        assert_eq!(views, [Some(0), Some(0), Some(1)]);
        assert!((0..3).all(|index| has_body(first + index)));
        assert_eq!(
            counter_site(first + 2),
            Some((0x41d9_4341_5588_0e8a, 2, 3, 0x4d20))
        );
    }
}
