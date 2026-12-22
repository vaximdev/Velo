use super::opt;
use super::opt::BlackwellRegConfig;
use super::opt::RecomputeConfig;
use super::opt::sm120_picks::Pick;
use crate::emit;
use crate::emit::by_hash;
use std::env;
use std::fmt;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::hash::DefaultHasher;
use std::hash::Hasher as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;

use super::Module;
use crate::emit::by_hash::tune_table::{DemandSinkMode, current_tune};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Instrument {
    pub verify: bool,
    pub print_after: Vec<String>,
    pub bisect: Option<usize>,
    pub stats: Option<PathBuf>,
}

fn switch_on(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

pub(super) fn verifying() -> bool {
    Instrument::from_env().verify
}

impl Instrument {
    pub(crate) fn parse(
        verify: Option<&str>,
        print_after: Option<&str>,
        bisect: Option<&str>,
        statistics: Option<&str>,
    ) -> Self {
        Self {
            verify: cfg!(test) || switch_on(verify),
            print_after: print_after
                .into_iter()
                .flat_map(|this_print_after| this_print_after.split(','))
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect(),
            bisect: bisect.and_then(|this_bisect| this_bisect.trim().parse().ok()),
            stats: statistics
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(Into::into),
        }
    }

    fn from_env() -> &'static Self {
        static ENV: OnceLock<Instrument> = OnceLock::new();
        ENV.get_or_init(|| {
            let variable = |name| env::var(name).ok();
            Self::parse(
                variable("VELO_VERIFY").as_deref(),
                variable("VELO_PRINT_AFTER").as_deref(),
                variable("VELO_OPT_BISECT").as_deref(),
                variable("VELO_PASS_STATS").as_deref(),
            )
        })
    }

    fn prints_after(&self, name: &str) -> bool {
        self.print_after
            .iter()
            .any(|this_print_after| this_print_after == "*" || this_print_after == name)
    }

    fn counts(&self) -> bool {
        self.stats.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PassConfig {
    pub passes: u32,
    pub finite_legacy_mul: bool,
    pub fmad_contract: bool,
    pub flm3: bool,
    pub bounded_loops: bool,
    pub wavec_barriers: bool,
    pub half_joins: bool,
    pub uniform_viewid: bool,
    pub load_vectorize: bool,
    pub demand_sink: bool,
    pub demand_sink_off: bool,
    pub certain_sink: bool,
    pub sink_lca: bool,
    pub cbv_remat: bool,
    pub blackwell_reg: BlackwellRegConfig,
    pub recompute: Option<RecomputeConfig>,
    pub byte_loop: bool,
    pub early_counts: bool,
    pub cliff: bool,
    pub pressure_v2: bool,
    pub f16_ssa: bool,
    pub flm_fmad: bool,
    pub zero_sign: bool,
    pub latency_gprs: Option<u8>,
    pub instrument: Instrument,
}

impl PassConfig {
    pub(crate) fn resolve(passes: u32) -> Self {
        let tune = current_tune();
        let w4 = emit::host_nvidia() && emit::host_uses_wave32();
        Self {
            passes,
            finite_legacy_mul: emit::w14_finite_legacy_mul_enabled(),
            fmad_contract: emit::e3_fmad_contract_enabled(),
            flm3: emit::flm3_enabled(),
            bounded_loops: emit::bounded_loops_enabled(),
            wavec_barriers: emit::wavec_barriers_enabled(),
            half_joins: emit::native_f16_ext_on(),
            uniform_viewid: emit::e3_uniform_viewid_enabled(),
            load_vectorize: emit::load_vectorize_align_enabled(),
            demand_sink: emit::demand_sink_exit_loads_on(),
            demand_sink_off: matches!(tune.and_then(|t| t.demand_sink), Some(DemandSinkMode::Off)),
            certain_sink: match tune.and_then(|this_tune| this_tune.demand_sink) {
                Some(DemandSinkMode::CertainLoads) => true,
                Some(DemandSinkMode::Off | DemandSinkMode::ExitLoadsOnly) => false,
                None => emit::sink_certain_loads_enabled(),
            },
            sink_lca: Pick::of(by_hash::current_hash()).sinks_to_lca(
                tune.and_then(|this_tune| this_tune.sink_lca),
                emit::sink_lca(),
            ),
            cbv_remat: emit::w32_cbv_remat_enabled(),
            blackwell_reg: emit::blackwell_reg_config().resolve_for_hash(by_hash::current_hash()),
            recompute: opt::recompute_config(by_hash::current_hash()),
            byte_loop: w4
                && tune
                    .and_then(|this_tune| this_tune.byte_loop)
                    .unwrap_or_else(emit::w4_byte_loop),
            early_counts: w4
                && tune
                    .and_then(|this_tune| this_tune.early_counts)
                    .unwrap_or_else(emit::w4_early_counts),
            cliff: emit::w4_cliff(),
            pressure_v2: emit::w32_pressure_v2_enabled(),
            f16_ssa: emit::f16_ssa_enabled(),
            flm_fmad: emit::flm_fmad_enabled(),
            zero_sign: emit::legacy_mul_zero_sign_enabled(),
            latency_gprs: tune.and_then(|this_tune| this_tune.sm120_latency_gprs),
            instrument: Instrument::from_env().clone(),
        }
    }
}

pub(crate) trait Outcome: Default {
    fn reported(&self) -> Option<bool>;
}

impl Outcome for bool {
    fn reported(&self) -> Option<bool> {
        Some(*self)
    }
}

impl Outcome for () {
    fn reported(&self) -> Option<bool> {
        None
    }
}

impl Outcome for usize {
    fn reported(&self) -> Option<bool> {
        Some(*self != 0)
    }
}

impl<T: Default> Outcome for (bool, T) {
    fn reported(&self) -> Option<bool> {
        Some(self.0)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Counter {
    pub name: &'static str,
    pub runs: u32,
    pub skipped: u32,
    pub reported: u32,
    pub changed: u32,
}

pub(crate) struct Pipeline<'a> {
    instrument: &'a Instrument,
    shader: u64,
    index: usize,
    counters: Vec<Counter>,
}

impl<'a> Pipeline<'a> {
    pub(crate) fn start(instrument: &'a Instrument, module: &Module) -> Self {
        let pipeline = Self {
            instrument,
            shader: by_hash::current_hash(),
            index: 0,
            counters: Vec::new(),
        };
        pipeline.check(module, "input");
        pipeline
    }

    pub(crate) fn run<R: Outcome>(
        &mut self,
        module: &mut Module,
        name: &'static str,
        pass: impl FnOnce(&mut Module) -> R,
    ) -> R {
        self.index += 1;
        let location = match self
            .counters
            .iter()
            .position(|this_counter| this_counter.name == name)
        {
            Some(location) => location,
            None => {
                self.counters.push(Counter {
                    name,
                    ..Counter::default()
                });
                self.counters.len() - 1
            }
        };
        if self
            .instrument
            .bisect
            .is_some_and(|limit| self.index > limit)
        {
            eprintln!(
                "BISECT: NOT running pass ({}) {name} on {:016x}",
                self.index, self.shader
            );
            self.counters[location].skipped += 1;
            return R::default();
        }
        if self.instrument.bisect.is_some() {
            eprintln!(
                "BISECT: running pass ({}) {name} on {:016x}",
                self.index, self.shader
            );
        }
        let earlier = self.instrument.counts().then(|| module.fingerprint());
        let outcome = pass(module);
        let counter = &mut self.counters[location];
        counter.runs += 1;
        counter.reported += u32::from(outcome.reported() == Some(true));
        if let Some(earlier) = earlier {
            counter.changed += u32::from(module.fingerprint() != earlier);
        }
        self.check(module, name);
        if self.instrument.prints_after(name) {
            eprintln!(
                "*** IR for {:016x} after pass ({}) {name} ***\n{}",
                self.shader,
                self.index,
                module.print_ir()
            );
        }
        outcome
    }

    fn check(&self, this_module: &Module, name: &str) {
        if self.instrument.verify {
            if let Err(fault) = this_module.verify() {
                panic!(
                    "{:016x}: module fails verification after {name} (pass {}): {fault}",
                    self.shader, self.index
                );
            }
        }
    }

    pub(crate) fn finish(self) {
        let Some(file_path) = &self.instrument.stats else {
            return;
        };
        let text_line = stats_line(self.shader, &self.counters);
        static FILE: Mutex<()> = Mutex::new(());
        let _held = FILE.lock().unwrap_or_else(PoisonError::into_inner);
        let stored = OpenOptions::new()
            .create(true)
            .append(true)
            .open(file_path)
            .and_then(|mut value| value.write_all(text_line.as_bytes()));
        if let Err(error) = stored {
            eprintln!("VELO_PASS_STATS {}: {error}", file_path.display());
        }
    }
}

pub(crate) fn stats_line(shader: u64, counters: &[Counter]) -> String {
    let mut text_line = format!("{{\"shader\":\"{shader:016x}\",\"passes\":[");
    for (index, counter) in counters.iter().enumerate() {
        let sep = if index == 0 { "" } else { "," };
        let _ = write!(
            text_line,
            "{sep}{{\"name\":\"{}\",\"runs\":{},\"skipped\":{},\"reported\":{},\"changed\":{}}}",
            counter.name, counter.runs, counter.skipped, counter.reported, counter.changed
        );
    }
    text_line.push_str("]}\n");
    text_line
}

struct Feed(DefaultHasher);

impl fmt::Write for Feed {
    fn write_str(&mut self, contents: &str) -> fmt::Result {
        self.0.write(contents.as_bytes());
        Ok(())
    }
}

impl Module {
    pub(crate) fn fingerprint(&self) -> u64 {
        let mut feed = Feed(DefaultHasher::new());
        for block in &self.blocks {
            let _ = write!(feed, "{:?}{:?}{:?}", block.phis, block.body, block.term);
            for &item in block.phis.iter().chain(&block.body) {
                let instruction = &self.insts[item as usize];
                let _ = write!(feed, "{}{:?}", instruction.ty.0, instruction.op);
            }
        }
        feed.0.finish()
    }

    pub(crate) fn verify_after(&self, name: &str) {
        if Instrument::from_env().verify
            && let Err(fault) = self.verify()
        {
            panic!(
                "{:016x}: module fails verification after {name}: {fault}",
                by_hash::current_hash()
            );
        }
    }

    pub(crate) fn print_ir(&self) -> String {
        let mut output = String::new();
        for (index, t) in self.types.iter().enumerate() {
            let _ = writeln!(output, "t{index} = {t:?}");
        }
        for (index, (type_id, c)) in self.consts.iter().enumerate() {
            let _ = writeln!(output, "c{index} = t{} {c:?}", type_id.0);
        }
        for (index, block) in self.blocks.iter().enumerate() {
            let _ = writeln!(output, "b{index}:");
            for &item in block.phis.iter().chain(&block.body) {
                let instruction = &self.insts[item as usize];
                let _ = writeln!(
                    output,
                    "  %{item} = t{} {:?}",
                    instruction.ty.0, instruction.op
                );
            }
            let _ = writeln!(output, "  {:?}", block.term);
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Bin, Term, V};
    use super::*;

    fn counted() -> Instrument {
        Instrument {
            stats: Some("unused".into()),
            ..Instrument::default()
        }
    }

    fn adder() -> (Module, V) {
        let mut module = Module::default();
        let void = module.void();
        let fty = module.func_ty(void, vec![]);
        module.ptr(fty);
        module.function("main", fty, None, true);
        let block = module.new_block();
        let single = module.i32(1);
        let running_sum = module.bin(block, Bin::Add, single, single);
        module.terminate(block, Term::Ret);
        (module, running_sum)
    }

    #[test]
    fn parses_every_switch() {
        let parsed = Instrument::parse(
            Some("1"),
            Some("licm, merge"),
            Some("12"),
            Some("/x/stats.jsonl"),
        );
        assert!(parsed.verify);
        assert_eq!(parsed.print_after, ["licm", "merge"]);
        assert_eq!(parsed.bisect, Some(12));
        assert_eq!(parsed.stats, Some("/x/stats.jsonl".into()));
        let unset = Instrument::parse(None, None, Some("x"), Some(" "));
        assert_eq!(
            (unset.print_after.len(), unset.bisect, unset.stats),
            (0, None, None)
        );
    }

    #[test]
    fn verifies_in_unit_tests_without_the_switch() {
        assert!(Instrument::parse(Some("0"), None, None, None).verify);
    }

    #[test]
    fn counts_reported_against_actual_changes() {
        let instrument = counted();
        let (mut m, running_sum) = adder();
        let mut start_result = Pipeline::start(&instrument, &m);
        assert!(start_result.run(&mut m, "claims", |_| true));
        start_result.run(&mut m, "edits", |m| {
            let V::Inst(instruction) = running_sum else {
                unreachable!()
            };
            m.blocks[0]
                .body
                .retain(|&this_body| this_body != instruction);
            false
        });
        start_result.run(&mut m, "claims", |_| false);
        start_result.run(&mut m, "silent", |_| ());
        assert_eq!(
            start_result.counters,
            [
                Counter {
                    name: "claims",
                    runs: 2,
                    skipped: 0,
                    reported: 1,
                    changed: 0
                },
                Counter {
                    name: "edits",
                    runs: 1,
                    skipped: 0,
                    reported: 0,
                    changed: 1
                },
                Counter {
                    name: "silent",
                    runs: 1,
                    skipped: 0,
                    reported: 0,
                    changed: 0
                },
            ]
        );
    }

    #[test]
    fn bisect_runs_only_the_first_passes() {
        let instrument = Instrument {
            bisect: Some(2),
            ..counted()
        };
        let (mut m, _) = adder();
        let mut start_result = Pipeline::start(&instrument, &m);
        let mut ran = Vec::new();
        for name in ["a", "b", "c", "d"] {
            let reported = start_result.run(&mut m, name, |_| {
                ran.push(name);
                true
            });
            assert_eq!(reported, ran.last() == Some(&name));
        }
        assert_eq!(ran, ["a", "b"]);
        assert_eq!(
            start_result
                .counters
                .iter()
                .map(|counter| (counter.runs, counter.skipped))
                .collect::<Vec<_>>(),
            [(1, 0), (1, 0), (0, 1), (0, 1)]
        );
    }

    #[test]
    #[should_panic(expected = "after breaks (pass 1)")]
    fn verification_names_the_pass_that_broke_the_module() {
        let instrument = Instrument {
            verify: true,
            ..Instrument::default()
        };
        let (mut m, _) = adder();
        let mut start_result = Pipeline::start(&instrument, &m);
        start_result.run(&mut m, "breaks", |m| m.blocks[0].term = None);
    }

    #[test]
    fn stats_are_one_json_line() {
        let text_line = stats_line(
            0xab,
            &[Counter {
                name: "licm",
                runs: 3,
                skipped: 1,
                reported: 2,
                changed: 1,
            }],
        );
        assert_eq!(
            text_line,
            "{\"shader\":\"00000000000000ab\",\"passes\":[{\"name\":\"licm\",\"runs\":3,\"skipped\":1,\"reported\":2,\"changed\":1}]}\n"
        );
    }

    #[test]
    fn prints_every_placed_instruction() {
        let (m, running_sum) = adder();
        let V::Inst(instruction) = running_sum else {
            unreachable!()
        };
        let contents = m.print_ir();
        assert!(
            contents.contains(&format!("  %{instruction} = t")),
            "{contents}"
        );
        assert!(contents.contains("b0:\n"), "{contents}");
        assert!(contents.contains("Some(Ret)"), "{contents}");
    }
}
