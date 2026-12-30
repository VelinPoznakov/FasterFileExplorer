use crate::Location;
use crate::location::same_path;

const MAX_ITEMS: usize = 200;

/// Back/forward stack of a pane.
#[derive(Clone, Debug)]
pub struct History {
    items: Vec<Location>,
    pos: usize,
}

impl History {
    pub fn new(start: Location) -> Self {
        Self {
            items: vec![start],
            pos: 0,
        }
    }
    pub fn current(&self) -> &Location {
        &self.items[self.pos]
    }
    /// Navigate: drops the forward part; no-op when equal to the current location. Bounded to 200 entries.
    pub fn push(&mut self, loc: Location) {
        let same = match (self.current(), &loc) {
            (Location::Folder(a), Location::Folder(b)) => same_path(a, b),
            (a, b) => a == b,
        };
        if same {
            return;
        }
        self.items.truncate(self.pos + 1);
        self.items.push(loc);
        if self.items.len() > MAX_ITEMS {
            self.items.remove(0);
        }
        self.pos = self.items.len() - 1;
    }
    pub fn can_back(&self) -> bool {
        self.pos > 0
    }
    pub fn can_forward(&self) -> bool {
        self.pos + 1 < self.items.len()
    }
    pub fn back(&mut self) -> Option<&Location> {
        self.go(-1)
    }
    pub fn forward(&mut self) -> Option<&Location> {
        self.go(1)
    }
    /// Jump by a signed offset (history dropdown). `None` (and no movement) when that is out of range.
    pub fn go(&mut self, delta: isize) -> Option<&Location> {
        let pos = self.pos.checked_add_signed(delta)?;
        let loc = self.items.get(pos)?;
        self.pos = pos;
        Some(loc)
    }
    pub fn back_items(&self) -> &[Location] {
        &self.items[..self.pos]
    }
    pub fn forward_items(&self) -> &[Location] {
        &self.items[self.pos + 1..]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::path;

    fn dir(n: usize) -> Location {
        Location::Folder(format!("C:\\{n}").into())
    }

    #[test]
    fn navigation() {
        let mut h = History::new(Location::Home);
        assert!(!h.can_back() && !h.can_forward());
        assert_eq!(h.back(), None);
        assert_eq!(h.forward(), None);
        h.push(dir(1));
        h.push(dir(2));
        h.push(dir(2));
        h.push(dir(3));
        assert_eq!(h.back_items(), [Location::Home, dir(1), dir(2)]);
        assert_eq!(h.back(), Some(&dir(2)));
        assert_eq!(h.go(-2), Some(&Location::Home));
        assert_eq!(h.go(-1), None);
        assert_eq!(h.go(isize::MIN), None);
        assert_eq!(h.go(isize::MAX), None);
        assert_eq!(h.current(), &Location::Home);
        assert_eq!(h.go(3), Some(&dir(3)));
        assert_eq!(h.go(4), None);
        h.go(-2);
        assert_eq!(h.forward_items(), [dir(2), dir(3)]);
        h.push(dir(9));
        assert!(!h.can_forward());
        assert_eq!(h.back_items(), [Location::Home, dir(1)]);
    }

    #[test]
    fn same_folder_in_other_case_is_not_a_navigation() {
        let mut h = History::new(Location::Folder(path(r"C:\Users")));
        h.push(Location::Folder(path(r"c:\users\")));
        assert!(!h.can_back());
    }

    #[test]
    fn bounded() {
        let mut h = History::new(Location::Home);
        for i in 0..500 {
            h.push(dir(i));
        }
        assert_eq!(h.back_items().len(), MAX_ITEMS - 1);
        assert_eq!(h.current(), &dir(499));
        assert_eq!(h.back_items()[0], dir(300));
    }
}
