use crate::cardmem;
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_FEATURE_PRESENT_ALLOW_TEARING,
    IDXGIAdapter1, IDXGIFactory1, IDXGIFactory5, IDXGIOutput6,
};
use windows::core::{BOOL, Interface};

/// NVIDIA GPU architecture generation detected from DXGI adapter description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvidiaGen {
    Blackwell,
    Ada,
    Ampere,
    Turing,
    Older,
}

/// Classifies an NVIDIA DXGI adapter description into its architecture generation,
/// preserving Turing (RTX 20) distinct from Ampere (RTX 30).
pub fn classify_nvidia_gen(description: &str) -> NvidiaGen {
    let upper = description.to_ascii_uppercase();
    let has_ada = upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|item| item == "ADA");
    if (upper.contains("RTX 50") && !upper.contains("QUADRO")) || upper.contains("BLACKWELL") {
        NvidiaGen::Blackwell
    } else if has_ada
        || upper.contains("L40")
        || (upper.contains("RTX 40") && !upper.contains("QUADRO"))
    {
        NvidiaGen::Ada
    } else if upper.contains("RTX 30") || upper.contains("RTX A") {
        NvidiaGen::Ampere
    } else if upper.contains("RTX 20")
        || upper.contains("QUADRO RTX")
        || upper.contains("TITAN RTX")
    {
        NvidiaGen::Turing
    } else {
        NvidiaGen::Older
    }
}

/// What a standalone DXGI factory reports about the machine, read without creating a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayFacts {
    pub vendor_id: u32,
    pub dedicated_vram: u64,
    pub nvidia_gen: Option<NvidiaGen>,
    pub hdr_capable: Option<bool>,
    pub vrr_capable: Option<bool>,
}

/// The vendor and usable dedicated VRAM of the hardware adapter with the most VRAM.
pub fn adapter_info() -> Option<(u32, u64)> {
    let factory = factory()?;
    let (vendor, dedicated, _, _) = largest_adapter(&factory)?;
    Some((vendor, cardmem::effective_dedicated_vram(dedicated)))
}

/// The adapter facts plus an HDR output and tearing support, so the settings resolver can run
/// before the D3D12 host exists. `None` means the probe could not confirm the capability.
pub fn display_facts() -> Option<DisplayFacts> {
    let factory = factory()?;
    let (vendor_id, dedicated, nvidia_gen, adapter) = largest_adapter(&factory)?;
    Some(DisplayFacts {
        vendor_id,
        dedicated_vram: cardmem::effective_dedicated_vram(dedicated),
        nvidia_gen,
        hdr_capable: hdr_output(&adapter),
        vrr_capable: tearing(&factory),
    })
}

fn factory() -> Option<IDXGIFactory1> {
    unsafe { CreateDXGIFactory1().ok() }
}

fn largest_adapter(
    factory: &IDXGIFactory1,
) -> Option<(u32, u64, Option<NvidiaGen>, IDXGIAdapter1)> {
    let mut best: Option<(u32, u64, Option<NvidiaGen>, IDXGIAdapter1)> = None;
    for index in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        let Ok(descriptor) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if descriptor.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let vram = descriptor.DedicatedVideoMemory as u64;
        if best.as_ref().is_none_or(|(_, most, _, _)| vram > *most) {
            let nvidia_gen = (descriptor.VendorId == 0x10DE).then(|| {
                let length = descriptor
                    .Description
                    .iter()
                    .position(|&item| item == 0)
                    .unwrap_or(descriptor.Description.len());
                classify_nvidia_gen(&String::from_utf16_lossy(&descriptor.Description[..length]))
            });
            best = Some((descriptor.VendorId, vram, nvidia_gen, adapter));
        }
    }
    best
}

fn hdr_output(adapter: &IDXGIAdapter1) -> Option<bool> {
    (0..)
        .map_while(|index| unsafe { adapter.EnumOutputs(index) }.ok())
        .filter_map(|output| {
            output
                .cast::<IDXGIOutput6>()
                .ok()
                .and_then(|o6| unsafe { o6.GetDesc1() }.ok())
        })
        .any(|descriptor| descriptor.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
        .then_some(true)
}

fn tearing(factory: &IDXGIFactory1) -> Option<bool> {
    let factory5 = factory.cast::<IDXGIFactory5>().ok()?;
    let mut allowed = BOOL(0);
    unsafe {
        factory5
            .CheckFeatureSupport(
                DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                (&raw mut allowed).cast(),
                size_of_val(&allowed) as u32,
            )
            .ok()?;
    }
    Some(allowed.as_bool())
}
