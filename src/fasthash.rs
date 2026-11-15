// src/fasthash.rs
//! A tiny, locality-preserving hasher for order reference numbers.
//!
//! The standard library's default SipHash is DoS-resistant but costs tens of
//! cycles per lookup, and a classic multiplicative (Fx) hash scatters the
//! near-sequential reference numbers NASDAQ hands out across the whole table,
//! turning every access into a cache/TLB miss on multi-million-entry maps.
//!
//! [`IdHasher`] keeps the low bits of a `u64` key as they are (so consecutive
//! order references land in neighbouring buckets and recently-touched orders
//! stay hot in cache) and only mixes the top 7 bits, which hashbrown uses as
//! its per-slot tag. Order references come from a trusted exchange feed; do
//! not use this for attacker-controlled keys.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

const SEED: u64 = 0x517c_c1b7_2722_0a95;
const TAG_BITS: u64 = 0xFE00_0000_0000_0000; // hashbrown tags use the top 7 bits

#[derive(Default, Clone, Copy)]
pub struct IdHasher {
    hash: u64,
}

impl IdHasher {
    #[inline(always)]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for IdHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut buf = [0u8; 8];
            buf[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(buf));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(i as u64);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64);
    }

    /// Low 57 bits stay identical to the key; the top 7 bits are mixed.
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.hash = i ^ (i.wrapping_mul(SEED) & TAG_BITS);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

pub type IdBuildHasher = BuildHasherDefault<IdHasher>;
pub type IdHashMap<K, V> = HashMap<K, V, IdBuildHasher>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::BuildHasher;

    #[test]
    fn map_roundtrip() {
        let mut m: IdHashMap<u64, u32> = IdHashMap::default();
        for i in 0..10_000u64 {
            m.insert(i, i as u32 * 2);
        }
        assert_eq!(m.len(), 10_000);
        assert_eq!(m.get(&4_321), Some(&8_642));
        assert_eq!(m.remove(&4_321), Some(8_642));
        assert!(!m.contains_key(&4_321));
    }

    #[test]
    fn sequential_keys_stay_adjacent_but_tags_differ() {
        let b = IdBuildHasher::default();
        let (h1, h2) = (b.hash_one(1_000u64), b.hash_one(1_001u64));
        assert_eq!((h1 & !TAG_BITS) + 1, h2 & !TAG_BITS);
        let tags: std::collections::HashSet<u64> = (0..1_000u64)
            .map(|k| b.hash_one(k * 7919 + 1) >> 57)
            .collect();
        assert!(tags.len() > 64, "tags poorly mixed: {}", tags.len());
    }
}
