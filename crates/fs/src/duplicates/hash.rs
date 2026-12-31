//! A fast hash that finds out which files may be equal. It decides nothing: whatever is reported as equal has been compared
//! byte by byte as well.
use std::hash::{BuildHasher, RandomState};

const BLOCK: usize = 64;

/// Other numbers in every search, so that nobody can prepare files that make it slow.
pub(super) struct Keys([u64; 8]);

impl Keys {
    pub fn new() -> Self {
        let random = RandomState::new();
        Self(std::array::from_fn(|n| random.hash_one(n)))
    }

    /// `state`: the hash of what comes before, or 0.
    pub fn hash(&self, state: u64, data: &[u8]) -> u64 {
        let keys = &self.0;
        let mut lanes: [u64; 4] = std::array::from_fn(|n| state ^ keys[n + 4]);
        let (blocks, rest) = data.as_chunks::<BLOCK>();
        for block in blocks {
            mix(&mut lanes, block, keys);
        }
        let mut last = [0; BLOCK];
        last[..rest.len()].copy_from_slice(rest);
        mix(&mut lanes, &last, keys);
        let [a, b, c, d] = lanes;
        let halves =
            fold(a ^ keys[4], b ^ keys[5]) ^ fold(c ^ keys[6], d ^ keys[7]).rotate_left(23);
        // The length tells apart what differs only in zeros at the end.
        fold(halves ^ data.len() as u64, keys[0] | 1)
    }
}

fn mix(lanes: &mut [u64; 4], block: &[u8; BLOCK], keys: &[u64; 8]) {
    let (words, _) = block.as_chunks::<8>();
    for (n, lane) in lanes.iter_mut().enumerate() {
        let (a, b) = (
            u64::from_le_bytes(words[2 * n]),
            u64::from_le_bytes(words[2 * n + 1]),
        );
        *lane = fold(a ^ keys[n], b ^ *lane);
    }
}

fn fold(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    product as u64 ^ (product >> 64) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_bit_and_the_length_count() {
        let keys = Keys::new();
        let mut seen = HashSet::new();
        for len in [0usize, 1, 7, 8, 63, 64, 65, 128, 200] {
            let mut data = vec![0u8; len];
            assert!(seen.insert(keys.hash(0, &data)), "{len}");
            assert!(seen.insert(keys.hash(1, &data)), "{len}");
            for bit in 0..len * 8 {
                data[bit / 8] ^= 1 << (bit % 8);
                assert!(seen.insert(keys.hash(0, &data)), "{len} {bit}");
                data[bit / 8] ^= 1 << (bit % 8);
            }
        }
        for n in 0..100_000u64 {
            assert!(seen.insert(keys.hash(2, &n.to_le_bytes())), "{n}");
        }
        assert_eq!(keys.hash(5, b"same"), keys.hash(5, b"same"));
        assert_ne!(Keys::new().hash(5, b"same"), keys.hash(5, b"same"));
    }
}
