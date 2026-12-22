use velo_settings_core::pipeline::{
    DlssNrBuild, EffectivePipeline, FeatureStatus, FeatureTruth, FgBackend, FgMultiplier, FixPatch,
    LatencyMode, MfgUnlocker, PipelineIntent, SystemCaps, Upscaler, resolve_pipeline,
};

use crate::line::Line;
use crate::settings::{IdSet, SettingId, Settings, value};

/// The startup pipeline the host resolved at boot and the machine it resolved it for.
#[derive(Clone, Debug)]
pub struct PipelineBase {
    pub intent: PipelineIntent,
    pub caps: SystemCaps,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Feature {
    Upscaler,
    RayReconstruction,
    FrameGen,
    MfgUnlocker,
    Dlss5Nr,
    Latency,
    FrameWarp,
    Hdr,
}

impl Feature {
    pub const ALL: [Feature; 8] = [
        Feature::Upscaler,
        Feature::RayReconstruction,
        Feature::FrameGen,
        Feature::MfgUnlocker,
        Feature::Dlss5Nr,
        Feature::Latency,
        Feature::FrameWarp,
        Feature::Hdr,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Feature::Upscaler => "Upscaler",
            Feature::RayReconstruction => "Ray Reconstruction",
            Feature::FrameGen => "Frame Generation",
            Feature::MfgUnlocker => "Multi Frame Gen Unlocker",
            Feature::Dlss5Nr => "DLSS Neural Rendering",
            Feature::Latency => "Latency",
            Feature::FrameWarp => "Frame Warp",
            Feature::Hdr => "HDR",
        }
    }

    pub fn involves(self) -> &'static [SettingId] {
        match self {
            Feature::Upscaler => &[SettingId::Upscaler],
            Feature::RayReconstruction => &[SettingId::RayReconstruction, SettingId::Upscaler],
            Feature::FrameGen => &[SettingId::FrameGen, SettingId::StreamlineFg],
            Feature::MfgUnlocker => &[SettingId::MfgUnlocker],
            Feature::Dlss5Nr => &[SettingId::DlssNr, SettingId::DlssNrBuild],
            Feature::Latency => &[SettingId::Reflex],
            Feature::FrameWarp => &[
                SettingId::FrameWarpWithFg,
                SettingId::FrameWarp,
                SettingId::Reflex,
            ],
            Feature::Hdr => &[SettingId::Hdr],
        }
    }

    fn of(self, effective_pipeline: &EffectivePipeline) -> &FeatureTruth {
        match self {
            Feature::Upscaler => &effective_pipeline.upscaler,
            Feature::RayReconstruction => &effective_pipeline.ray_reconstruction,
            Feature::FrameGen => &effective_pipeline.frame_gen,
            Feature::MfgUnlocker => &effective_pipeline.mfg_unlocker,
            Feature::Dlss5Nr => &effective_pipeline.dlss5_nr,
            Feature::Latency => &effective_pipeline.latency,
            Feature::FrameWarp => &effective_pipeline.frame_warp,
            Feature::Hdr => &effective_pipeline.hdr,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Status {
    #[default]
    Active,
    Off,
    Adjusted(Line<160>),
    Blocked {
        reason: Line<160>,
        fix: Option<(SettingId, u16)>,
    },
    Overridden(Line<64>),
}

impl Status {
    pub fn is_warning(&self) -> bool {
        matches!(self, Status::Adjusted(_) | Status::Blocked { .. })
    }

    pub fn fix(&self) -> Option<(SettingId, u16)> {
        match self {
            Status::Blocked { fix, .. } => *fix,
            _ => None,
        }
    }

    pub fn reason(&self) -> &str {
        match self {
            Status::Adjusted(reason) | Status::Blocked { reason, .. } => reason.as_str(),
            Status::Overridden(variable) => variable.as_str(),
            Status::Active | Status::Off => "",
        }
    }
}

/// What the startup pipeline makes of the sheet's values on this machine, one status per feature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Truth([Status; Feature::ALL.len()]);

impl Truth {
    /// Resolves `s` over the host's boot pipeline; `locked` rows keep the value the host pinned.
    pub fn resolve(settings: &Settings, pipeline_base: &PipelineBase, locked: &IdSet) -> Self {
        let intent = intent(settings, pipeline_base, locked);
        let effective = resolve_pipeline(&intent, &pipeline_base.caps);
        Self(Feature::ALL.map(|everything| status(everything.of(&effective), settings, locked)))
    }

    pub fn status(&self, feature: Feature) -> &Status {
        &self.0[feature as usize]
    }

    pub fn warnings(&self) -> impl Iterator<Item = (Feature, &Status)> {
        Feature::ALL
            .into_iter()
            .map(|everything| (everything, self.status(everything)))
            .filter(|(_, s)| s.is_warning())
    }

    pub fn is_empty(&self) -> bool {
        self.warnings().next().is_none()
    }

    pub fn count(&self) -> u32 {
        self.warnings().count() as u32
    }

    pub fn first(&self) -> Option<(Feature, &Status)> {
        self.warnings().next()
    }

    pub fn first_fix(&self) -> Option<(SettingId, u16)> {
        self.warnings().find_map(|(_, s)| s.fix())
    }

    pub fn involves(&self, setting_id: SettingId) -> bool {
        self.warnings()
            .any(|(f, _)| f.involves().contains(&setting_id))
    }
}

/// The startup intent with every known, unlocked sheet value laid over the host's boot intent.
pub fn intent(settings: &Settings, pipeline_base: &PipelineBase, locked: &IdSet) -> PipelineIntent {
    let mut intent = pipeline_base.intent.clone();
    let token = |setting_id: SettingId| {
        let known_result = settings
            .known(setting_id)
            .filter(|_| !locked.contains(setting_id))?;
        setting_id
            .canon()?
            .tokens
            .get(usize::from(known_result))
            .copied()
    };
    let flag = |setting_id: SettingId| token(setting_id).map(|item| item == "on");
    if let Some(enabled) = flag(SettingId::RayReconstruction) {
        intent.ray_reconstruction = enabled;
    }
    if let Some(u) = token(SettingId::Upscaler).and_then(Upscaler::from_token) {
        intent.upscaler = u;
        if settings.known(SettingId::Upscaler) == Some(value::UPSCALER_DLSS_RR) {
            intent.ray_reconstruction = true;
        }
    }
    if let Some(b) = token(SettingId::StreamlineFg).and_then(FgBackend::from_token) {
        intent.fg_backend = b;
    }
    if let Some(m) = token(SettingId::FrameGen).and_then(FgMultiplier::from_token) {
        intent.fg_multiplier = m;
    }
    if let Some(m) = token(SettingId::MfgUnlocker).and_then(MfgUnlocker::from_token) {
        intent.mfg_unlocker = m;
    }
    if let Some(l) = token(SettingId::Reflex).and_then(LatencyMode::from_token) {
        intent.latency_mode = l;
    }
    if let Some(enabled) = flag(SettingId::FrameWarpWithFg) {
        intent.frame_warp_with_fg = enabled;
    }
    if let Some(enabled) = flag(SettingId::DlssNr) {
        intent.dlss_nr = enabled;
    }
    if let Some(b) = token(SettingId::DlssNrBuild).and_then(DlssNrBuild::from_token) {
        intent.dlss_nr_build = b;
    }
    if let Some(enabled) = flag(SettingId::Hdr) {
        intent.hdr = enabled;
    }
    if let Some(enabled) = flag(SettingId::Vsync) {
        intent.vsync = enabled;
    }
    if let Some(fps) = token(SettingId::Refresh).and_then(|this_value| this_value.parse().ok()) {
        intent.frame_rate = fps;
    }
    intent
}

fn status(truth: &FeatureTruth, settings: &Settings, locked: &IdSet) -> Status {
    match &truth.status {
        FeatureStatus::Active => Status::Active,
        FeatureStatus::Off => Status::Off,
        FeatureStatus::Adjusted { reason } => {
            Status::Adjusted(Line::format(format_args!("{reason}")))
        }
        FeatureStatus::Blocked { reason, fix } => Status::Blocked {
            reason: Line::format(format_args!("{reason}")),
            fix: fix
                .and_then(|patch| row_fix(patch, settings))
                .filter(|(identifier, _)| !locked.contains(*identifier)),
        },
        FeatureStatus::OverriddenByEnv {
            env_var: environment_variable,
        } => Status::Overridden(Line::format(format_args!("{environment_variable}"))),
    }
}

/// The sheet edit that carries `patch`, or `None` when no row can express it.
pub fn row_fix(patch: FixPatch, settings: &Settings) -> Option<(SettingId, u16)> {
    let flag = |enabled: bool| if enabled { "on" } else { "off" };
    let (identifier, token) = match patch {
        FixPatch::SetUpscaler(set_upscaler) => (SettingId::Upscaler, set_upscaler.as_str()),
        FixPatch::SetRayReconstruction(false)
            if settings.known(SettingId::Upscaler) == Some(value::UPSCALER_DLSS_RR) =>
        {
            return Some((SettingId::Upscaler, value::UPSCALER_DLSS));
        }
        FixPatch::SetRayReconstruction(set_ray_reconstruction) => {
            (SettingId::RayReconstruction, flag(set_ray_reconstruction))
        }
        FixPatch::SetFgBackend(set_fg_backend) => {
            (SettingId::StreamlineFg, set_fg_backend.as_str())
        }
        FixPatch::SetFgMultiplier(set_fg_multiplier) => {
            (SettingId::FrameGen, set_fg_multiplier.as_str())
        }
        FixPatch::SetMfgUnlocker(set_mfg_unlocker) => {
            (SettingId::MfgUnlocker, set_mfg_unlocker.as_str())
        }
        FixPatch::SetLatencyMode(set_latency_mode) => {
            (SettingId::Reflex, set_latency_mode.as_str())
        }
        FixPatch::SetDlssNr(set_dlss_nr) => (SettingId::DlssNr, flag(set_dlss_nr)),
        FixPatch::SetHdr(set_header) => (SettingId::Hdr, flag(set_header)),
    };
    let position_result = identifier
        .canon()?
        .tokens
        .iter()
        .position(|this_token| *this_token == token)?;
    Some((identifier, u16::try_from(position_result).ok()?))
}

#[cfg(test)]
mod tests {
    use velo_settings_core::pipeline::{GpuVendor, NvidiaArch, apply_fix};

    use super::*;
    use crate::showcase::rtx_50_caps;

    fn base(capabilities: SystemCaps) -> PipelineBase {
        PipelineBase {
            intent: PipelineIntent::default(),
            caps: capabilities,
        }
    }

    fn machines() -> [SystemCaps; 5] {
        let rtx = rtx_50_caps();
        [
            rtx,
            SystemCaps {
                gpu_vendor: GpuVendor::Amd,
                nvidia_arch: NvidiaArch::None,
                ..rtx
            },
            SystemCaps {
                nvidia_arch: NvidiaArch::Ampere30,
                has_mfg_unlocker_dll: false,
                ..rtx
            },
            SystemCaps {
                hdr_capable: false,
                has_streamline_dll: false,
                has_dlss5_fp8: false,
                has_dlss5_fp16: false,
                ..rtx
            },
            SystemCaps {
                refresh_hz: Some(60),
                hags_enabled: false,
                ..rtx
            },
        ]
    }

    fn sweep() -> impl Iterator<Item = Settings> {
        let axes: [(SettingId, u16); 8] = [
            (SettingId::Upscaler, 6),
            (SettingId::RayReconstruction, 2),
            (SettingId::FrameGen, 4),
            (
                SettingId::StreamlineFg,
                SettingId::StreamlineFg.spec().options.len() as u16,
            ),
            (SettingId::Reflex, 4),
            (SettingId::DlssNr, 2),
            (SettingId::Hdr, 2),
            (SettingId::MfgUnlocker, 2),
        ];
        let total: usize = axes.iter().map(|(_, n)| usize::from(*n)).product();
        (0..total).map(move |mut index| {
            let mut defaults_result = Settings::defaults();
            for (identifier, n) in axes {
                defaults_result = defaults_result.with(identifier, (index % usize::from(n)) as u16);
                index /= usize::from(n);
            }
            defaults_result
        })
    }

    fn intent_text(pipeline_intent: &PipelineIntent) -> String {
        format!("{pipeline_intent:?}")
    }

    #[test]
    fn defaults_resolve_clean_on_a_capable_machine() {
        let truth = Truth::resolve(
            &Settings::defaults(),
            &base(rtx_50_caps()),
            &IdSet::default(),
        );
        assert!(truth.is_empty(), "{truth:?}");
    }

    #[test]
    fn the_dlss_rr_choice_asks_for_dlss_with_ray_reconstruction() {
        let with_result = Settings::defaults().with(SettingId::Upscaler, value::UPSCALER_DLSS_RR);
        let intent_result = intent(&with_result, &base(rtx_50_caps()), &IdSet::default());
        assert_eq!(intent_result.upscaler, Upscaler::Dlss);
        assert!(intent_result.ray_reconstruction);
    }

    #[test]
    fn locked_and_unknown_rows_keep_the_boot_intent() {
        let mut boot = base(rtx_50_caps());
        boot.intent.fg_multiplier = FgMultiplier::X4;
        boot.intent.frame_rate = 40;
        let with_unknown_result = Settings::defaults()
            .with(SettingId::FrameGen, value::FG_2X)
            .with_unknown(SettingId::Refresh);
        let locked: IdSet = [SettingId::FrameGen].into_iter().collect();
        let intent_result = intent(&with_unknown_result, &boot, &locked);
        assert_eq!(intent_result.fg_multiplier, FgMultiplier::X4);
        assert_eq!(intent_result.frame_rate, 40);
    }

    #[test]
    fn every_row_fix_lands_the_same_intent_as_the_core_patch() {
        let mut checked = 0usize;
        for capabilities in machines() {
            let boot = base(capabilities);
            for item in sweep() {
                let earlier = intent(&item, &boot, &IdSet::default());
                let effective = resolve_pipeline(&earlier, &capabilities);
                for this_item in Feature::ALL {
                    let FeatureStatus::Blocked {
                        fix: Some(patch), ..
                    } = &this_item.of(&effective).status
                    else {
                        continue;
                    };
                    let mut expected = earlier.clone();
                    apply_fix(&mut expected, patch);
                    if matches!(patch, FixPatch::SetUpscaler(_))
                        && item.known(SettingId::Upscaler) == Some(value::UPSCALER_DLSS_RR)
                    {
                        expected.ray_reconstruction =
                            item.known(SettingId::RayReconstruction) == Some(value::ON);
                    }
                    let mut later = item;
                    for _ in 0..2 {
                        if intent_text(&intent(&later, &boot, &IdSet::default()))
                            == intent_text(&expected)
                        {
                            break;
                        }
                        let (identifier, v) = row_fix(*patch, &later)
                            .unwrap_or_else(|| panic!("{patch:?} has no row on {later:?}"));
                        later = later.with(identifier, v);
                    }
                    assert_eq!(
                        intent_text(&intent(&later, &boot, &IdSet::default())),
                        intent_text(&expected),
                        "{this_item:?} {patch:?} {capabilities:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 1000, "{checked}");
    }

    #[test]
    fn the_card_fix_is_the_core_fix_mapped_onto_a_row() {
        let with_result = Settings::defaults()
            .with(SettingId::RayReconstruction, value::ON)
            .with(SettingId::Upscaler, 1);
        let truth = Truth::resolve(&with_result, &base(rtx_50_caps()), &IdSet::default());
        assert_eq!(
            truth.first().map(|(f, _)| f),
            Some(Feature::RayReconstruction)
        );
        assert_eq!(
            truth.first_fix(),
            Some((SettingId::Upscaler, value::UPSCALER_DLSS))
        );
        let amd = machines()[1];
        let truth = Truth::resolve(&with_result, &base(amd), &IdSet::default());
        assert_eq!(
            truth.first_fix(),
            Some((SettingId::RayReconstruction, value::OFF))
        );
    }
}
