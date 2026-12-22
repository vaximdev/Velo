use super::{Bin, Lower, V};
use crate::emit::by_hash;
use std::array;

pub(super) fn picks(perm: u32) -> [u32; 4] {
    array::from_fn(|p| perm >> (2 * p) & 3)
}

pub(super) fn exchange(choice: [u32; 4]) -> Option<u32> {
    (0..4).find(|&index| {
        choice
            .iter()
            .zip(0u32..)
            .all(|(&q, this_index)| q == this_index ^ index)
    })
}

impl Lower<'_> {
    pub(super) fn quad_perm_source(&mut self, number: usize, lane: V, perm: u32) -> Option<V> {
        if by_hash::keep_quad_perm_tables() {
            return None;
        }
        let choice = picks(perm);
        if choice.iter().all(|&this_pick| this_pick == choice[0]) {
            let not3 = self.s.m.i32(!3);
            let base = self.s.m.bin(number, Bin::And, lane, not3);
            if choice[0] == 0 {
                return Some(base);
            }
            let i32_result = self.s.m.i32(choice[0]);
            return Some(self.s.m.bin(number, Bin::Or, base, i32_result));
        }
        let exchange_result = exchange(choice)?;
        if exchange_result == 0 {
            return Some(lane);
        }
        let i32_result = self.s.m.i32(exchange_result);
        Some(self.s.m.bin(number, Bin::Xor, lane, i32_result))
    }
}

#[cfg(test)]
mod tests {
    use super::{exchange, picks};

    fn table(perm: u32, lane: u32) -> u32 {
        (lane & !3) | (perm >> ((lane & 3) << 1) & 3)
    }

    fn short(perm: u32, lane: u32) -> u32 {
        let choice = picks(perm);
        if choice.iter().all(|&this_pick| this_pick == choice[0]) {
            (lane & !3) | choice[0]
        } else if let Some(d) = exchange(choice) {
            lane ^ d
        } else {
            table(perm, lane)
        }
    }

    #[test]
    fn every_quad_perm_reads_the_lane_of_its_table() {
        for perm in 0..256 {
            for lane in 0..128 {
                assert_eq!(
                    short(perm, lane),
                    table(perm, lane),
                    "perm {perm:#x} lane {lane}"
                );
            }
        }
    }

    #[test]
    fn exchanges_and_broadcasts_are_recognised() {
        assert_eq!(exchange(picks(0xE4)), Some(0));
        assert_eq!(exchange(picks(0xB1)), Some(1));
        assert_eq!(exchange(picks(0x4E)), Some(2));
        assert_eq!(exchange(picks(0x1B)), Some(3));
        for index in 0..4 {
            assert_eq!(picks(index * 0x55), [index; 4]);
        }
    }

    #[test]
    fn other_patterns_keep_the_table() {
        let others = (0..256).filter(|&index| {
            let choice = picks(index);
            exchange(choice).is_none() && choice.iter().any(|&this_pick| this_pick != choice[0])
        });
        assert_eq!(others.count(), 256 - 4 - 4);
        assert_eq!(exchange(picks(0x00E4 ^ 0x03)), None);
    }
}
