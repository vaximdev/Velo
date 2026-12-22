//! The lists in which Windows describes processors: records of varying size, one after the other.

use super::topology;
use std::iter;
/// The part of a record that says its size and kind.
const HEADER: usize = 8;

fn bytes<const N: usize>(record: &[u8], location: usize) -> Option<[u8; N]> {
    record.get(location..)?.first_chunk().copied()
}

fn u16_at(record: &[u8], location: usize) -> Option<u16> {
    bytes(record, location).map(u16::from_le_bytes)
}

fn u32_at(record: &[u8], location: usize) -> Option<u32> {
    bytes(record, location).map(u32::from_le_bytes)
}

fn u64_at(record: &[u8], location: usize) -> Option<u64> {
    bytes(record, location).map(u64::from_le_bytes)
}

/// The records of one kind that are at least `min_size` long. `None` in place of one that is cut
/// off or too short.
fn records(
    mut raw_bytes: &[u8],
    [size_at, kind_at]: [usize; 2],
    category: u32,
    minimum_size: usize,
) -> impl Iterator<Item = Option<&[u8]>> {
    let mut following = move || {
        let size = u32_at(raw_bytes, size_at)? as usize;
        let record_kind = u32_at(raw_bytes, kind_at)?;
        if size < HEADER || size > raw_bytes.len() {
            return None;
        }
        let record;
        (record, raw_bytes) = raw_bytes.split_at(size);
        Some((record_kind, record, raw_bytes.is_empty()))
    };
    let mut finished = raw_bytes.is_empty();
    iter::from_fn(move || {
        while !finished {
            let Some((record_kind, record, latest)) = following() else {
                finished = true;
                return Some(None);
            };
            finished = latest;
            if record_kind == category {
                return Some((record.len() >= minimum_size).then_some(record));
            }
        }
        None
    })
}

/// Where `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` has its size and its kind.
const RELATIONSHIP: [usize; 2] = [4, 0];
const CORE: u32 = 0;
const CORE_SIZE: usize = 48;
const CACHE: u32 = 2;
const CACHE_SIZE: usize = 56;

/// Each core as its class and its processors. `None` if a core is in another group than `group`.
pub(super) fn cores(raw_bytes: &[u8], group: u16) -> Option<Vec<(u8, u64)>> {
    let cores: Vec<_> = records(raw_bytes, RELATIONSHIP, CORE, CORE_SIZE)
        .map(|record| {
            let record = record?;
            let here = u16_at(record, 30)? == 1 && u16_at(record, 40)? == group;
            here.then_some((record[9], u64_at(record, 32)?))
        })
        .collect::<Option<_>>()?;
    (!cores.is_empty()).then_some(cores)
}

/// Each L3 cache of the group as its size and its processors.
pub(super) fn l3_caches(raw_bytes: &[u8], group: u16) -> Option<Vec<(u64, u64)>> {
    let mut caches = Vec::new();
    for record in records(raw_bytes, RELATIONSHIP, CACHE, CACHE_SIZE) {
        let record = record?;
        // Older versions of Windows leave the number of groups at 0 and mean 1.
        let groups = usize::from(u16_at(record, 38)?).max(1);
        if record.len() < 40 + 16 * groups {
            return None;
        }
        let lps = u64_at(record, 40)?;
        if record[8] == 3 && groups == 1 && u16_at(record, 48)? == group && lps != 0 {
            caches.push((u64::from(u32_at(record, 12)?), lps));
        }
    }
    Some(caches)
}

/// The CPU sets of a group. Each is one logical processor, under an ID that is never 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CpuSets {
    /// By processor, without those reserved for another process.
    ids: [Option<u32>; 64],
    /// The processors Windows has put to rest for now.
    parked: u64,
}

/// Where `SYSTEM_CPU_SET_INFORMATION` has its size and its kind.
const CPU_SET: [usize; 2] = [0, 4];
const CPU_SET_SIZE: usize = 32;

impl CpuSets {
    /// `None` if the list is damaged, names a processor or an ID twice, or has none of the group.
    pub(super) fn parse(raw_bytes: &[u8], group: u16) -> Option<Self> {
        const PARKED: u8 = 1;
        const RESERVED: u8 = 2;
        const RESERVED_FOR_US: u8 = 4;

        let mut sets = Self {
            ids: [None; 64],
            parked: 0,
        };
        let mut visited: Vec<(u8, u32)> = Vec::new();
        for record in records(raw_bytes, CPU_SET, 0, CPU_SET_SIZE) {
            let record = record?;
            let (identifier, lp, flag_bits) = (u32_at(record, 8)?, record[14], record[19]);
            if u16_at(record, 12)? != group || lp >= 64 || identifier == 0 {
                continue;
            }
            if visited
                .iter()
                .any(|&(other_lp, other_id)| other_lp == lp || other_id == identifier)
            {
                return None;
            }
            visited.push((lp, identifier));
            if flag_bits & RESERVED == 0 || flag_bits & RESERVED_FOR_US != 0 {
                sets.ids[usize::from(lp)] = Some(identifier);
            }
            if flag_bits & PARKED != 0 {
                sets.parked |= 1 << lp;
            }
        }
        (!visited.is_empty()).then_some(sets)
    }

    fn mask(&self, desired: impl Fn(u32) -> bool) -> u64 {
        let ids = self.ids.iter().enumerate();
        ids.filter(|(_, identifier)| identifier.is_some_and(&desired))
            .fold(0, |bit_mask, (lp, _)| bit_mask | 1 << lp)
    }

    /// The processors that can be selected.
    pub(super) fn selectable(&self, parked_too: bool) -> u64 {
        self.mask(|_| true) & if parked_too { u64::MAX } else { !self.parked }
    }

    /// The processors of those IDs.
    pub(super) fn processors_of(&self, ids: &[u32]) -> u64 {
        self.mask(|identifier| ids.contains(&identifier))
    }

    /// The IDs of those processors.
    pub(super) fn ids_of(&self, lps: u64) -> Vec<u32> {
        topology::processors(lps)
            .filter_map(|lp| self.ids[usize::from(lp)])
            .collect()
    }
}

/// The offsets above are those of the structures of Windows.
#[cfg(windows)]
const _: () = {
    use std::mem::{offset_of, size_of};
    use windows_sys::Win32::System::SystemInformation::{
        CACHE_RELATIONSHIP, GROUP_AFFINITY, PROCESSOR_RELATIONSHIP, RelationCache,
        RelationProcessorCore, SYSTEM_CPU_SET_INFORMATION, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    assert!(CORE as i32 == RelationProcessorCore && CACHE as i32 == RelationCache);
    assert!(offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Relationship) == 0);
    assert!(offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Size) == 4);
    assert!(offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous) == HEADER);
    assert!(HEADER + offset_of!(PROCESSOR_RELATIONSHIP, EfficiencyClass) == 9);
    assert!(HEADER + offset_of!(PROCESSOR_RELATIONSHIP, GroupCount) == 30);
    assert!(HEADER + offset_of!(PROCESSOR_RELATIONSHIP, GroupMask) == 32);
    assert!(HEADER + size_of::<PROCESSOR_RELATIONSHIP>() == CORE_SIZE);
    assert!(HEADER + offset_of!(CACHE_RELATIONSHIP, Level) == 8);
    assert!(HEADER + offset_of!(CACHE_RELATIONSHIP, CacheSize) == 12);
    assert!(HEADER + offset_of!(CACHE_RELATIONSHIP, GroupCount) == 38);
    assert!(HEADER + offset_of!(CACHE_RELATIONSHIP, Anonymous) == 40);
    assert!(HEADER + size_of::<CACHE_RELATIONSHIP>() == CACHE_SIZE);
    assert!(offset_of!(GROUP_AFFINITY, Group) == 8 && size_of::<GROUP_AFFINITY>() == 16);
    assert!(size_of::<SYSTEM_CPU_SET_INFORMATION>() == CPU_SET_SIZE);
};

#[cfg(test)]
mod tests {
    use super::super::topology::tests::ultra_185h;
    use super::*;

    /// A record with these bytes at these places.
    fn record<const N: usize>(pieces: &[(usize, &[u8])]) -> [u8; N] {
        let mut record = [0; N];
        for (location, piece) in pieces {
            record[*location..location + piece.len()].copy_from_slice(piece);
        }
        record
    }

    fn core(class: u8, lps: u64, group: u16) -> [u8; CORE_SIZE] {
        record(&[
            (0, &CORE.to_le_bytes()),
            (4, &48u32.to_le_bytes()),
            (9, &[class]),
            (30, &1u16.to_le_bytes()),
            (32, &lps.to_le_bytes()),
            (40, &group.to_le_bytes()),
        ])
    }

    fn cache(level: u8, size: u32, lps: u64, groups: u16) -> [u8; CACHE_SIZE] {
        record(&[
            (0, &CACHE.to_le_bytes()),
            (4, &56u32.to_le_bytes()),
            (8, &[level]),
            (12, &size.to_le_bytes()),
            (38, &groups.to_le_bytes()),
            (40, &lps.to_le_bytes()),
        ])
    }

    fn cpu_set(identifier: u32, lp: u8, flag_bits: u8) -> [u8; CPU_SET_SIZE] {
        record(&[
            (0, &32u32.to_le_bytes()),
            (8, &identifier.to_le_bytes()),
            (14, &[lp]),
            (19, &[flag_bits]),
        ])
    }

    #[test]
    fn cores_and_caches_read_back() {
        let (expected, expected_caches) = ultra_185h();
        let list: Vec<_> = expected
            .iter()
            .map(|&(class, lps)| core(class, lps, 0))
            .collect();
        assert_eq!(cores(list.as_flattened(), 0), Some(expected));
        let (size, lps) = expected_caches[0];
        // The number of groups is 1, or 0 on older versions.
        for groups in [0, 1] {
            let list = [
                cache(2, 1 << 20, 0b11, 1),
                cache(3, size as u32, lps, groups),
            ];
            let flattened = list.as_flattened();
            assert_eq!(l3_caches(flattened, 0), Some(expected_caches.clone()));
            assert_eq!(l3_caches(flattened, 1), Some(vec![]));
        }
    }

    #[test]
    fn damaged_lists_are_refused() {
        let list = [core(1, 0b11, 0), core(1, 0b1100, 0)];
        assert_eq!(cores(&list.as_flattened()[..80], 0), None, "cut off");
        assert_eq!(
            cores(&list.as_flattened()[..52], 0),
            None,
            "cut off in the header"
        );
        assert_eq!(cores(list.as_flattened(), 1), None, "another group");
        assert_eq!(cores(&[], 0), None);
        let short = record::<40>(&[(4, &40u32.to_le_bytes())]);
        assert_eq!(cores(&short, 0), None, "too short for a core");
        assert_eq!(cores(&[0; 48], 0), None, "a size of 0");
        assert_eq!(
            l3_caches(&cache(3, 1, 1, 2), 0),
            None,
            "no room for two groups"
        );
    }

    #[test]
    fn cpu_sets_know_what_is_parked_and_reserved() {
        let list = [
            cpu_set(256, 0, 0),
            cpu_set(257, 1, 2), // reserved for another process
            cpu_set(258, 2, 6), // reserved for this one
            cpu_set(259, 3, 1), // parked
        ];
        let sets = CpuSets::parse(list.as_flattened(), 0).unwrap();
        assert_eq!(sets.selectable(false), 0b0101);
        assert_eq!(sets.selectable(true), 0b1101);
        assert_eq!(sets.processors_of(&[257, 258, 259, 999]), 0b1100);
        assert_eq!(sets.ids_of(0b1011), [256, 259]);
        assert_eq!(CpuSets::parse(list.as_flattened(), 1), None);
    }

    #[test]
    fn cpu_sets_that_repeat_are_refused() {
        let twice = |first, second| CpuSets::parse([first, second].as_flattened(), 0);
        assert_eq!(twice(cpu_set(256, 0, 0), cpu_set(260, 0, 1)), None);
        assert_eq!(twice(cpu_set(256, 0, 0), cpu_set(256, 1, 0)), None);
        assert!(twice(cpu_set(256, 0, 0), cpu_set(257, 1, 0)).is_some());
    }
}
