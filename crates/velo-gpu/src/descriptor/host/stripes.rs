//! VELO_DESCRIPTOR_STRIPES selects the mapping once per heap. The default (mode 2)
//! hashes the slot into at most 16384 cache-line-sized locks (1 MiB per large heap)
//! so streaming bursts updating thousands of texture views do not block recording
//! threads on unrelated slots. Mode 1 uses at most 1024 hashed locks (64 KiB), and
//! mode 0 restores the original 64 low-bit locks for A/B testing.

// Striped descriptor host map (GPL-3.0-or-later)
// 74ff043. The mapping is fixed for each heap's entire lifetime. Every
// reader, writer, eviction check and try-lock must choose the same stripe.
pub(super) struct Stripes {
    bits: u32,
    hash: bool,
}
impl Stripes {
    pub(super) fn new(total: usize, chosen_mode: u8) -> Self {
        let limit = match chosen_mode {
            1 => 10,
            2 => 14,
            _ => 6,
        };
        let bit_pattern = total
            .min(1 << limit)
            .next_power_of_two()
            .trailing_zeros()
            .clamp(6, limit);
        Self {
            bits: bit_pattern,
            hash: limit != 6,
        }
    }
    pub(super) fn len(&self) -> usize {
        1usize << self.bits
    }
    #[inline]
    pub(super) fn at(&self, index: u32) -> usize {
        if self.hash {
            (index.wrapping_mul(0x9e37_79b1) >> (32 - self.bits)) as usize
        } else {
            index as usize & 63
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn descriptor_stripes_are_bounded_and_spread_regular_strides() {
        for size in [0, 1, 63, 128, 4096, 1000000, u32::MAX as usize] {
            for chosen_mode in [0, 1, 2] {
                let stripes = Stripes::new(size, chosen_mode);
                assert!((64..=16384).contains(&stripes.len()));
                for index in 0..10000 {
                    assert!(stripes.at(index) < stripes.len());
                }
                if chosen_mode == 0 {
                    assert_eq!(stripes.at(128), 0);
                }
            }
        }
        let stripes = Stripes::new(1 << 20, 2);
        assert!(
            (0..256)
                .map(|index| stripes.at(index * 64))
                .collect::<std::collections::HashSet<_>>()
                .len()
                > 200
        );
    }

    #[test]
    fn default_and_unknown_modes_keep_the_original_mapping() {
        for chosen_mode in [0, 3, 255] {
            let stripes = Stripes::new(1_000_000, chosen_mode);
            assert_eq!(stripes.len(), 64);
            for item in [0, 1, 63, 64, 999_999, u32::MAX] {
                assert_eq!(stripes.at(item), item as usize & 63);
            }
        }
        assert_eq!(Stripes::new(1_000_000, 1).len(), 1024);
        assert_eq!(Stripes::new(1_000_000, 2).len(), 16384);
    }
}
