//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

/// Asserts a struct's size and field offsets against the Xbox console ABI.
#[cfg(test)]
macro_rules! assert_layout {
    ($t:ty, $size:expr, { $($field:ident: $offset:expr),* $(,)? }) => {{
        assert_eq!(::core::mem::size_of::<$t>(), $size, "size of {}", stringify!($t));
        $(
            assert_eq!(
                ::core::mem::offset_of!($t, $field),
                $offset,
                "{}.{}",
                stringify!($t),
                stringify!($field)
            );
        )*
    }};
}

pub mod achievements;
pub mod crashguard;
pub mod firstperson;
mod host;
pub mod joinwake;
pub mod mapmouse;
pub mod modules;
pub mod mousehook;
pub mod native_pause;
pub mod rainrange;
pub mod recguard;
mod registry;
pub mod rrtitle;
pub mod rtultra;
pub mod runtime;
pub mod scriptevents;
pub mod settings;
pub mod spin_floor;
pub mod vehicle;
pub mod water_order;

pub use host::HostPolicy;
pub use modules::xmem::alias_pool_pages;
pub use registry::{HleExport, HleModule, registry};
pub use velo_gpu::bvh;
pub use velo_gpu::cardmem;
pub use velo_gpu::cardzones;
pub use velo_gpu::console;
pub use velo_gpu::copyback;
pub use velo_gpu::descriptor::translate_as_host;
pub use velo_gpu::descriptor::view_slot_freed;
pub use velo_gpu::descriptor::view_slot_freeing;
pub use velo_gpu::dlss;
pub use velo_gpu::dlssfg;
pub use velo_gpu::ffx;
pub use velo_gpu::framewarp;
pub use velo_gpu::fsr;
pub use velo_gpu::heapfeed;
pub use velo_gpu::list::{thin_drain, thin_on};
pub use velo_gpu::mfg;
pub use velo_gpu::mips;
pub use velo_gpu::nr;
pub use velo_gpu::on_frame_present;
pub use velo_gpu::pager;
pub use velo_gpu::pieces;
pub use velo_gpu::reflex;
pub use velo_gpu::rootsize;
pub use velo_gpu::set_defer_heap_pass;
pub use velo_gpu::sharpen;
pub use velo_gpu::slfg;
pub use velo_gpu::slotfree;
pub use velo_gpu::streamed;
pub use velo_gpu::tablefill;
#[cfg(feature = "diagnostics")]
pub use velo_gpu::tableslots;
pub use velo_gpu::texevents;
pub use velo_gpu::title_wc_heap;
pub use velo_gpu::wcdemand;
pub use velo_gpu::wcheap;
pub use velo_gpu::xefg;
pub use velo_gpu::xess;
pub use velo_gpu::{fence::wait_on_address, opt_fence_wait};

use velo_loader::{ImportResolver, Provenance, Resolution};
use velo_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, library: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(library, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, library: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(library, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(library, symbol) {
            Some(address) => Resolution::Found {
                address: spin_floor::enter_override(library, symbol).unwrap_or(address),
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}
