/// Selection over *entry indices* (not view positions), so sorting and filtering never change what is selected.
/// `anchor`/`focus` are entry indices too. Methods taking `order` use `ViewModel::order`.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    bits: Vec<u64>,
    count: usize,
    pub anchor: Option<u32>,
    pub focus: Option<u32>,
}

impl Selection {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.count
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    pub fn contains(&self, idx: u32) -> bool {
        self.bits
            .get(idx as usize / 64)
            .is_some_and(|w| w >> (idx % 64) & 1 == 1)
    }
    pub fn insert(&mut self, idx: u32) {
        let word = idx as usize / 64;
        if word >= self.bits.len() {
            self.bits.resize(word + 1, 0);
        }
        let bit = 1 << (idx % 64);
        self.count += usize::from(self.bits[word] & bit == 0);
        self.bits[word] |= bit;
    }
    pub fn remove(&mut self, idx: u32) {
        if self.contains(idx) {
            self.bits[idx as usize / 64] &= !(1 << (idx % 64));
            self.count -= 1;
        }
    }
    /// Clears the selected items and the anchor; focus stays.
    pub fn clear(&mut self) {
        self.deselect_all();
        self.anchor = None;
    }
    fn deselect_all(&mut self) {
        self.bits.clear();
        self.count = 0;
    }
    /// Plain click.
    pub fn select_only(&mut self, idx: u32) {
        self.deselect_all();
        self.insert(idx);
        self.anchor = Some(idx);
        self.focus = Some(idx);
    }
    /// Ctrl+click.
    pub fn toggle(&mut self, idx: u32) {
        if self.contains(idx) {
            self.remove(idx);
        } else {
            self.insert(idx);
        }
        self.anchor = Some(idx);
        self.focus = Some(idx);
    }
    /// Shift+click / Shift+arrow: anchor..=idx in view order. `additive` (Ctrl+Shift) keeps the existing selection.
    ///
    /// The anchor stays put, so repeated calls grow and shrink the range. When it is unset or not in view, the focused
    /// item takes its place, or else `idx`. Does nothing when `idx` itself is not in view.
    pub fn select_range(&mut self, order: &[u32], idx: u32, additive: bool) {
        let position = |wanted: u32| order.iter().position(|&i| i == wanted);
        let Some(end) = position(idx) else { return };
        let start = self
            .anchor
            .and_then(position)
            .or_else(|| self.focus.and_then(position))
            .unwrap_or(end);
        if !additive {
            self.deselect_all();
        }
        for &i in &order[start.min(end)..=start.max(end)] {
            self.insert(i);
        }
        self.anchor = Some(order[start]);
        self.focus = Some(idx);
    }
    pub fn select_all(&mut self, order: &[u32]) {
        self.deselect_all();
        for &i in order {
            self.insert(i);
        }
    }
    pub fn invert(&mut self, order: &[u32]) {
        let old = std::mem::take(&mut self.bits);
        let old = Self {
            bits: old,
            ..Self::default()
        };
        self.count = 0;
        for &i in order {
            if !old.contains(i) {
                self.insert(i);
            }
        }
    }
    /// Marquee: selection becomes `base` XOR-free union with `hits` (or toggled against `base` when `toggle`).
    /// Anchor and focus are left alone.
    pub fn set_marquee(&mut self, base: &Selection, hits: &[u32], toggle: bool) {
        self.bits.clone_from(&base.bits);
        self.count = base.count;
        for &i in hits {
            // Decided by `base`, so an index listed twice is not toggled twice.
            if toggle && base.contains(i) {
                self.remove(i);
            } else {
                self.insert(i);
            }
        }
    }
    /// Selected entry indices, ascending.
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.bits.iter().enumerate().flat_map(|(w, &bits)| {
            std::iter::successors(Some(bits), |b| Some(b & b.wrapping_sub(1)))
                .take_while(|&b| b != 0)
                .map(move |b| w as u32 * 64 + b.trailing_zeros())
        })
    }
    /// Drop items no longer visible (after a filter change), including anchor and focus.
    pub fn retain_visible(&mut self, order: &[u32]) {
        let mut visible = Self::new();
        for &i in order {
            visible.insert(i);
        }
        self.anchor = self.anchor.filter(|&i| visible.contains(i));
        self.focus = self.focus.filter(|&i| visible.contains(i));
        for (word, seen) in self
            .bits
            .iter_mut()
            .zip(visible.bits.iter().chain(std::iter::repeat(&0)))
        {
            *word &= seen;
        }
        self.count = self.bits.iter().map(|w| w.count_ones() as usize).sum();
    }
    /// After a refresh: `map(old_index) -> new_index`.
    pub fn remap(&mut self, map: &dyn Fn(u32) -> Option<u32>) {
        let mut new = Self {
            anchor: self.anchor.and_then(map),
            focus: self.focus.and_then(map),
            ..Self::default()
        };
        for i in self.iter().filter_map(map) {
            new.insert(i);
        }
        *self = new;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::BTreeSet;

    fn items(s: &Selection) -> Vec<u32> {
        s.iter().collect()
    }

    #[test]
    fn clicks() {
        let mut s = Selection::new();
        s.select_only(5);
        s.toggle(200);
        assert_eq!(items(&s), [5, 200]);
        assert_eq!((s.anchor, s.focus), (Some(200), Some(200)));
        s.toggle(5);
        assert_eq!(items(&s), [200]);
        assert_eq!(s.anchor, Some(5));
        s.clear();
        assert!(s.is_empty());
        assert_eq!((s.anchor, s.focus), (None, Some(5)));
        s.remove(1_000_000);
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn ranges_follow_the_view_and_keep_the_anchor() {
        let order = [9, 3, 7, 1, 5];
        let mut s = Selection::new();
        s.select_only(7);
        s.select_range(&order, 5, false);
        assert_eq!(items(&s), [1, 5, 7]);
        s.select_range(&order, 1, false);
        assert_eq!(items(&s), [1, 7]);
        s.select_range(&order, 9, false);
        assert_eq!(items(&s), [3, 7, 9]);
        assert_eq!((s.anchor, s.focus), (Some(7), Some(9)));
        s.toggle(5);
        s.select_range(&order, 1, true);
        assert_eq!(items(&s), [1, 3, 5, 7, 9]);
    }

    #[test]
    fn ranges_without_a_visible_anchor() {
        let order = [9, 3, 7, 1, 5];
        let mut s = Selection {
            anchor: Some(4),
            focus: Some(3),
            ..Selection::default()
        };
        s.select_range(&order, 1, false);
        assert_eq!((items(&s), s.anchor), (vec![1, 3, 7], Some(3)));
        let mut s = Selection {
            anchor: Some(4),
            focus: Some(8),
            ..Selection::default()
        };
        s.select_range(&order, 1, false);
        assert_eq!((items(&s), s.anchor, s.focus), (vec![1], Some(1), Some(1)));
        s.select_range(&order, 4, false);
        assert_eq!(
            (items(&s), s.focus),
            (vec![1], Some(1)),
            "a hidden target changes nothing"
        );
        s.select_range(&[], 1, false);
        assert_eq!(items(&s), [1]);
    }

    #[test]
    fn marquee() {
        let mut base = Selection::new();
        base.insert(1);
        base.insert(2);
        let mut s = Selection::new();
        s.set_marquee(&base, &[2, 3, 3], false);
        assert_eq!(items(&s), [1, 2, 3]);
        s.set_marquee(&base, &[2, 3, 2, 3], true);
        assert_eq!(items(&s), [1, 3]);
        s.set_marquee(&base, &[], true);
        assert_eq!(items(&s), [1, 2]);
    }

    #[test]
    fn random_operations_agree_with_a_set() {
        const N: u32 = 300;
        let mut rng = Rng::new(11);
        let mut s = Selection::new();
        let mut set = BTreeSet::new();
        for step in 0..20_000 {
            let i = rng.below(N as usize) as u32;
            let mut order: Vec<u32> = (0..N).filter(|_| rng.below(3) > 0).collect();
            rng.shuffle(&mut order);
            match rng.below(11) {
                0 | 1 => {
                    s.insert(i);
                    set.insert(i);
                }
                2 => {
                    s.remove(i);
                    set.remove(&i);
                }
                3 => {
                    s.toggle(i);
                    if !set.remove(&i) {
                        set.insert(i);
                    }
                }
                4 if step % 7 == 0 => {
                    s.select_only(i);
                    set = [i].into();
                }
                5 => {
                    let additive = rng.below(2) == 0;
                    let at = |x: Option<u32>| x.and_then(|x| order.iter().position(|&o| o == x));
                    if let Some(end) = at(Some(i)) {
                        let start = at(s.anchor).or(at(s.focus)).unwrap_or(end);
                        if !additive {
                            set.clear();
                        }
                        set.extend(&order[start.min(end)..=start.max(end)]);
                    }
                    s.select_range(&order, i, additive);
                }
                6 if step % 5 == 0 => {
                    s.select_all(&order);
                    set = order.iter().copied().collect();
                }
                7 => {
                    s.invert(&order);
                    set = order.iter().copied().filter(|o| !set.contains(o)).collect();
                }
                8 => {
                    let (base, hits, toggle) = (
                        s.clone(),
                        &order[..rng.below(order.len())],
                        rng.below(2) == 0,
                    );
                    s.set_marquee(&base, hits, toggle);
                    for h in hits {
                        if toggle && base.contains(*h) {
                            set.remove(h);
                        } else {
                            set.insert(*h);
                        }
                    }
                }
                9 => {
                    s.retain_visible(&order);
                    set.retain(|x| order.contains(x));
                    assert!(s.focus.is_none_or(|f| order.contains(&f)));
                }
                10 => {
                    let map = |x: u32| (x % 5 != 0).then_some(x * 7 % N);
                    s.remap(&map);
                    set = set.into_iter().filter_map(map).collect();
                }
                _ => {}
            }
            assert_eq!(s.len(), set.len());
            assert!(s.iter().eq(set.iter().copied()));
            assert_eq!(s.contains(i), set.contains(&i));
            assert_eq!(s.is_empty(), set.is_empty());
        }
    }
}
