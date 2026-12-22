# Ray-tracing programs: adding one without shipping a shader

The translator reads compute programs from a local shader archive. Each supported program has
an entry that records its traversal offsets, register numbers, and field meanings. The
translator checks the entry against the program before substituting its traversals.

## 1. What an entry is

The console's ray-tracing programs walk the acceleration structure themselves: a loop around a
node test instruction (`image_bvh64_intersect_ray`, or `image_bvh_intersect_ray` twice in the
32-bit form). A host card cannot run that loop on its own structures, so the translator
replaces each such loop (a **site**) with a `RayQuery` and hands the code after it the values it
expects. To do that it must know, per site:

| Field | Meaning |
|---|---|
| `entry`, `exit` | Where the walk is entered (E) and where it leaves to (X). |
| `test`, `bottom` | The node test. `bottom`: the second test of the 32-bit form, else `None`. |
| `ray` | Seven registers: t max, origin x y z, direction x y z (`ray_s(n)`: a scalar). |
| `view`, `roots` | The load of the structure's view (`heap(off)`: from the view heap) and of its root pointer. |
| `flags`, `lane_flags` | Constant ray flags, and a register holding more per lane. |
| `mask` | The instance mask (`mask_s(n)`: held in a scalar). |
| `tmin` | `Tmin::Const(x)` or the register the walk compares t against. |
| `outputs` | Registers the walk leaves for the code after X, each with a `Meaning` (`Hit`, `Instance`, `CommittedTOrEntry`, `HitKind`, `BaryI`, `BaryJ`, `Zero`, `Stack`, ...). |
| `loads` | Loads after X that read the committed hit's record, each with the `Field` it reads (`Base`, `Geometry`, `Primitive`, `InstanceId`, ...). |
| `body` | Where the walk runs title code per candidate (alpha test): its range `c`..`j`, the decision register and the value that commits, what the body is given (`candidates`, `scalars`) and its own `loads`. `None`: no such code. |
| `group` | Other sites whose committed registers meet this one's at a join. |

And per program: `unread` and `own_lanes` (assertions, see section 5) and `unrolled` (loops
after the walks to take pass by pass).

The meanings are defined in `crates/velo-shader/src/emit/sites.rs` (`Site`, `Body`, `Meaning`,
`Field`); the 64 entries of the reference shader set are in `sites/table/<hash>.rs`.

## 2. Entry verification

`check_all` (`sites.rs`) proves an entry against the program before anything is replaced: the
walk is the loop it says, nothing outside the listed outputs escapes it, every load through a
structure pointer is listed, the body is closed, the lanes agree. An entry it refuses is not
used and the program keeps its own traversal ("translated with its walks").

Review ray flags, the instance mask, field meanings, and the selected heap view against the
source program. Use a visual check for those values (section 6).

## 3. The finder writes the entry

    velo sites <shader-archive> --out <folder>

runs the site finder (`sites/derive.rs`) over every program, prints one line per program with a
node test, and writes each entry the checker accepts to `<folder>\<hash>.sites`. Without
`--out` the folder is `sites` in velo's data folder.

    sites b0f711280e298008: ACCEPTED, 4 sites
    sites 0123456789abcdef: REFUSED: structure memory: an unlisted access at 0x1334

- Programs velo's table already lists are checked but not written; `--listed` writes them too.
- `--only <hash,hash>` (the start of a hash is enough) limits the run. The whole archive takes
  about five minutes.
- A refusal leaves `<hash>.refused.txt` with the reason.

On the reference shader set the finder's entry is accepted for all 64 ray-tracing programs (46
identical to the hand-made entry, 16 the same but for registers no lane reads, 2 that differ
only in a deliberate `own_lanes`). A new title build or a mod's shader is where it will meet
forms it has not seen.

## 4. When the finder is refused

    velo sites <shader-archive> --out <folder> --only <hash> --verbose
    velo sites <shader-archive> --out <folder> --dump <whole hash> --listed

`--verbose` prints every line of the finder's reading (`RT-DERIVE <hash>: ...`): the sites
found, each query's flags, mask and t min with what it saw, the commit's registers, the field
loads, then the checker's verdict. `--dump` adds the native instructions before (`-`), inside
(`W`) and after (`X`) each walk (`RT-DUMP`). The dump is the title's code: it stays on your
computer.

Then either:

1. **Fix the entry by hand.** Copy the finder's text (the `entry:` lines of `--verbose`, or a
   similar program's file from `sites/table/`), save it as `<folder>\<hash>.sites`, edit the
   field the refusal names. A `.sites` file and a table file are one format: flag names, lists
   over several lines and comments are all read.
2. **Teach the finder.** Run it against the 64 listed programs to measure coverage before
   adding the rule (section 7).

## 5. Check an entry

    velo sites <shader-archive> --out <folder> --check [--alone] [--only <hash>]

translates with the folder's entries and validates the result:

    RT-LOCAL b0f711280e298008: 4 sites read from ...\b0f711280e298008.sites
    RT-HOST b0f711280e298008: 4 sites as host ray queries, in place of the walks

`RT-HOST ...: translated with its walks: <why>` is the checker's refusal. `--alone` sets velo's
own table aside so that a file for a listed program is the one used.

Two fields are **assertions** the checker takes on trust, and the finder says when it makes
one (comments at the top of the file):

- `unread`: a register that is both an output and a candidate is not read after X.
- `own_lanes`: a first-lane read inside a body is each lane's own value on the host.

Read the code around the offsets they name before accepting them.

## 6. Run it

Set `VELO_SITES_LOCAL=<folder>` to load local entries at runtime. Each entry is
checked again at translation and contributes to its program's shader cache key. The runtime
logs the local load and substitution verdicts.

- `RT-LOCAL` / `RT-HOST` as above;
- `dispatch: dropped, its shader reads positions ...`: the host side lacks what the program
  reads (the positions' pool or a structure view);
- Missing reflections or shadow artifacts can come from flags, the mask, or a field meaning.

Look at what the program draws with and without it: reflections for missing objects (instance
mask, cull flags), shadows for leaks or acne (t min, first-hit flag), foliage and fences (the
body's alpha test and its loads).

Both traversal forms abort after 4,095 candidates and retain the committed hit. Heap queries
require a valid acceleration-structure marker before tracing. The triangle-only traversal
flag is enabled by default. Set `VELO_RT_SKIP_PROCEDURAL=0` for debugging procedural geometry.

On devices with shader model 6.10, queries that need triangle corners fetch them from the
acceleration structure. Shader model 6.6 translations read the host positions pool. Set
`VELO_SM_6_10=0` to select the pool path on a device that supports the native fetch.

## 7. Into the build

1. Put the file in `crates/velo-shader/src/emit/sites/table/<hash>.rs` and add its
   `include!` line to `sites/table.rs`. Start the file with a comment that says what the
   program is and how each field was read (the existing files show the form).
2. `cargo test --release -p velo-shader --lib sites::` (the table's files must read back as
   their entries; the checks on the table as a whole).
3. Measure the finder against the table: `VELO_SITES_DERIVE=1 velo translate <shader-archive> --list`,
   and count `check: the entry as found: ACCEPTED` and the `equal:` lines. A finder change
   that lowers either number for a listed program is a regression.
4. `velo translate <shader-archive> --list --validate` with an empty replacements folder: every compute
   program must still validate.
5. Record any new runtime switch in `docs/environment-variables.md`.

## 8. Programs that are not ray tracing

A program that needs no traversal but translates wrongly is fixed by a rule keyed on its hash
(`crates/velo-shader/src/emit/by_hash/`), not by a replacement shader. The rules are data like
the entries: read by the translator, applied to the user's own copy, part of that program's
cache key. See `by_hash.rs` for the available rule types.

## Switches

`velo sites` sets these; they can be set by hand for `velo translate` (finder switches) or the runtime (local overrides): `VELO_SITES_DERIVE`, `VELO_SITES_WRITE`,
`VELO_SITES_WRITE_LISTED`, `VELO_SITES_LOCAL`, `VELO_SITES_LOCAL_ONLY`,
`VELO_SITES_DERIVE_DUMP`, `VELO_SITES_DERIVE_DUMP_AFTER`, `VELO_TRANSLATE_ONLY`.

The table format, initial entries, and finder incorporate upstream work under GPL-3.0.
