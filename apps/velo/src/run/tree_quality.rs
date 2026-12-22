use std::mem;
use std::slice;
use std::sync::atomic::{AtomicUsize, Ordering};
use velo_loader::LoadedImage;

#[path = "tree_keys.rs"]
mod tree_keys;

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const CURRENT: usize = 0x068b_d138;
const LOOKUP: usize = 0x0529_0f80;
const COUNT: usize = 0x0767_65a4;
const ROWS: usize = 0x0767_65a8;
const GROUPS: usize = 0x0767_65b0;
const MAP: usize = 0x0767_65b8;
const ONE: usize = 0x05fc_6ed8;
const SCALAR: usize = 0x000b_0760;
const BOUNDS: usize = 0x0006_dfe0;
const DRAW: usize = 0x0557_9ce0;
const DRAW_ALT: usize = 0x04ed_f2b0;
const HANDOFF: usize = 0x00dc_576f;
const STOCK: [u8; 8] = [0xc5, 0xfa, 0x59, 0x05, 0xc1, 0x79, 0xaf, 0x05];
const FIXED: [u8; 8] = [0xc5, 0xfa, 0x59, 0x05, 0x61, 0x17, 0x20, 0x05];
const UNIT_ARG: [u8; 8] = [0xc7, 0x44, 0x24, 0x48, 0, 0, 0x80, 0x3f];

static BASE: AtomicUsize = AtomicUsize::new(0);
type Ptr = *const u8;
type Lookup = unsafe extern "win64" fn(u32) -> u32;
type Scalar = unsafe extern "win64" fn(*mut u32, *mut i32, Ptr, u32, u32, u32, f32, u32, u8, f32);
type Bounds = unsafe extern "win64" fn(Ptr, Ptr, Ptr, f32, *mut u16);
type Draw = unsafe extern "win64" fn(Ptr, *mut f32, *mut f32) -> u32;

#[inline]
unsafe fn field<T: Copy>(pointer: Ptr, displacement: usize) -> T {
    unsafe { pointer.add(displacement).cast::<T>().read_unaligned() }
}

#[inline]
fn best_fit(d: &[f32; 4], latest: usize, requested: f32) -> f32 {
    if !(1..=3).contains(&latest) || (requested != 1.5 && requested != 2.0) {
        return 1.0;
    }
    let mut previous = 0.0;
    for &location in &d[..=latest] {
        if !location.is_finite() || location <= previous {
            return 1.0;
        }
        previous = location;
    }
    if requested == 2.0 && d[latest - 1] * 2.0 < d[latest] {
        2.0
    } else if d[latest - 1] * 1.5 < d[latest] {
        1.5
    } else {
        1.0
    }
}

#[inline]
unsafe fn factor(base: usize, pointer: Ptr, mesh: Ptr, latest: u32) -> f32 {
    if latest == 0 || latest > 3 || mesh.is_null() || pointer.is_null() {
        return 1.0;
    }
    unsafe {
        let volatile = ((base + CURRENT) as *const f32).read_volatile();
        if (volatile != 1.5 && volatile != 2.0)
            || field::<Ptr>(pointer, 8) != mesh
            || u32::from(field::<u8>(pointer, 0x127) & 3) != latest
        {
            return 1.0;
        }
        let raw_handle = field::<u32>(pointer, 0x100);
        if raw_handle & 0x3f_ffff == 0x3f_ffff {
            return 1.0;
        }
        let total = ((base + COUNT) as *const u32).read_volatile();
        let table_rows = ((base + ROWS) as *const Ptr).read_volatile();
        let groups = ((base + GROUPS) as *const u32).read_volatile();
        if table_rows.is_null()
            || total == 0
            || total > 65535
            || !groups.is_power_of_two()
            || ((base + MAP) as *const Ptr).read_volatile().is_null()
        {
            return 1.0;
        }
        let lookup: Lookup = mem::transmute(base + LOOKUP);
        let identifier = lookup(raw_handle);
        if identifier >= total {
            return 1.0;
        }
        let table_row = table_rows.add(identifier as usize * 0xe0);
        if field::<u32>(table_row, 0) != raw_handle
            || field::<u8>(table_row, 0x24) == 0
            || field::<u16>(table_row, 0x2a) != identifier as u16
            || tree_keys::TREES
                .binary_search(&field::<u64>(table_row, 0x10))
                .is_err()
        {
            return 1.0;
        }
        for index in 0..4 {
            let present = field::<usize>(mesh, 0x50 + index * 8) != 0;
            if present != (index <= latest as usize) {
                return 1.0;
            }
        }
        let field_result = field::<[f32; 4]>(mesh, 0x70);
        best_fit(&field_result, latest as usize, volatile)
    }
}

#[unsafe(naked)]
unsafe extern "win64" fn ordinary() {
    core::arch::naked_asm!("mov [rsp + 0x50], rbx", "jmp {}", sym scalar)
}

#[unsafe(naked)]
unsafe extern "win64" fn shared() {
    core::arch::naked_asm!("mov [rsp + 0x50], rdi", "jmp {}", sym scalar)
}

#[unsafe(naked)]
unsafe extern "win64" fn reselect() {
    core::arch::naked_asm!("mov [rsp + 0x50], r14", "jmp {}", sym scalar)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "win64" fn scalar(
    index: *mut u32,
    fade: *mut i32,
    mesh: Ptr,
    flag_bits: u32,
    shift: u32,
    latest: u32,
    distance: f32,
    forced: u32,
    lock: u8,
    pointer: Ptr,
) {
    let base = BASE.load(Ordering::Acquire);
    unsafe {
        let initial: Scalar = mem::transmute(base + SCALAR);
        let factor_result = factor(base, pointer, mesh, latest);
        initial(
            index,
            fade,
            mesh,
            flag_bits,
            shift,
            latest,
            distance,
            forced,
            lock,
            factor_result,
        );
    }
}

unsafe extern "win64" fn bounds(
    pointer: Ptr,
    entity: Ptr,
    pass: Ptr,
    scale: f32,
    bit_mask: *mut u16,
) {
    let base = BASE.load(Ordering::Acquire);
    unsafe {
        let initial: Bounds = mem::transmute(base + BOUNDS);
        let latest = u32::from(field::<u8>(pointer, 0x127) & 3);
        if latest != 0 && scale.is_finite() && scale > 0.0 {
            let factor_result = factor(base, pointer, field(pointer, 8), latest);
            if factor_result == 2.0 && (scale * 2.0).is_finite() {
                initial(pointer, entity, pass, scale * 2.0, bit_mask);
                if bit_mask.read_unaligned() & 31 != 0 {
                    return;
                }
            }
            if factor_result >= 1.5 && (scale * 1.5).is_finite() {
                initial(pointer, entity, pass, scale * 1.5, bit_mask);
                if bit_mask.read_unaligned() & 31 != 0 {
                    return;
                }
            }
        }
        initial(pointer, entity, pass, scale, bit_mask);
    }
}

unsafe extern "win64" fn distances<const RVA: usize>(
    pointer: Ptr,
    output: *mut f32,
    fades: *mut f32,
) -> u32 {
    let base = BASE.load(Ordering::Acquire);
    unsafe {
        let initial: Draw = mem::transmute(base + RVA);
        let latest = initial(pointer, output, fades);
        if (1..=3).contains(&latest) {
            let factor_result = factor(base, pointer, field(pointer, 8), latest);
            if factor_result > 1.0 {
                let unaligned = output.cast::<[f32; 4]>().read_unaligned();
                let best_fit_result = best_fit(&unaligned, latest as usize, factor_result);
                if best_fit_result > 1.0 {
                    for (index, &v) in unaligned[..latest as usize].iter().enumerate() {
                        output.add(index).write_unaligned(v * best_fit_result);
                    }
                }
            }
        }
        latest
    }
}

unsafe fn matches(location: usize, expected: &[u8]) -> bool {
    unsafe { slice::from_raw_parts(location as Ptr, expected.len()) == expected }
}

unsafe fn restore(location: usize, raw_bytes: &[u8]) -> anyhow::Result<()> {
    unsafe {
        if !matches(location, raw_bytes) {
            let current_time = slice::from_raw_parts(location as Ptr, raw_bytes.len()).to_vec();
            let _ = velo_loader::patch(location, &current_time, raw_bytes);
            anyhow::ensure!(
                matches(location, raw_bytes),
                "tree v10 could not restore {location:#x}"
            );
        }
    }
    Ok(())
}

fn supported(digest: &str) -> bool {
    digest.eq_ignore_ascii_case(BUILD)
}

pub(super) unsafe fn install(digest: &str, picture: &LoadedImage) -> anyhow::Result<bool> {
    if !supported(digest) {
        tracing::warn!("tree v10 skipped, unsupported title build");
        return Ok(false);
    }
    unsafe { install_at(picture.base()) }
}

unsafe fn install_at(base: usize) -> anyhow::Result<bool> {
    let check = |image_offset, expected: &[u8]| unsafe { matches(base + image_offset, expected) };

    let world: &[(usize, &[u8])] = &[
        (HANDOFF, &STOCK),
        (ONE, &[0, 0, 128, 63]),
        (
            0x0620_34b8,
            &[0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 192, 63, 0, 0, 0, 64],
        ),
        (0x0556_43be, &[0x48, 0x8b, 0x15, 0xb3, 0x22, 0x11, 2]),
        (0x054e_4ae3, &[0xc5, 0xfa, 0xc2, 5, 0x34, 0x25, 0xae, 0, 1]),
    ];
    for &(at, want) in world {
        if !check(at, want) {
            tracing::warn!("tree v10 skipped, unexpected tree settings at {at:#x}");
            return Ok(false);
        }
    }
    unsafe {
        if velo_loader::patch(base + HANDOFF, &STOCK, &FIXED).is_err() || !check(HANDOFF, &FIXED) {
            restore(base + HANDOFF, &STOCK)?;
            tracing::warn!("tree v10 skipped, could not install 1x handoff");
            return Ok(false);
        }
    }

    let guards: &[(usize, &[u8])] = &[
        (
            LOOKUP,
            &[
                0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x8b, 0x05, 0x24, 0x56, 0x3e, 0x02,
            ],
        ),
        (
            SCALAR,
            &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53],
        ),
        (BOUNDS, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53]),
        (DRAW, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0xc5]),
        (
            DRAW_ALT,
            &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28],
        ),
        (0x0005_1be1, &[0x48, 0x89, 0xcb]),
        (0x0008_fe5e, &[0x48, 0x89, 0xcf]),
        (0x0509_3273, &[0x49, 0x89, 0xce]),
        (0x0005_1c76, &UNIT_ARG),
        (0x0008_ff16, &UNIT_ARG),
        (0x0509_3f36, &UNIT_ARG),
        (0x0646_d1e0, &(base + 0x04e6_56e0).to_le_bytes()),
        (0x0646_d850, &(base + 0x04e6_56e0).to_le_bytes()),
        (0x0646_deb0, &(base + 0x04ed_f480).to_le_bytes()),
    ];
    let calls = [
        (
            0x0005_1c8c,
            [0xe8, 0xcf, 0xea, 0x05, 0x00],
            ordinary as *const () as usize,
        ),
        (
            0x0008_ff2c,
            [0xe8, 0x2f, 0x08, 0x02, 0x00],
            shared as *const () as usize,
        ),
        (
            0x0509_3f4a,
            [0xe8, 0x11, 0xc8, 0x01, 0xfb],
            reselect as *const () as usize,
        ),
        (
            0x04ec_70d1,
            [0xe8, 0x0a, 0x6f, 0x1a, 0xfb],
            bounds as *const () as usize,
        ),
        (
            0x0557_9b17,
            [0xe8, 0xc4, 0x44, 0xaf, 0xfa],
            bounds as *const () as usize,
        ),
    ];
    let slots = [
        (
            0x0646_d1e8,
            (base + DRAW).to_le_bytes(),
            distances::<DRAW> as *const () as usize,
        ),
        (
            0x0646_d858,
            (base + DRAW).to_le_bytes(),
            distances::<DRAW> as *const () as usize,
        ),
        (
            0x0646_deb8,
            (base + DRAW_ALT).to_le_bytes(),
            distances::<DRAW_ALT> as *const () as usize,
        ),
    ];
    if guards.iter().any(|&(item, want)| !check(item, want))
        || calls.iter().any(|(a, want, _)| !check(*a, want))
        || slots.iter().any(|(a, want, _)| !check(*a, want))
    {
        tracing::warn!("tree v10 kept 1x requests and handoff only, conflicting mesh code");
        return Ok(false);
    }

    let mut undo: Vec<(usize, &[u8])> = Vec::with_capacity(calls.len() + slots.len());
    unsafe {
        let result = (|| -> anyhow::Result<()> {
            for (location, previous, target) in &calls {
                undo.push((base + location, previous));
                velo_loader::call_site(base + location, previous, *target)?;
                anyhow::ensure!(
                    !check(*location, previous),
                    "unchanged tree call at {location:#x}"
                );
            }
            for (location, previous, target) in &slots {
                undo.push((base + location, previous));
                let le_bytes = target.to_le_bytes();
                velo_loader::patch(base + location, previous, &le_bytes)?;
                anyhow::ensure!(
                    check(*location, &le_bytes),
                    "tree slot write failed at {location:#x}"
                );
            }
            Ok(())
        })();
        if let Err(error) = result {
            for (location, previous) in undo.into_iter().rev() {
                restore(location, previous)?;
            }
            tracing::warn!("tree v10 kept 1x requests and handoff only ({error})");
            return Ok(false);
        }
    }
    BASE.store(base, Ordering::Release);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_tree_keys_only() {
        let keys = &tree_keys::TREES;
        assert_eq!(keys.len(), 403);
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
        for lookup_key in [0xd54aaff52fb779d4, 0x180d045c67d3186b, 0x864a2d1a6219793f] {
            assert!(keys.binary_search(&lookup_key).is_ok());
        }
        for proxy in [0xa8d4a1bce1a05953, 0x2d44c0310b64cae6, 0x654053d6ee2187c9] {
            assert!(keys.binary_search(&proxy).is_err());
        }
    }

    #[test]
    fn finite_ends_preserve_high_when_doubling_would_fail() {
        for (finish, high, ultra) in [
            (9998.0, 1.5, 2.0),
            (91.0, 1.5, 2.0),
            (90.0, 1.5, 1.5),
            (80.0, 1.5, 1.5),
            (67.5, 1.0, 1.0),
            (40.0, 1.0, 1.0),
            (f32::NAN, 1.0, 1.0),
            (f32::INFINITY, 1.0, 1.0),
        ] {
            let d = [18.0, 30.0, 45.0, finish];
            assert_eq!(best_fit(&d, 3, 1.0), 1.0);
            assert_eq!(best_fit(&d, 3, 1.5), high);
            assert_eq!(best_fit(&d, 3, 2.0), ultra);
        }
        assert_eq!(best_fit(&[10.0, 17.0, 0.0, 0.0], 1, 2.0), 1.5);
        assert_eq!(best_fit(&[10.0, 20.0, 30.0, 0.0], 2, 2.0), 1.0);
    }

    #[test]
    fn invalid_inputs_keep_stock() {
        let royal = [18.0, 30.0, 45.0, 9998.0];
        assert_eq!(best_fit(&royal, 0, 2.0), 1.0);
        assert_eq!(best_fit(&royal, 4, 2.0), 1.0);
        assert_eq!(best_fit(&royal, 3, f32::NAN), 1.0);
        assert_eq!(best_fit(&[0.0, 15.0, 30.0, 9998.0], 3, 2.0), 1.0);
        assert_eq!(best_fit(&royal, 3, 1.0), 1.0);
        assert_eq!(best_fit(&royal, 3, 3.0), 1.0);
        assert_eq!(best_fit(&[18.0, 18.0, 45.0, 9998.0], 3, 2.0), 1.0);
        assert_eq!(best_fit(&[18.0, 30.0, 25.0, 9998.0], 3, 2.0), 1.0);
    }

    #[test]
    fn a_lookup_without_a_selector_slot_or_object_keeps_stock() {
        let mesh = [0u8; 0x100];
        let object = [0u8; 0x200];
        for latest in [0, 4, 9] {
            assert_eq!(
                unsafe { factor(0, object.as_ptr(), mesh.as_ptr(), latest) },
                1.0
            );
        }
        assert_eq!(
            unsafe { factor(0, std::ptr::null(), mesh.as_ptr(), 2) },
            1.0
        );
        assert_eq!(
            unsafe { factor(0, object.as_ptr(), std::ptr::null(), 2) },
            1.0
        );
    }

    #[test]
    fn the_fixed_handoff_reads_the_games_own_constant_one() {
        assert_eq!(STOCK[..4], FIXED[..4]);
        assert_ne!(STOCK[4..], FIXED[4..]);
        let fixed = u32::from_le_bytes(FIXED[4..].try_into().unwrap());
        assert_eq!(HANDOFF + 8 + fixed as usize, ONE);
        assert_ne!(
            HANDOFF + 8 + u32::from_le_bytes(STOCK[4..].try_into().unwrap()) as usize,
            ONE
        );
    }

    #[test]
    fn only_the_retail_build_is_supported() {
        assert!(supported(BUILD));
        assert!(supported(&BUILD.to_ascii_uppercase()));
        assert!(!supported(&"0".repeat(64)));
        assert!(!supported(""));
        assert!(!supported(&BUILD[1..]));
    }

    #[test]
    fn an_image_that_is_not_the_retail_one_is_left_untouched_and_the_hook_stays_inactive() {
        let picture = vec![0u8; 0x0770_0000];
        assert!(!unsafe { install_at(picture.as_ptr() as usize) }.unwrap());
        assert_eq!(BASE.load(Ordering::Acquire), 0);
        assert!(picture.iter().all(|&this_image| this_image == 0));
    }
}
