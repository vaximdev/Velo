use std::hash::{BuildHasherDefault, Hasher};

/// Fast, deterministic non-cryptographic hasher (FxHash) for internal lookup
/// tables that are never iterated (so output ordering never depends on hashes).
#[derive(Default)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add(&mut self, data_word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ data_word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut raw_bytes: &[u8]) {
        while raw_bytes.len() >= 8 {
            let w = u64::from_ne_bytes(raw_bytes[..8].try_into().expect("8 bytes"));
            self.add(w);
            raw_bytes = &raw_bytes[8..];
        }
        if raw_bytes.len() >= 4 {
            let w = u32::from_ne_bytes(raw_bytes[..4].try_into().expect("4 bytes"));
            self.add(u64::from(w));
            raw_bytes = &raw_bytes[4..];
        }
        if raw_bytes.len() >= 2 {
            let w = u16::from_ne_bytes(raw_bytes[..2].try_into().expect("2 bytes"));
            self.add(u64::from(w));
            raw_bytes = &raw_bytes[2..];
        }
        if let Some(&byte) = raw_bytes.first() {
            self.add(u64::from(byte));
        }
    }

    #[inline]
    fn write_u8(&mut self, number: u8) {
        self.add(u64::from(number));
    }
    #[inline]
    fn write_u16(&mut self, number: u16) {
        self.add(u64::from(number));
    }
    #[inline]
    fn write_u32(&mut self, number: u32) {
        self.add(u64::from(number));
    }
    #[inline]
    fn write_u64(&mut self, number: u64) {
        self.add(number);
    }
    #[inline]
    fn write_usize(&mut self, number: usize) {
        self.add(number as u64);
    }
    #[inline]
    fn write_i64(&mut self, number: i64) {
        self.add(number as u64);
    }
}

pub type HashMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub type HashSet<K> = std::collections::HashSet<K, BuildHasherDefault<FxHasher>>;
pub type HashMapWith<K, V, S> = std::collections::HashMap<K, V, S>;
pub type HashSetWith<K, S> = std::collections::HashSet<K, S>;
