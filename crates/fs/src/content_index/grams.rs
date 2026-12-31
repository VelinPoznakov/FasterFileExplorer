//! What the index knows about a text: a number for every three characters in a row, and of those only some bits.
use std::io;

/// Bits of the number for three characters.
const BITS: u32 = 24;
/// Texts with more different numbers are left out: they would need much room, and most searches would read them anyway.
const MOST: usize = 1 << 19;
/// Bits in the index for each number. A fifth of them is set then, so for a word of six letters, which has four numbers,
/// about one file in 400 is read in vain because of this. That others have the same parts in other places is more common.
const ROOM: usize = 4;

fn number([a, b, c]: [char; 3]) -> u32 {
    let all = u64::from(a) << 42 | u64::from(b) << 21 | u64::from(c);
    (all.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - BITS)) as u32
}

/// The place in `len` bytes of bits.
fn place(number: u32, len: usize) -> (usize, u8) {
    let bit = (u64::from(number) * (len as u64 * 8)) >> BITS;
    ((bit / 8) as usize, 1 << (bit % 8))
}

/// Collects the numbers of one text after the other. Every thread has its own.
pub(super) struct Grams {
    /// One bit for each number there can be, to have each only once.
    seen: Vec<u64>,
    numbers: Vec<u32>,
    before: Option<(char, char)>,
    last: Option<char>,
}

impl Grams {
    pub fn new() -> Self {
        Self {
            seen: vec![0; (1 << BITS) / 64],
            numbers: Vec::new(),
            before: None,
            last: None,
        }
    }

    pub fn clear(&mut self) {
        for number in self.numbers.drain(..) {
            self.seen[number as usize / 64] = 0;
        }
        (self.before, self.last) = (None, None);
    }

    /// The next piece of a folded text, cut between characters. `begins`: does not belong to the one before.
    pub fn add(&mut self, piece: &[u8], begins: bool) -> io::Result<()> {
        // It has been put together from characters.
        let piece = str::from_utf8(piece).map_err(io::Error::other)?;
        if begins {
            (self.before, self.last) = (None, None);
        }
        for c in piece.chars() {
            if let Some((a, b)) = self.before {
                let number = number([a, b, c]);
                let (word, bit) = (number as usize / 64, 1 << (number % 64));
                if self.seen[word] & bit == 0 {
                    self.seen[word] |= bit;
                    self.numbers.push(number);
                }
            }
            self.before = self.last.map(|last| (last, c));
            self.last = Some(c);
        }
        Ok(())
    }

    pub fn are_too_many(&self) -> bool {
        self.numbers.len() > MOST
    }

    /// How many bytes `write` appends.
    pub fn len(&self) -> usize {
        (self.numbers.len() * ROOM).div_ceil(64) * 8
    }

    /// Appends the bits. None at all for a text that has no three characters.
    pub fn write(&self, out: &mut Vec<u8>) {
        let start = out.len();
        out.resize(start + self.len(), 0);
        let bits = &mut out[start..];
        for &number in &self.numbers {
            let (at, bit) = place(number, bits.len());
            bits[at] |= bit;
        }
    }
}

/// What a text must have for all needles to be in it.
pub(super) struct Wanted(Vec<u32>);

impl Wanted {
    /// `needles`: folded. `None` if they are too short to tell anything.
    pub fn new<'a>(needles: impl Iterator<Item = &'a [u8]>) -> Option<Self> {
        let mut numbers = Vec::new();
        for needle in needles {
            let chars: Vec<char> = str::from_utf8(needle).ok()?.chars().collect();
            numbers.extend(chars.windows(3).map(|w| number([w[0], w[1], w[2]])));
        }
        numbers.sort_unstable();
        numbers.dedup();
        (!numbers.is_empty()).then_some(Self(numbers))
    }

    /// Whether they may be in the text that `bits` were written for. "No" is always true.
    pub fn may_be_in(&self, bits: &[u8]) -> bool {
        !bits.is_empty()
            && self.0.iter().all(|&number| {
                let (at, bit) = place(number, bits.len());
                bits[at] & bit != 0
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(pieces: &[&str]) -> Vec<u8> {
        let mut grams = Grams::new();
        // What is left of another text must not matter.
        grams.add("something else".as_bytes(), true).unwrap();
        grams.clear();
        for (i, piece) in pieces.iter().enumerate() {
            grams.add(piece.as_bytes(), i == 0).unwrap();
        }
        let mut out = Vec::new();
        grams.write(&mut out);
        out
    }

    fn wanted(needles: &[&str]) -> Option<Wanted> {
        Wanted::new(needles.iter().map(|n| n.as_bytes()))
    }

    #[test]
    fn every_part_of_a_text_may_be_in_it() {
        let text = "the quick brown лисица €😀 jumps";
        let bits = bits(&["the qu", "", "i", "ck brown лис", "ица €😀 jumps"]);
        let chars: Vec<char> = text.chars().collect();
        for from in 0..chars.len() {
            for to in from + 3..=chars.len() {
                let needle: String = chars[from..to].iter().collect();
                assert!(wanted(&[&needle]).unwrap().may_be_in(&bits), "{needle}");
            }
        }
        for missing in ["elephants", "вълкът", "quickly brown", "the  quick"] {
            assert!(!wanted(&[missing]).unwrap().may_be_in(&bits), "{missing}");
            assert!(!wanted(&["quick", missing]).unwrap().may_be_in(&bits));
        }
    }

    #[test]
    fn short_texts_and_needles() {
        assert!(wanted(&["ab", "жу", "", "😀"]).is_none());
        assert!(wanted(&["ab", "abc"]).is_some());
        for short in ["", "a", "ab", "жу"] {
            let bits = bits(&[short]);
            assert!(bits.is_empty());
            assert!(!wanted(&["abc"]).unwrap().may_be_in(&bits));
        }
        assert!(wanted(&["abc"]).unwrap().may_be_in(&bits(&["abc"])));
    }

    #[test]
    fn too_many_different_ones_are_noticed() {
        let mut grams = Grams::new();
        let mut state = 1u64;
        let mut pieces = 0;
        while !grams.are_too_many() {
            let text: String = (0..1000)
                .filter_map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1);
                    char::from_u32(0x4E00 + (state >> 52) as u32)
                })
                .collect();
            grams.add(text.as_bytes(), false).unwrap();
            pieces += 1;
            assert!(pieces < 1000);
        }
        grams.clear();
        assert!(!grams.are_too_many() && grams.seen.iter().all(|&w| w == 0));
    }
}
