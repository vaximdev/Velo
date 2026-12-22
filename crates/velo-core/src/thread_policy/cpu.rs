//! Who made the processor, and what follows from that and from its cores.

use std::sync::{LazyLock, Once};

use super::{HybridTopology, hybrid_topology};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuVendor {
    Intel,
    Amd,
    Other,
}

impl CpuVendor {
    /// The name the processor gives itself, for those known.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Intel => "GenuineIntel",
            Self::Amd => "AuthenticAMD",
            Self::Other => "Other",
        }
    }

    fn from_name(name: &[u8]) -> Self {
        [Self::Intel, Self::Amd]
            .into_iter()
            .find(|vendor| vendor.as_str().as_bytes() == name)
            .unwrap_or(Self::Other)
    }
}

/// What the `CPUID` instruction says.
#[derive(Clone, Copy)]
struct Identity {
    vendor: CpuVendor,
    /// Family and model: EAX of leaf 1.
    signature: u32,
    /// EDX of leaf 7.
    features: u32,
}

static IDENTITY: LazyLock<Identity> = LazyLock::new(identify);

#[cfg(target_arch = "x86_64")]
fn identify() -> Identity {
    use std::arch::x86_64::{__cpuid, __cpuid_count};

    let first = __cpuid(0);
    let name = [first.ebx, first.edx, first.ecx].map(u32::to_le_bytes);
    Identity {
        vendor: CpuVendor::from_name(name.as_flattened()),
        signature: if first.eax >= 1 { __cpuid(1).eax } else { 0 },
        features: if first.eax >= 7 {
            __cpuid_count(7, 0).edx
        } else {
            0
        },
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn identify() -> Identity {
    Identity {
        vendor: CpuVendor::Other,
        signature: 0,
        features: 0,
    }
}

#[must_use]
pub fn cpu_vendor() -> CpuVendor {
    IDENTITY.vendor
}

/// Whether a `PAUSE` takes about 140 cycles, as on Intel processors since the 12th generation,
/// rather than the 65 or so of a recent AMD. Loops that spin a number of times need to know.
#[must_use]
pub fn is_intel_long_pause_cpu() -> bool {
    static LONG_PAUSE: LazyLock<bool> = LazyLock::new(|| {
        let hybrid = || hybrid_topology().is_some_and(|topology| topology.is_hybrid);
        IDENTITY.vendor == CpuVendor::Intel && (hybrid() || IDENTITY.has_long_pause())
    });
    *LONG_PAUSE
}

impl Identity {
    fn has_long_pause(&self) -> bool {
        const HYBRID: u32 = 1 << 15;
        if self.vendor != CpuVendor::Intel {
            return false;
        }
        if self.features & HYBRID != 0 {
            return true;
        }
        let field =
            |shift: u32, bit_pattern: u32| self.signature >> shift & ((1 << bit_pattern) - 1);
        let family = match field(8, 4) {
            0xF => 0xF + field(20, 8),
            family => family,
        };
        let model = field(16, 4) << 4 | field(4, 4);
        match family {
            // Alder Lake, Raptor Lake, Meteor Lake, Arrow Lake, Lunar Lake, and what came after.
            6 => matches!(
                model,
                0x97 | 0x9A | 0xAA | 0xAC | 0xB5 | 0xB7 | 0xBA | 0xBD..=0xBF | 0xC5 | 0xC6 | 0xCC..
            ),
            _ => family > 6,
        }
    }
}

/// How many threads record parts of a frame on a processor whose cores are all alike. The launcher
/// has the same rule.
#[must_use]
pub fn recommended_subrender_workers(logical_processors: usize) -> usize {
    match logical_processors {
        0..=12 => 5,
        13..=15 => 6,
        _ => 8,
    }
}

/// How many threads record parts of a frame. The frame waits for the last of them, so on a hybrid
/// they should all find room on the P-cores, next to the main and the render thread.
#[must_use]
pub fn recommended_subrender_workers_for_topology(
    logical_processors: usize,
    topology: Option<&HybridTopology>,
) -> usize {
    match topology {
        Some(topology) if topology.is_hybrid && topology.p_cores > 0 => {
            match (topology.p_cores, topology.p_mask.count_ones()) {
                (..=6, _) => 5,
                (10.., _) | (8.., 16..) => 8,
                _ => 6,
            }
        }
        _ => recommended_subrender_workers(logical_processors),
    }
}

/// Logs the processor and what was made of it, the first time it is called.
pub fn log_startup_cpu_topology(placement_mode: &str, subrender_workers: usize) {
    static LOGGED: Once = Once::new();
    LOGGED.call_once(|| {
        let topology = hybrid_topology();
        let count = |bit_mask: fn(&HybridTopology) -> u64| {
            topology.map_or(0, |topology| bit_mask(topology).count_ones())
        };
        tracing::info!(
            vendor = cpu_vendor().as_str(),
            logical_processors = std::thread::available_parallelism().map_or(0, |n| n.get()),
            hybrid = topology.is_some_and(|topology| topology.is_hybrid),
            p_cores = topology.map_or(0, |topology| topology.p_cores),
            p_lps = count(|topology| topology.p_mask),
            ring_e_lps = count(|topology| topology.ring_e_mask),
            lpe_lps = count(|topology| topology.lpe_mask),
            placement_mode,
            subrender_workers,
            "cpu topology: startup summary"
        );
    });
}

#[cfg(test)]
mod tests {
    use super::super::topology::tests::row;
    use super::*;

    #[test]
    fn vendors_are_known_by_name() {
        for (name, vendor) in [
            (b"GenuineIntel", CpuVendor::Intel),
            (b"AuthenticAMD", CpuVendor::Amd),
            (b"OtherVendor!", CpuVendor::Other),
        ] {
            assert_eq!(CpuVendor::from_name(name), vendor);
        }
    }

    #[test]
    fn intel_has_a_long_pause_since_the_12th_generation() {
        let long = |vendor, signature, features| {
            Identity {
                vendor,
                signature,
                features,
            }
            .has_long_pause()
        };
        let family_6 = |model: u32| 6 << 8 | (model & 0xF) << 4 | model >> 4 << 16;
        for model in [
            0x97, 0x9A, 0xB7, 0xBA, 0xBF, 0xAA, 0xC5, 0xC6, 0xBD, 0xCC, 0xFF,
        ] {
            assert!(long(CpuVendor::Intel, family_6(model), 0), "{model:#x}");
            assert!(
                !long(CpuVendor::Amd, family_6(model), 1 << 15),
                "{model:#x}"
            );
        }
        // The 10th and 11th generation.
        for model in [0xA5, 0xA7] {
            assert!(!long(CpuVendor::Intel, family_6(model), 0), "{model:#x}");
            assert!(
                long(CpuVendor::Intel, family_6(model), 1 << 15),
                "{model:#x}"
            );
        }
        assert!(long(CpuVendor::Intel, 0xF << 8 | 4 << 20, 0), "family 19");
        assert!(!long(CpuVendor::Intel, 5 << 8, 0), "family 5");
    }

    #[test]
    fn recording_threads_fit_on_the_fast_cores() {
        // P-cores, their threads, E-cores in the L3 and outside it.
        for (name, p_cores, threads, ring_e, low_power, workers) in [
            ("i5-12600K", 6, 2, 4, 0, 5),
            ("i5-14600KF", 6, 2, 8, 0, 5),
            ("Core Ultra 9 185H", 6, 2, 8, 2, 5),
            ("Core Ultra 9 285H", 6, 1, 8, 2, 5),
            ("Core Ultra 9 285K", 8, 1, 16, 0, 6),
            ("i9-14900K", 8, 2, 16, 0, 8),
            ("Ryzen 7 9800X3D", 8, 2, 0, 0, 8),
            ("Ryzen 5 5600X", 6, 2, 0, 0, 5),
        ] {
            let p_lps = p_cores * threads;
            let e_cores = ring_e + low_power;
            let cores = [
                row(u8::from(e_cores > 0), 0, p_cores, threads),
                row(0, p_lps, e_cores, 1),
            ]
            .concat();
            let l3 = [(32 << 20, (1 << (p_lps + ring_e)) - 1)];
            let topology = HybridTopology::from_masks(&cores, &l3, u64::MAX).unwrap();
            assert_eq!(topology.is_hybrid, e_cores > 0, "{name}");
            assert_eq!(topology.p_cores, p_cores as usize, "{name}");
            assert_eq!(topology.p_mask.count_ones(), p_lps, "{name}");
            assert_eq!(topology.ring_e_mask.count_ones(), ring_e, "{name}");
            assert_eq!(topology.lpe_mask.count_ones(), low_power, "{name}");
            let total = (p_lps + e_cores) as usize;
            assert_eq!(
                recommended_subrender_workers_for_topology(total, Some(&topology)),
                workers,
                "{name}"
            );
        }
        assert_eq!(recommended_subrender_workers_for_topology(14, None), 6);
    }
}
