//! The offline batch: every shader found goes through the translator, and
//! what it cannot handle yet is tallied (decision 0003).

use crate::default_paths;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use velo_shader::UsedResource;
use velo_shader::spill;
use velo_tracy::ON;

use anyhow::Result;
use velo_shader::emit::host::{self, Host};
use velo_shader::emit::{self, validator::Validator};
use velo_shader::structure::{self, Atom, LaneExit};
use velo_shader::{
    Container, FourCC, HwStage, NativeProgram, RootType, ShaderError, ir, native_programs,
};
use velo_shader::{io, resource};

use crate::shader::{MAX_FILE, Source, sources};
use velo_hle::modules::d3d12x::shader_replace;

#[derive(Default)]
struct Tally {
    containers: usize,
    duplicates: usize,
    programs: usize,
    translated: usize,
    instructions: usize,
    structured: usize,
    vector: usize,
    guarded: usize,
    /// Guards that read a mask the pass cannot see into.
    opaque: usize,
    lane_branches: usize,
    uniform_branches: usize,
    tracked: usize,
    loaded: usize,
    built: usize,
    constant: usize,
    /// Descriptors and scalar accesses with a computed address term.
    dynamic: usize,
    scalar: usize,
    used: usize,
    /// Used-resource entries whose root parameter no descriptor traces
    /// to, by resource and root type.
    untraced_used: BTreeMap<String, usize>,
    /// Root parameters descriptors trace to that no used entry names.
    unlisted: usize,
    /// Vertex and pixel programs, and those whose I/O was raised.
    io_programs: usize,
    io_raised: usize,
    interpolated: usize,
    vertex_values: usize,
    /// Exports by target kind.
    exports: BTreeMap<&'static str, usize>,
    /// Exports still packed as f16 pairs after the export patch.
    compressed: usize,
    /// Vertex and pixel programs every earlier stage handled, and how far
    /// emission got with them.
    emit_programs: usize,
    emitted: usize,
    validated: usize,
    pipelines: usize,
    /// The same for compute programs.
    cs_programs: usize,
    cs_emitted: usize,
    cs_validated: usize,
    cs_pipelines: usize,
    /// The same for mesh programs.
    ms_programs: usize,
    ms_emitted: usize,
    ms_validated: usize,
    ms_pipelines: usize,
    /// Programs whose code was replaced by our own (`shader_replace`).
    replaced: usize,
    /// Pixel programs emitted whose killed lanes go on with their quad, their kills (a quad
    /// without a live lane leaves there; every lane goes on), and those translated with
    /// killed lanes leaving at the kill, as before (`structure::without_live_quads`).
    live_quads: usize,
    live_quad_kills: [usize; 2],
    live_quads_before: usize,
    /// Compute programs emitted as console waves in two host waves that meet around their LDS
    /// accesses (`emit::HostShader::lds_meetings`), and their meetings made and left out.
    lds_split: usize,
    lds_meetings: [usize; 2],
    /// Reason → programs stopped by it, and the first one.
    failed: BTreeMap<String, (usize, String)>,
    /// With `--list`: one line per program and outcome.
    list: bool,
    lines: Vec<String>,
}

impl Tally {
    fn fail(&mut self, reason: String, example: impl FnOnce() -> String) {
        if self.list {
            let example_result = example();
            self.lines.push(format!("{example_result}  {reason}"));
            self.failed.entry(reason).or_insert((0, example_result)).0 += 1;
            return;
        }
        self.failed
            .entry(reason)
            .or_insert_with(|| (0, example()))
            .0 += 1;
    }

    fn merge(&mut self, tally: Tally) {
        self.containers += tally.containers;
        self.duplicates += tally.duplicates;
        self.programs += tally.programs;
        self.translated += tally.translated;
        self.instructions += tally.instructions;
        self.structured += tally.structured;
        self.vector += tally.vector;
        self.guarded += tally.guarded;
        self.opaque += tally.opaque;
        self.lane_branches += tally.lane_branches;
        self.uniform_branches += tally.uniform_branches;
        self.tracked += tally.tracked;
        self.loaded += tally.loaded;
        self.built += tally.built;
        self.constant += tally.constant;
        self.dynamic += tally.dynamic;
        self.scalar += tally.scalar;
        self.used += tally.used;
        for (k, n) in tally.untraced_used {
            *self.untraced_used.entry(k).or_default() += n;
        }
        self.unlisted += tally.unlisted;
        self.io_programs += tally.io_programs;
        self.io_raised += tally.io_raised;
        self.interpolated += tally.interpolated;
        self.vertex_values += tally.vertex_values;
        self.compressed += tally.compressed;
        self.emit_programs += tally.emit_programs;
        self.emitted += tally.emitted;
        self.validated += tally.validated;
        self.pipelines += tally.pipelines;
        self.cs_programs += tally.cs_programs;
        self.cs_emitted += tally.cs_emitted;
        self.cs_validated += tally.cs_validated;
        self.cs_pipelines += tally.cs_pipelines;
        self.ms_programs += tally.ms_programs;
        self.ms_emitted += tally.ms_emitted;
        self.ms_validated += tally.ms_validated;
        self.ms_pipelines += tally.ms_pipelines;
        self.replaced += tally.replaced;
        self.live_quads += tally.live_quads;
        self.live_quad_kills[0] += tally.live_quad_kills[0];
        self.live_quad_kills[1] += tally.live_quad_kills[1];
        self.live_quads_before += tally.live_quads_before;
        self.lds_split += tally.lds_split;
        self.lds_meetings[0] += tally.lds_meetings[0];
        self.lds_meetings[1] += tally.lds_meetings[1];
        for (k, n) in tally.exports {
            *self.exports.entry(k).or_default() += n;
        }
        self.lines.extend(tally.lines);
        for (reason, (n, example)) in tally.failed {
            self.failed.entry(reason).or_insert((0, example)).0 += n;
        }
    }
}

/// The optional checks after emission, one set per thread.
struct Checks {
    validator: Option<Validator>,
    host: Option<(Host, emit::HostShader)>,
}

pub fn run(
    paths: Vec<PathBuf>,
    validate: bool,
    pipelines: bool,
    list: bool,
    tasks: Option<usize>,
) -> Result<()> {
    let paths = default_paths(paths)?;
    // As the layer does, with our replacements (`shader_replace`).
    shader_replace::open().map_err(anyhow::Error::msg)?;
    // `VELO_HOST_MAX_WAVE=32`: translate as for a host whose waves have
    // at most 32 lanes (as the runtime does on such a card).
    if let Some(n) = env::var("VELO_HOST_MAX_WAVE")
        .ok()
        .and_then(|value| value.parse().ok())
    {
        emit::set_host_max_wave(n);
    }
    let library = validate.then(Validator::default_path).flatten();
    if validate {
        Validator::load(library.as_deref()).map_err(anyhow::Error::msg)?;
        println!(
            "validator    {}",
            library
                .as_ref()
                .map_or("dxil.dll".into(), |this_library| this_library
                    .display()
                    .to_string())
        );
    }
    if pipelines {
        Host::new().map_err(anyhow::Error::msg)?;
    }
    let threads =
        tasks.unwrap_or_else(|| thread::available_parallelism().map_or(4, |value| value.get()));
    let visited = Mutex::new(HashSet::new());
    let total = Mutex::new(Tally::default());
    for root in &paths {
        for record in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !record.file_type().is_file()
                || record.metadata().map_or(0, |value| value.len()) > MAX_FILE
            {
                continue;
            }
            let Ok(payload) = fs::read(record.path()) else {
                continue;
            };
            let tasks = sources(&payload);
            let following = AtomicUsize::new(0);
            let named = AtomicUsize::new(0);
            thread::scope(|s| {
                for _ in 0..threads.min(tasks.len()) {
                    s.spawn(|| {
                        if ON {
                            let add = named.fetch_add(1, Ordering::Relaxed);
                            velo_tracy::thread_name(&format!("velo-translate-{add}"));
                        }
                        let mut tally = Tally {
                            list,
                            ..Tally::default()
                        };
                        let mut checks = Checks {
                            validator: validate
                                .then(|| Validator::load(library.as_deref()).ok())
                                .flatten(),
                            host: pipelines
                                .then(|| {
                                    Host::new()
                                        .ok()
                                        .map(|this_host| (this_host, host::stub_ps()))
                                })
                                .flatten(),
                        };
                        while let Some(task) = tasks.get(following.fetch_add(1, Ordering::Relaxed))
                        {
                            translate(task, record.path(), &visited, &mut tally, &mut checks);
                        }
                        lock(&total).merge(tally);
                    });
                }
            });
        }
    }
    let nested = total
        .into_inner()
        .unwrap_or_else(|error| error.into_inner());
    println!(
        "containers   {} ({} duplicates skipped)",
        nested.containers, nested.duplicates
    );
    println!(
        "programs     {} translated of {} ({} IR instructions)",
        nested.translated, nested.programs, nested.instructions
    );
    println!(
        "structured   {} of {} ({} vector instructions, {} guarded, {} on opaque masks; \
         branches {} per lane, {} uniform)",
        nested.structured,
        nested.translated,
        nested.vector,
        nested.guarded,
        nested.opaque,
        nested.lane_branches,
        nested.uniform_branches
    );
    println!(
        "resources    {} of {} tracked (descriptors {} loaded, {} built, {} constant; \
         {} scalar accesses; {} with a computed term)",
        nested.tracked,
        nested.translated,
        nested.loaded,
        nested.built,
        nested.constant,
        nested.scalar,
        nested.dynamic
    );
    println!(
        "  used-resource entries {}: {} not traced {:?}; {} traced parameters not listed",
        nested.used,
        nested.untraced_used.values().sum::<usize>(),
        nested.untraced_used,
        nested.unlisted
    );
    println!(
        "I/O          {} of {} vertex and pixel programs raised ({} interpolations, \
         {} vertex values; exports {:?}, {} still f16 pairs)",
        nested.io_raised,
        nested.io_programs,
        nested.interpolated,
        nested.vertex_values,
        nested.exports,
        nested.compressed
    );
    println!(
        "DXIL         {} emitted of {} vertex and pixel programs; {} validated, {} pipelines",
        nested.emitted, nested.emit_programs, nested.validated, nested.pipelines
    );
    println!(
        "             {} emitted of {} compute programs; {} validated, {} pipelines",
        nested.cs_emitted, nested.cs_programs, nested.cs_validated, nested.cs_pipelines
    );
    println!(
        "             {} emitted of {} mesh programs; {} validated, {} pipelines",
        nested.ms_emitted, nested.ms_programs, nested.ms_validated, nested.ms_pipelines
    );
    println!(
        "live quads   {} pixel programs whose killed lanes go on with their quad ({} kills a quad \
         without a live lane leaves at, {} every lane goes on past; listed with --list); {} \
         translated with them leaving at the kill, as before",
        nested.live_quads,
        nested.live_quad_kills[0],
        nested.live_quad_kills[1],
        nested.live_quads_before
    );
    println!(
        "LDS meetings {} compute programs whose console waves are two host waves meeting around their \
         LDS accesses: {} meetings made, {} left out where no LDS write lies since they met (listed with --list)",
        nested.lds_split, nested.lds_meetings[0], nested.lds_meetings[1]
    );
    let [_, rejected, untranslated] = shader_replace::counts();
    println!(
        "replaced     {} programs by our own code; {rejected} replacements refused, {untranslated} for programs that do not translate",
        nested.replaced
    );
    let mut lines = nested.lines;
    lines.sort();
    for text_line in lines {
        println!("{text_line}");
    }
    let mut failed: Vec<_> = nested.failed.into_iter().collect();
    failed.sort_by_key(|(_, (n, _))| Reverse(*n));
    for (reason, (n, example)) in failed {
        println!("  {n:>7}  {reason}  (e.g. {example})");
    }
    Ok(())
}

fn translate(
    source: &Source,
    file_path: &Path,
    visited: &Mutex<HashSet<blake3::Hash>>,
    tally: &mut Tally,
    checks: &mut Checks,
) {
    let example = || format!("{}{}", file_path.display(), source.label());
    let Some(raw_bytes) = source.bytes() else {
        return tally.fail("corrupt record".into(), example);
    };
    // The hash a run's log names the shader by (`hash=` in "first bind",
    // "shader does not translate", "host pipeline refused").
    let hash = blake3::hash(&raw_bytes).to_hex()[..16].to_owned();
    // `VELO_TRANSLATE_ONLY=<hash,hash...>` (each the start of a program's hash): only those
    // programs, for reading one program's translation or its ray-query sites without the
    // minutes the whole set takes.
    static ONLY: OnceLock<Vec<String>> = OnceLock::new();
    let only = ONLY.get_or_init(|| {
        env::var("VELO_TRANSLATE_ONLY")
            .unwrap_or_default()
            .split(',')
            .map(|item| item.trim().to_ascii_lowercase())
            .filter(|item| !item.is_empty())
            .collect()
    });
    if !only.is_empty()
        && !only
            .iter()
            .any(|this_only| hash.starts_with(this_only.as_str()))
    {
        return;
    }
    let _zone = velo_tracy::zone!("translate (offline)", "{hash}");
    let example = || format!("{}{} #{hash}", file_path.display(), source.label());
    tally.containers += 1;
    let Ok(container) = Container::parse(&raw_bytes) else {
        return tally.fail("no DXIL part (SM5 or older)".into(), example);
    };
    let Some(dxil) = container.part(FourCC::DXIL).map(|item| item.data) else {
        return tally.fail("no DXIL part (SM5 or older)".into(), example);
    };
    // `~`: the hash of the code alone; containers that differ only around
    // it are translated once, the others listed as duplicates of it.
    let code = blake3::hash(dxil);
    let code8 = code.to_hex()[..8].to_owned();
    let example = || format!("{} ~{code8}", example());
    if !lock(visited).insert(code) {
        tally.duplicates += 1;
        if tally.list {
            tally.lines.push(format!("{}  duplicate", example()));
        }
        return;
    }
    let programs = match native_programs(dxil) {
        Ok(p) => p,
        Err(error) => return tally.fail(error.to_string(), example),
    };
    translate_programs(&container, &hash, programs, &example, tally, checks);
}

fn translate_programs(
    container: &Container,
    digest: &str,
    programs: Vec<NativeProgram>,
    example: &dyn Fn() -> String,
    tally: &mut Tally,
    checks: &mut Checks,
) {
    for program in programs {
        // A pixel program whose killed lanes go on with their quad and does not translate so:
        // once more with them leaving at the kill, as `emit::translate` does
        // (`structure::without_live_quads`).
        let mut first = Tally {
            list: tally.list,
            ..Tally::default()
        };
        let emitted = translate_program(container, digest, &program, example, &mut first, checks);
        let quads = || {
            spill::build(&program)
                .is_ok_and(|value| !structure::live_quad_sources(&value).is_empty())
        };
        if emitted || !quads() {
            tally.merge(first);
            continue;
        }
        let mut again = Tally {
            list: tally.list,
            ..Tally::default()
        };
        if structure::without_live_quads(|| {
            translate_program(container, digest, &program, example, &mut again, checks)
        }) {
            again.live_quads_before += 1;
            if again.list {
                // (the reason, and where: the example's offset)
                let reason =
                    first
                        .failed
                        .iter()
                        .next()
                        .map_or(String::new(), |(reason, (_, e))| {
                            format!(
                                "{reason}{}",
                                e.rfind(" at 0x").map_or("", |location| &e[location..])
                            )
                        });
                again.lines.push(format!(
                    "{} {:?}  killed lanes leave at the kill, as before (going on with their quad: {reason})",
                    example(),
                    program.stage
                ));
            }
        }
        tally.merge(again);
    }
}

/// [`translate_programs`] of one program: whether it was emitted.
fn translate_program(
    container: &Container,
    digest: &str,
    p: &NativeProgram,
    example: &dyn Fn() -> String,
    tally: &mut Tally,
    checks: &mut Checks,
) -> bool {
    let _zone = velo_tracy::zone!("translate program", "{:?}", p.stage);
    tally.programs += 1;
    let mut emitted = false;
    match spill::build(p) {
        Ok(program) => {
            emit::sites::report_offline(container, p, &program);
            // Listed structure walks as host ray queries, as the layer translates them.
            let program = emit::sites::substituted(container, p, &program).unwrap_or(program);
            tally.translated += 1;
            tally.instructions += program
                .blocks
                .iter()
                .map(|block| block.insts.len())
                .sum::<usize>();
            // Per-lane descriptors are traced on the per-lane form; its
            // failure is listed after the resources' and I/O's.
            let structured = structure::structure(&program);
            let lanes = structured.as_ref().ok();
            let res = match resource::track(&program, &p.layout, p.stage, lanes) {
                Ok(r) => {
                    tally_resources(p, &r, tally);
                    Some(r)
                }
                Err(ShaderError::Unsupported {
                    offset: displacement,
                    what: subject,
                }) => {
                    tally.fail(format!("resources: {subject}"), || {
                        format!("{} {:?} at {displacement:#x}", example(), p.stage)
                    });
                    None
                }
                Err(error) => {
                    tally.fail(error.to_string(), || format!("{} {:?}", example(), p.stage));
                    None
                }
            };
            let graphics = matches!(p.stage, HwStage::Vs | HwStage::Ps);
            let compute = p.stage == HwStage::Cs;
            let mut raised = None;
            if graphics || compute || p.stage == HwStage::Ms {
                tally.io_programs += usize::from(graphics);
                match io::raise(&program, p) {
                    Ok(r) => {
                        if graphics {
                            tally_io(&r, tally);
                        }
                        raised = Some(r);
                    }
                    Err(ShaderError::Unsupported {
                        offset: displacement,
                        what: subject,
                    }) => tally.fail(format!("I/O: {subject}"), || {
                        format!("{} {:?} at {displacement:#x}", example(), p.stage)
                    }),
                    Err(error) => {
                        tally.fail(error.to_string(), || format!("{} {:?}", example(), p.stage))
                    }
                }
            }
            let structured = match structured {
                Ok(this_structured) => {
                    tally_structured(&program, &this_structured, tally);
                    Some(this_structured)
                }
                Err(error) => {
                    let reason = match error {
                        ShaderError::Unsupported { what: subject, .. } => {
                            format!("structure: {subject}")
                        }
                        ShaderError::Isa { reason, .. } => format!("structure: {reason}"),
                        this_error => this_error.to_string(),
                    };
                    tally.fail(reason, || format!("{} {:?}", example(), p.stage));
                    None
                }
            };
            if let (Some(r), Some(i), Some(s)) = (res, raised, structured) {
                let label = || format!("{} {:?}", example(), p.stage);
                *counter(tally, p.stage, 0) += 1;
                match emit::emit(container, p, &program, &s, &i, &r) {
                    Ok(mut shader) => {
                        *counter(tally, p.stage, 1) += 1;
                        emitted = true;
                        // Kills whose killed lanes go on with their quad.
                        let [by_quad, enabled] = emit::live_quads_lowered();
                        if by_quad + enabled > 0 {
                            tally.live_quads += 1;
                            tally.live_quad_kills[0] += by_quad as usize;
                            tally.live_quad_kills[1] += enabled as usize;
                            if tally.list {
                                tally.lines.push(format!(
                                    "{}  killed lanes go on with their quad: {by_quad} kills a quad without a live lane leaves at, {enabled} every lane goes on past",
                                    label()
                                ));
                            }
                        }
                        let [created, left] = shader.lds_meetings;
                        if created + left > 0 {
                            tally.lds_split += 1;
                            tally.lds_meetings[0] += created as usize;
                            tally.lds_meetings[1] += left as usize;
                            if tally.list {
                                tally.lines.push(format!(
                                    "{}  LDS meetings: {created} made, {left} left out",
                                    label()
                                ));
                            }
                        }
                        // As the layer does, our own code in place of
                        // the translation's; the checks below are then of it.
                        let replaced = shader_replace::stage_name(shader.stage)
                            .and_then(|stage| shader_replace::apply(digest, stage, &mut shader));
                        if let Some(file) = replaced {
                            tally.replaced += 1;
                            if tally.list {
                                tally.lines.push(format!(
                                    "{}  replaced by {}",
                                    label(),
                                    file.display()
                                ));
                            }
                        }
                        check(shader, tally, checks, label);
                    }
                    Err(ShaderError::Unsupported {
                        offset: displacement,
                        what: subject,
                    }) => tally.fail(format!("emit: {subject}"), || {
                        format!("{} at {displacement:#x}", label())
                    }),
                    Err(error) => tally.fail(format!("emit: {error}"), label),
                }
            }
        }
        Err(error) => {
            let reason = match error {
                ShaderError::Unsupported { what: subject, .. } => format!("unsupported: {subject}"),
                this_error => this_error.to_string(),
            };
            tally.fail(reason, || format!("{} {:?}", example(), p.stage));
        }
    }
    if !emitted && let Some(stage) = shader_replace::stage_name(p.stage) {
        // As the layer does: a replacement with an interface of its own made from the layout.
        let replaced =
            shader_replace::without_translation(digest, stage, p).and_then(|mut shader| {
                shader_replace::apply(digest, stage, &mut shader).map(|file| (shader, file))
            });
        match replaced {
            Some((shader, file)) => {
                tally.replaced += 1;
                let label = || format!("{} {:?}", example(), p.stage);
                if tally.list {
                    tally.lines.push(format!(
                        "{}  replaced without a translation by {}",
                        label(),
                        file.display()
                    ));
                }
                check(shader, tally, checks, label);
            }
            None => shader_replace::untranslated(digest, stage),
        }
    }
    emitted
}

/// Validates an emitted shader if asked to.
fn check(
    mut shader: emit::HostShader,
    tally: &mut Tally,
    checks: &mut Checks,
    label: impl Fn() -> String,
) {
    if tally.list && !shader.half_views.is_empty() {
        tally.lines.push(format!(
            "{}  moves halves as unsigned integers through table places {:?} ({} accesses)",
            label(),
            shader.half_views,
            shader.half_accesses
        ));
    }
    if tally.list && !shader.slot_views.is_empty() {
        tally.lines.push(format!(
            "{}  takes as a view's slot alone the table entries (table, entry) {:?}",
            label(),
            shader.slot_views
        ));
    }
    if tally.list && shader.root_srvs.contains(&emit::SLOT_SHIFTS) {
        tally
            .lines
            .push(format!("{}  adds raw view shifts (t253)", label()));
    }
    // `VELO_EMIT_DUMP` with `--list`: every emitted shader as a file.
    if tally.list
        && let Ok(folder) = env::var("VELO_EMIT_DUMP")
    {
        let name: String = label()
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        let _ = fs::write(
            format!("{folder}/{}.dxil", &name[name.len().saturating_sub(100)..]),
            &shader.dxil,
        );
    }
    if let Some((h, stub_ps)) = &checks.host {
        let made = match shader.stage {
            HwStage::Vs => h.pipeline(&shader, stub_ps).map(drop),
            HwStage::Cs => h.compute_pipeline(&shader).map(drop),
            HwStage::Ms => h.mesh_pipeline(&shader, stub_ps).map(drop),
            _ => host::stub_vs(&shader).and_then(|vs| h.pipeline(&vs, &shader).map(drop)),
        };
        match made {
            Ok(()) => {
                *counter(tally, shader.stage, 3) += 1;
                if tally.list {
                    tally.lines.push(format!("{}  pipeline created", label()));
                }
            }
            Err(error) => tally.fail(format!("pipeline: {error}"), &label),
        }
    }
    let Some(this_validator) = checks.validator.as_mut() else {
        return;
    };
    match this_validator.validate(&mut shader.dxil) {
        Ok(()) => {
            *counter(tally, shader.stage, 2) += 1;
            if tally.list {
                tally.lines.push(format!("{}  validated", label()));
            }
        }
        Err(contents) => {
            let first = contents
                .lines()
                .find(|text_line| text_line.contains("error"))
                .unwrap_or(contents.lines().next().unwrap_or(""))
                .to_owned();
            if let Ok(folder) = env::var("VELO_EMIT_DUMP") {
                let map_or_result = tally
                    .failed
                    .get(&format!("validator: {first}"))
                    .map_or(0, |value| value.0);
                if map_or_result < 3 {
                    let name = format!(
                        "{folder}/{}_{map_or_result}",
                        first
                            .chars()
                            .filter(char::is_ascii_alphanumeric)
                            .take(40)
                            .collect::<String>()
                    );
                    let _ = fs::write(format!("{name}.dxil"), &shader.dxil);
                    let _ = fs::write(format!("{name}.txt"), format!("{}\n{contents}", label()));
                }
            }
            tally.fail(format!("validator: {first}"), label);
        }
    }
}

/// Emission counts of `stage`'s kind: 0 programs, 1 emitted, 2 validated,
/// 3 pipelines.
fn counter(tally: &mut Tally, stage: HwStage, number: usize) -> &mut usize {
    let [left, right, c, d] = match stage {
        HwStage::Cs => [
            &mut tally.cs_programs,
            &mut tally.cs_emitted,
            &mut tally.cs_validated,
            &mut tally.cs_pipelines,
        ],
        HwStage::Ms => [
            &mut tally.ms_programs,
            &mut tally.ms_emitted,
            &mut tally.ms_validated,
            &mut tally.ms_pipelines,
        ],
        _ => [
            &mut tally.emit_programs,
            &mut tally.emitted,
            &mut tally.validated,
            &mut tally.pipelines,
        ],
    };
    [left, right, c, d].into_iter().nth(number).expect("0 to 3")
}

fn tally_io(r: &io::Io, tally: &mut Tally) {
    tally.io_raised += 1;
    for (_, i) in &r.interps {
        match i {
            io::Interp::Interpolated { .. } => tally.interpolated += 1,
            io::Interp::Vertex { .. } => tally.vertex_values += 1,
            io::Interp::Weighted { .. } => tally.interpolated += 1,
        }
    }
    for export in &r.exports {
        let category = match export.target {
            io::Target::Color(_) => "color",
            io::Target::Depth => "depth",
            io::Target::Null => "null",
            io::Target::Position(_) => "position",
            io::Target::Param { .. } => "param",
            io::Target::Unread => "unread param",
            io::Target::Primitive => "primitive",
            io::Target::PrimitiveParam { .. } => "primitive param",
        };
        *tally.exports.entry(category).or_default() += 1;
        tally.compressed += usize::from(export.compressed);
    }
}

fn tally_resources(p: &NativeProgram, resources: &resource::Resources, tally: &mut Tally) {
    tally.tracked += 1;
    tally.scalar += resources.scalar.len();
    tally.dynamic += resources
        .scalar
        .iter()
        .filter(|this_scalar| this_scalar.1.dynamic.is_some())
        .count();
    let address = |load| {
        resources
            .scalar
            .iter()
            .find(|this_scalar| this_scalar.0 == load)
            .map(|this_scalar| this_scalar.1)
    };
    let mut traced = HashSet::new();
    for leaf in resources
        .descriptors
        .iter()
        .flat_map(|descriptor| descriptor.source.leaves())
    {
        let a = match *leaf {
            resource::Source::Loaded { load, .. } | resource::Source::Fetched { load, .. } => {
                tally.loaded += 1;
                address(load)
            }
            resource::Source::Built { address, .. } => {
                tally.built += 1;
                tally.dynamic += usize::from(address.dynamic.is_some());
                Some(address)
            }
            resource::Source::Constant(_) => {
                tally.constant += 1;
                None
            }
            resource::Source::Phi { .. }
            | resource::Source::Select { .. }
            | resource::Source::Lanes { .. }
            | resource::Source::LanePhi { .. } => {
                unreachable!("leaves are no phis, selects or per-lane choices")
            }
        };
        // Heaps hold dynamic resources, which no used entry lists; code
        // tables are no root parameter.
        if let Some(a) = a
            && a.param != resource::CODE
            && !matches!(
                p.layout[a.param].root,
                RootType::ResourceHeap | RootType::SamplerHeap
            )
        {
            traced.insert(p.layout[a.param].user_data);
        }
    }
    // Root constants are listed as a CBV, read straight from the SGPRs.
    traced.extend(
        resources
            .params
            .iter()
            .map(|&(_, parameter, _)| &p.layout[parameter])
            .filter(|item| item.root == RootType::Constants)
            .map(|item| item.user_data),
    );
    let listed: HashSet<u8> = p.used.iter().map(|this_used| this_used.user_data).collect();
    tally.used += p.used.len();
    // Immediate samplers are literals in the code: the distinct sampler
    // values (decoded) are matched against the listed entries, which do not
    // say which value is whose.
    let mut values: Vec<emit::StaticSampler> = Vec::new();
    for descriptor in resources
        .descriptors
        .iter()
        .filter(|descriptor| descriptor.role == resource::Role::Sampler)
    {
        for leaf in descriptor.source.leaves() {
            if let resource::Source::Constant(data_words) = leaf
                && let Ok(w) = <[u32; 4]>::try_from(&data_words[..data_words.len().min(4)])
            {
                let from_words_result = emit::StaticSampler::from_words(w);
                if !values.contains(&from_words_result) {
                    values.push(from_words_result);
                }
            }
        }
    }
    // Engines often declare equal samplers at several registers, so equal
    // values may stand for several entries, but never more values than
    // entries.
    let immediate = p
        .used
        .iter()
        .filter(|this_used| this_used.root == RootType::ImmediateSampler)
        .count();
    let samplers_match = !values.is_empty() && values.len() <= immediate;
    let matched = |used_resource: &&UsedResource| {
        if used_resource.root == RootType::ImmediateSampler {
            samplers_match
        } else {
            traced.contains(&used_resource.user_data)
        }
    };
    for item in p.used.iter().filter(|this_used| !matched(this_used)) {
        *tally
            .untraced_used
            .entry(format!("{:?} via {:?}", item.kind, item.root))
            .or_default() += 1;
    }
    tally.unlisted += traced.difference(&listed).count();
}

fn tally_structured(
    program: &ir::Program,
    this_structured: &structure::Structured,
    tally: &mut Tally,
) {
    tally.structured += 1;
    for (block, guards) in program.blocks.iter().zip(&this_structured.guards) {
        tally.vector += block
            .insts
            .iter()
            .filter(|instruction| instruction.read(ir::Reg::S(ir::EXEC)).is_some())
            .count();
        for &item in guards.iter().flatten() {
            tally.guarded += 1;
            let support = this_structured.bools.support(item);
            tally.opaque += usize::from(support.iter().any(|a| matches!(a, Atom::Opaque(..))));
        }
    }
    for exit in &this_structured.exits {
        if let LaneExit::Branch { when, .. } = *exit {
            if this_structured
                .bools
                .support(when)
                .iter()
                .all(|a| matches!(a, Atom::Uniform(_)))
            {
                tally.uniform_branches += 1;
            } else {
                tally.lane_branches += 1;
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|error| error.into_inner())
}
