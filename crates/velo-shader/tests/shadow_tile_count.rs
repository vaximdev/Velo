//! Regression coverage for sun-shadow tile classification contracts (`eae3498e6553afa8` and
//! `b8f3f7979d6bbc50`), now translated natively without HLSL replacements.

use std::path::Path;

#[test]
fn shadow_tile_classifiers_are_registered_for_native_translation() {
    let by_hash_folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash");
    let stripped = std::fs::read_to_string(by_hash_folder.join("stripped_gone.rs")).unwrap();
    let norm = |contents: &str| contents.replace('_', "").to_ascii_lowercase();
    let stripped_n = norm(&stripped);
    assert!(
        stripped_n.contains("eae3498e6553afa8"),
        "eae3498e6553afa8 missing from stripped_gone.rs"
    );
    assert!(
        stripped_n.contains("b8f3f7979d6bbc50"),
        "b8f3f7979d6bbc50 missing from stripped_gone.rs"
    );
}

/// Under padded tile-row pitches (e.g. dynamic resolution inside a wider tile buffer),
/// thread 0 of a 1024-tile workgroup can fall in the right-margin padding (`live0 == false`)
/// while hundreds of later threads wrap onto live rows. Verify group liveness covers every
/// partially-live group and stays false on completely dead trailing groups.
#[test]
fn padded_pitch_groups_with_dead_thread0_have_live_tiles() {
    fn tile_live(gid: u32, width: u32, edge_x: f32, edge_y: f32, total: u32) -> bool {
        let x = gid % width;
        let y = gid / width;
        edge_x > ((x << 4) as f32) && edge_y > ((y << 4) as f32) && gid < total
    }

    fn group_stats(group: u32, width: u32, edge_x: f32, edge_y: f32, total: u32) -> (bool, usize) {
        let base = group << 10;
        let live0 = tile_live(base, width, edge_x, edge_y, total);
        let live_tiles = (0..1024u32)
            .filter(|&index| tile_live(base + index, width, edge_x, edge_y, total))
            .count();
        (live0, live_tiles)
    }

    let (width_4k, edge_x_2224, edge_y_1248, count_4k) = (240u32, 2224.0f32, 1248.0f32, 240 * 78);
    let mut rescued_4k = Vec::new();
    for index in 0..((count_4k + 1023) / 1024) {
        let (live0, live_tiles) = group_stats(index, width_4k, edge_x_2224, edge_y_1248, count_4k);
        if !live0 && live_tiles > 0 {
            rescued_4k.push((index, live_tiles));
        }
    }
    let (g3_live0, g3_live) = group_stats(3, width_4k, edge_x_2224, edge_y_1248, count_4k);
    assert!(
        !g3_live0 && g3_live >= 550,
        "group 3: live0={g3_live0} live={g3_live}"
    );
    let (g6_live0, g6_live) = group_stats(6, width_4k, edge_x_2224, edge_y_1248, count_4k);
    assert!(
        !g6_live0 && g6_live >= 550,
        "group 6: live0={g6_live0} live={g6_live}"
    );
    assert!(
        rescued_4k.len() >= 6,
        "expected multiple rescued groups, got {rescued_4k:?}"
    );
    let (dead_live0, dead_live) = group_stats(20, width_4k, edge_x_2224, edge_y_1248, count_4k);
    assert!(!dead_live0 && dead_live == 0);

    let (width_160, edge_x_1920, edge_y_1080, count_160) = (160u32, 1920.0f32, 1080.0f32, 160 * 68);
    let mut rescued_160 = Vec::new();
    for index in 0..((count_160 + 1023) / 1024) {
        let (live0, live_tiles) =
            group_stats(index, width_160, edge_x_1920, edge_y_1080, count_160);
        if !live0 && live_tiles > 0 {
            rescued_160.push((index, live_tiles));
        }
    }
    let (g2_live0, g2_live) = group_stats(2, width_160, edge_x_1920, edge_y_1080, count_160);
    assert!(
        !g2_live0 && g2_live >= 700,
        "group 2: live0={g2_live0} live={g2_live}"
    );
    assert!(
        !rescued_160.is_empty(),
        "expected rescued groups for width=160 edge_x=1920"
    );
    let (dead2_live0, dead2_live) = group_stats(12, width_160, edge_x_1920, edge_y_1080, count_160);
    assert!(!dead2_live0 && dead2_live == 0);
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn halves(bit_mask: u64) -> (u32, u32) {
    (bit_mask as u32, (bit_mask >> 32) as u32)
}

fn first_bit(x: u32) -> i32 {
    if x == 0 {
        -1
    } else {
        x.trailing_zeros() as i32
    }
}

fn host_first_lane(low: u32, high: u32) -> i32 {
    if low != 0 {
        first_bit(low)
    } else if high == 0 {
        first_bit(high)
    } else {
        first_bit(high) + 32
    }
}

fn host_lane(slot: u32) -> u32 {
    let l = slot & 63;
    l.min(32) + l.saturating_sub(32).min(32)
}

fn host_rank(slot: u32, low: u32, high: u32) -> u32 {
    let l = slot & 63;
    let low_mask = if l >= 32 {
        u32::MAX
    } else {
        (1u32 << (slot & 31)) - 1
    };
    let high_mask = (1u32 << if l < 32 { 0 } else { l - 32 }) - 1;
    (low & low_mask).count_ones() + (high & high_mask).count_ones()
}

fn wave_masks() -> Vec<u64> {
    let mut masks = vec![
        0,
        u64::MAX,
        u32::MAX as u64,
        !(u32::MAX as u64),
        1,
        1 << 31,
        1 << 32,
        1 << 63,
        3 << 31,
    ];
    masks.extend((0..64).map(|index| 1u64 << index));
    masks.extend((0..64).map(|index| u64::MAX << index));
    let mut random = Rng(0x9e37_79b9_7f4a_7c15);
    masks.extend((0..4096).map(|_| random.next() & random.next()));
    masks
}

#[test]
fn wave32_emulation_of_wave64_counts_matches_the_console_across_both_halves() {
    let masks = wave_masks();
    let mut random = Rng(0x2545_f491_4f6c_dd1d);
    for &alive in &masks {
        let (live_low, live_high) = halves(alive);
        let first = host_first_lane(live_low, live_high);
        let want_first = if alive == 0 {
            -1
        } else {
            alive.trailing_zeros() as i32
        };
        assert_eq!(first, want_first, "live {alive:016x}");
        let class = alive & random.next();
        let (class_low, class_high) = halves(class);
        assert_eq!(
            class_low.count_ones() + class_high.count_ones(),
            class.count_ones(),
            "class {class:016x}"
        );
        for wave in 0..16u32 {
            let writers: Vec<u32> = (0..64u32)
                .filter(|&index| {
                    alive >> index & 1 == 1 && host_lane(wave * 64 + index) as i32 == first
                })
                .collect();
            assert_eq!(
                writers.len(),
                usize::from(alive != 0),
                "live {alive:016x} wave {wave}"
            );
            for index in 0..64u32 {
                let slot = wave * 64 + index;
                assert_eq!(host_lane(slot), index);
                let below = if index == 0 {
                    0
                } else {
                    class & (u64::MAX >> (64 - index))
                };
                assert_eq!(
                    host_rank(slot, class_low, class_high),
                    below.count_ones(),
                    "class {class:016x} lane {index}"
                );
            }
        }
    }
}

fn padded_tile_live(gid: u32, width: u32, edge_x: f32, edge_y: f32, total: u32) -> bool {
    let (x, y) = (gid % width, gid / width);
    edge_x > ((x << 4) as f32) && edge_y > ((y << 4) as f32) && gid < total
}

#[test]
fn group_counts_need_any_live_not_thread_zero_on_padded_pitches() {
    let (width, edge_x, edge_y, total) = (240u32, 2224.0f32, 1248.0f32, 240u32 * 78);
    let mut random = Rng(0xd1b5_4a32_d192_ed03);
    let mut dropped_by_live0 = 0usize;
    for group in 0..total.div_ceil(1024) {
        let base = group << 10;
        let alive: Vec<bool> = (0..1024)
            .map(|index| padded_tile_live(base + index, width, edge_x, edge_y, total))
            .collect();
        let classes: Vec<u32> = (0..1024)
            .map(|_| (random.next() as u32) & ((1 << 25) - 1))
            .collect();
        let reference: Vec<u32> = (0..25)
            .map(|index| {
                (0..1024)
                    .filter(|&this_index| {
                        alive[this_index] && classes[this_index] >> index & 1 == 1
                    })
                    .count() as u32
            })
            .collect();
        let mut lds = [0u32; 800];
        let any_live = alive.iter().any(|&this_alive| this_alive);
        for wave in 0..16 {
            let lanes = &alive[wave * 64..wave * 64 + 64];
            let bit_mask = lanes
                .iter()
                .enumerate()
                .fold(0u64, |m, (l, &enabled)| m | u64::from(enabled) << l);
            if bit_mask == 0 {
                continue;
            }
            let (low, high) = halves(bit_mask);
            for index in 0..25 {
                let class = (0..64).fold(0u64, |m, l| {
                    m | u64::from(lanes[l] && classes[wave * 64 + l] >> index & 1 == 1) << l
                });
                let (class_low, class_high) = halves(class);
                let first = host_first_lane(low, high) as usize;
                assert!(lanes[first]);
                lds[index * 32 + wave] = class_low.count_ones() + class_high.count_ones();
            }
        }
        let totals: Vec<u32> = (0..25)
            .map(|index| (0..16).map(|this_index| lds[index * 32 + this_index]).sum())
            .collect();
        let fixed = any_live.then_some(totals.clone());
        let console_gate = alive[0].then_some(totals);
        assert_eq!(
            fixed,
            any_live.then_some(reference.clone()),
            "group {group}"
        );
        if any_live && console_gate.is_none() {
            dropped_by_live0 += reference.iter().sum::<u32>() as usize;
        }
    }
    assert!(dropped_by_live0 > 0);
}
