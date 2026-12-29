//! Pure geometry of a file list: where every item is, what is visible, what is under a point, and keyboard steps.
//! Positions are indices into `ViewModel::order`. Coordinates along the scroll axis ("main") are `f64`, because a list of
//! some million rows is taller than `f32` can address precisely.
use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};
use fx_core::view::{GroupSpan, ViewMode};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block {
    pub start: u32,
    pub len: u32,
    /// Start of the block (its header) along the main axis.
    pub pos: f64,
    /// End of the block along the main axis.
    pub end: f64,
    pub collapsed: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    /// Visible area.
    pub size: Vec2,
    /// Height of a Details row.
    pub row: f32,
    /// Height of one line of text.
    pub text: f32,
    /// Column width of the List view.
    pub list_width: f32,
    /// Total width of the Details columns.
    pub details_width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Item(u32),
    /// Index into `blocks`.
    Header(usize),
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

#[derive(Clone, Debug)]
pub struct Layout {
    /// The list scrolls sideways (List view).
    pub horizontal: bool,
    pub grouped: bool,
    pub per_line: u32,
    pub cell: Vec2,
    /// Size of a group header: along the main axis for vertical lists, height of the strip above the items for List view.
    pub head: f32,
    pub blocks: Vec<Block>,
    /// Extent of the content along the main axis.
    pub total: f64,
    /// Extent of the content across it.
    pub cross: f32,
}

/// Icon edge length in points. `row`: height of a Details row.
pub fn icon_size(mode: ViewMode, row: f32) -> f32 {
    match mode {
        ViewMode::ExtraLarge => 256.0,
        ViewMode::Large => 96.0,
        ViewMode::Medium | ViewMode::Tiles => 48.0,
        ViewMode::Content => 40.0,
        ViewMode::Small | ViewMode::List | ViewMode::Details if row < 30.0 => 18.0,
        ViewMode::Small | ViewMode::List | ViewMode::Details => 22.0,
    }
}

/// Space around the icon inside its tile, and around the tile inside its cell.
pub const TILE_PAD: f32 = 12.0;
pub const TILE_GAP: f32 = 6.0;

/// Icon above a centred name.
pub fn is_icon_grid(mode: ViewMode) -> bool {
    matches!(
        mode,
        ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium
    )
}

pub const HEADER: f32 = 34.0;

impl Layout {
    pub fn new(
        mode: ViewMode,
        len: usize,
        groups: &[GroupSpan],
        collapsed: &dyn Fn(&str) -> bool,
        m: Metrics,
    ) -> Self {
        let horizontal = mode == ViewMode::List;
        let grouped = !groups.is_empty();
        let head = if grouped { HEADER } else { 0.0 };
        let icon = icon_size(mode, m.row);
        // Tile, name below it, a little air.
        let tile = icon + 2.0 * TILE_PAD;
        let high = TILE_GAP + tile + 5.0 + m.text * 2.0 + TILE_GAP;
        let two_lines = m.text * 2.0;
        let wanted = match mode {
            ViewMode::ExtraLarge => vec2(tile + 2.0 * TILE_GAP, high),
            ViewMode::Large => vec2(tile + 4.0 * TILE_GAP, high),
            ViewMode::Medium => vec2(tile + 6.0 * TILE_GAP, high),
            ViewMode::Small => vec2(m.list_width.min(240.0), m.row.max(20.0)),
            ViewMode::List => vec2(m.list_width, m.row.max(20.0)),
            ViewMode::Details => vec2(m.details_width.max(m.size.x), m.row),
            ViewMode::Tiles => vec2(270.0, (m.text * 3.0 + 16.0).max(icon + 20.0)),
            ViewMode::Content => vec2(m.size.x, (two_lines + 18.0).max(icon + 18.0)),
        };
        let (per_line, cell) = match mode {
            ViewMode::Details | ViewMode::Content => (1, wanted),
            ViewMode::List => {
                let n = ((m.size.y - head) / wanted.y).floor().max(1.0);
                (n as u32, wanted)
            }
            _ => {
                let n = (m.size.x / wanted.x).floor().max(1.0);
                (n as u32, vec2((m.size.x / n).max(1.0), wanted.y))
            }
        };
        let line = f64::from(if horizontal { cell.x } else { cell.y });
        let head_main = if horizontal { 0.0 } else { f64::from(head) };
        let mut blocks = Vec::with_capacity(groups.len().max(1));
        let mut pos = 0.0;
        let mut add = |start: u32, len: u32, collapsed: bool| {
            let lines = if collapsed { 0 } else { len.div_ceil(per_line) };
            // A collapsed group of the List view still needs room for its header.
            let lines = if collapsed && horizontal { 1 } else { lines };
            let end = pos + head_main + f64::from(lines) * line;
            blocks.push(Block {
                start,
                len,
                pos,
                end,
                collapsed,
            });
            pos = end;
        };
        if grouped {
            for g in groups {
                add(g.start, g.len, collapsed(&g.label));
            }
        } else if len > 0 {
            add(0, len as u32, false);
        }
        let cross = if horizontal {
            head + per_line as f32 * cell.y
        } else {
            per_line as f32 * cell.x
        };
        Self {
            horizontal,
            grouped,
            per_line,
            cell,
            head,
            blocks,
            total: pos,
            cross,
        }
    }

    fn line(&self) -> f64 {
        f64::from(if self.horizontal {
            self.cell.x
        } else {
            self.cell.y
        })
    }
    fn slot(&self) -> f32 {
        if self.horizontal {
            self.cell.y
        } else {
            self.cell.x
        }
    }
    /// Start of the items of a block along the main axis.
    fn items_at(&self, b: &Block) -> f64 {
        if self.horizontal {
            b.pos
        } else {
            b.pos + f64::from(self.head)
        }
    }
    fn cross_start(&self) -> f32 {
        if self.horizontal { self.head } else { 0.0 }
    }
    pub fn content_size(&self) -> Vec2 {
        if self.horizontal {
            vec2(self.total as f32, self.cross)
        } else {
            vec2(self.cross, self.total as f32)
        }
    }

    pub fn block_of(&self, pos: u32) -> Option<usize> {
        let i = self
            .blocks
            .partition_point(|b| b.start <= pos)
            .checked_sub(1)?;
        let b = &self.blocks[i];
        (pos - b.start < b.len).then_some(i)
    }

    /// (main start, cross start) of an item; `None` if it does not exist or its group is collapsed.
    pub fn place(&self, pos: u32) -> Option<(f64, f32)> {
        let b = &self.blocks[self.block_of(pos)?];
        if b.collapsed {
            return None;
        }
        let i = pos - b.start;
        let main = self.items_at(b) + f64::from(i / self.per_line) * self.line();
        Some((
            main,
            self.cross_start() + (i % self.per_line) as f32 * self.slot(),
        ))
    }

    /// Screen rectangle of an item. `origin` = top-left of the visible area, `offset` = scroll position.
    pub fn rect(&self, pos: u32, origin: Pos2, offset: (f64, f64)) -> Option<Rect> {
        let (main, cross) = self.place(pos)?;
        Some(Rect::from_min_size(
            self.to_screen(main, f64::from(cross), origin, offset),
            self.cell,
        ))
    }

    pub fn to_screen(&self, main: f64, cross: f64, origin: Pos2, offset: (f64, f64)) -> Pos2 {
        let (x, y) = if self.horizontal {
            (main, cross)
        } else {
            (cross, main)
        };
        pos2(
            origin.x + (x - offset.0) as f32,
            origin.y + (y - offset.1) as f32,
        )
    }

    /// (main, cross) of a screen point.
    pub fn to_content(&self, p: Pos2, origin: Pos2, offset: (f64, f64)) -> (f64, f64) {
        let x = f64::from(p.x - origin.x) + offset.0;
        let y = f64::from(p.y - origin.y) + offset.1;
        if self.horizontal { (x, y) } else { (y, x) }
    }

    /// Screen rectangle of a group header.
    pub fn header_rect(&self, block: usize, origin: Pos2, offset: (f64, f64)) -> Option<Rect> {
        let b = self.blocks.get(block).filter(|_| self.grouped)?;
        let min = self.to_screen(b.pos, 0.0, origin, offset);
        let width = if self.horizontal {
            (b.end - b.pos) as f32
        } else {
            self.cross
        };
        Some(Rect::from_min_size(min, vec2(width, self.head)))
    }

    /// Blocks touching the given main range.
    pub fn visible_blocks(&self, main: Range<f64>) -> Range<usize> {
        let first = self.blocks.partition_point(|b| b.end <= main.start);
        let last = self.blocks.partition_point(|b| b.pos < main.end);
        first..last.max(first)
    }

    fn lines_in(&self, b: &Block, main: &Range<f64>) -> Range<u32> {
        if b.collapsed || main.end <= main.start {
            return 0..0;
        }
        let at = self.items_at(b);
        let lines = b.len.div_ceil(self.per_line);
        let first = ((main.start - at) / self.line())
            .floor()
            .clamp(0.0, f64::from(lines)) as u32;
        let last = ((main.end - at) / self.line())
            .ceil()
            .clamp(0.0, f64::from(lines)) as u32;
        first..last.max(first)
    }

    /// Items touching the given main range, as contiguous ranges of positions.
    pub fn visible_items(&self, main: Range<f64>) -> Vec<Range<u32>> {
        self.blocks[self.visible_blocks(main.clone())]
            .iter()
            .filter_map(|b| {
                let lines = self.lines_in(b, &main);
                let first = b.start + lines.start * self.per_line;
                let last = b.start + (lines.end * self.per_line).min(b.len);
                (first < last).then_some(first..last)
            })
            .collect()
    }

    pub fn hit(&self, main: f64, cross: f64) -> Hit {
        if main < 0.0 || cross < 0.0 {
            return Hit::Empty;
        }
        let i = self.blocks.partition_point(|b| b.end <= main);
        let Some(b) = self.blocks.get(i).filter(|b| b.pos <= main) else {
            return Hit::Empty;
        };
        let in_header = if self.horizontal {
            cross < f64::from(self.head)
        } else {
            main < self.items_at(b)
        };
        if self.grouped && in_header {
            return Hit::Header(i);
        }
        if b.collapsed {
            return Hit::Empty;
        }
        let line = ((main - self.items_at(b)) / self.line()).floor();
        let slot = ((cross - f64::from(self.cross_start())) / f64::from(self.slot())).floor();
        if line < 0.0 || slot < 0.0 || slot >= f64::from(self.per_line) {
            return Hit::Empty;
        }
        let item = line as u64 * u64::from(self.per_line) + slot as u64;
        if item < u64::from(b.len) {
            Hit::Item(b.start + item as u32)
        } else {
            Hit::Empty
        }
    }

    /// Items whose cell (shrunk by `margin`) touches a rectangle given in content coordinates.
    pub fn in_rect(&self, main: Range<f64>, cross: Range<f64>, margin: f32) -> Vec<u32> {
        let m = f64::from(margin);
        // Shrinking every cell is the same as shrinking the rectangle's reach on each side.
        let slot = f64::from(self.slot());
        let start = f64::from(self.cross_start());
        let mut out = Vec::new();
        for b in &self.blocks[self.visible_blocks(main.clone())] {
            for line in self.lines_in(b, &main) {
                let top = self.items_at(b) + f64::from(line) * self.line();
                if top + self.line() - m <= main.start || top + m >= main.end {
                    continue;
                }
                let base = line * self.per_line;
                for s in 0..self.per_line.min(b.len - base) {
                    let left = start + f64::from(s) * slot;
                    if left + slot - m > cross.start && left + m < cross.end {
                        out.push(b.start + base + s);
                    }
                }
            }
        }
        out
    }

    fn open_block(&self, mut i: usize, forward: bool) -> Option<&Block> {
        loop {
            let b = self.blocks.get(i)?;
            if !b.collapsed && b.len > 0 {
                return Some(b);
            }
            i = if forward { i + 1 } else { i.checked_sub(1)? };
        }
    }
    pub fn first(&self) -> Option<u32> {
        self.open_block(0, true).map(|b| b.start)
    }
    pub fn last(&self) -> Option<u32> {
        self.open_block(self.blocks.len().checked_sub(1)?, false)
            .map(|b| b.start + b.len - 1)
    }

    fn step_one(&self, pos: u32, forward: bool) -> Option<u32> {
        let i = self.block_of(pos)?;
        let b = &self.blocks[i];
        if forward {
            if !b.collapsed && pos + 1 < b.start + b.len {
                Some(pos + 1)
            } else {
                self.open_block(i + 1, true).map(|b| b.start)
            }
        } else if !b.collapsed && pos > b.start {
            Some(pos - 1)
        } else {
            self.open_block(i.checked_sub(1)?, false)
                .map(|b| b.start + b.len - 1)
        }
    }

    fn step_line(&self, pos: u32, forward: bool) -> Option<u32> {
        let i = self.block_of(pos)?;
        let b = &self.blocks[i];
        let (line, slot) = (
            (pos - b.start) / self.per_line,
            (pos - b.start) % self.per_line,
        );
        if forward {
            let next = (line + 1) * self.per_line;
            if !b.collapsed && next < b.len {
                return Some(b.start + (next + slot).min(b.len - 1));
            }
            let b = self.open_block(i + 1, true)?;
            Some(b.start + slot.min(b.len - 1))
        } else {
            if !b.collapsed && line > 0 {
                return Some(pos - self.per_line);
            }
            let b = self.open_block(i.checked_sub(1)?, false)?;
            let last_line = (b.len - 1) / self.per_line * self.per_line;
            Some(b.start + (last_line + slot).min(b.len - 1))
        }
    }

    /// Target of a navigation key. `None` = nowhere to go. `page` = visible extent along the main axis.
    pub fn step(&self, pos: u32, step: Step, page: f32) -> Option<u32> {
        let single = self.per_line == 1 && !self.horizontal;
        match step {
            Step::Home => self.first(),
            Step::End => self.last(),
            Step::Up if self.horizontal => self.step_one(pos, false),
            Step::Down if self.horizontal => self.step_one(pos, true),
            Step::Left if self.horizontal => self.step_line(pos, false),
            Step::Right if self.horizontal => self.step_line(pos, true),
            Step::Up => self.step_line(pos, false),
            Step::Down => self.step_line(pos, true),
            Step::Left | Step::Right if single => None,
            Step::Left => self.step_one(pos, false),
            Step::Right => self.step_one(pos, true),
            Step::PageUp | Step::PageDown => {
                let lines = (f64::from(page) / self.line()).floor().max(2.0) as usize - 1;
                let forward = step == Step::PageDown;
                let mut at = pos;
                for _ in 0..lines {
                    match self.step_line(at, forward) {
                        Some(p) => at = p,
                        None => {
                            // Less than a page left: go to the very end, like Explorer.
                            at = if forward { self.last()? } else { self.first()? };
                            break;
                        }
                    }
                }
                (at != pos).then_some(at)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics(w: f32, h: f32) -> Metrics {
        Metrics {
            size: vec2(w, h),
            row: 26.0,
            text: 16.0,
            list_width: 200.0,
            details_width: 500.0,
        }
    }
    fn span(label: &str, start: u32, len: u32) -> GroupSpan {
        GroupSpan {
            label: label.into(),
            start,
            len,
        }
    }
    const MODES: [ViewMode; 8] = [
        ViewMode::ExtraLarge,
        ViewMode::Large,
        ViewMode::Medium,
        ViewMode::Small,
        ViewMode::List,
        ViewMode::Details,
        ViewMode::Tiles,
        ViewMode::Content,
    ];

    #[test]
    fn every_item_is_found_where_it_is_placed() {
        let groups = [
            span("a", 0, 7),
            span("b", 7, 1),
            span("c", 8, 30),
            span("d", 38, 12),
        ];
        for mode in MODES {
            for groups in [&[][..], &groups[..]] {
                let l = Layout::new(mode, 50, groups, &|g| g == "c", metrics(800.0, 600.0));
                for pos in 0..50 {
                    let Some((main, cross)) = l.place(pos) else {
                        assert!(
                            (8..38).contains(&pos) && !groups.is_empty(),
                            "{mode:?} {pos}"
                        );
                        continue;
                    };
                    assert_eq!(
                        l.hit(main + 5.0, f64::from(cross) + 5.0),
                        Hit::Item(pos),
                        "{mode:?} {pos}"
                    );
                    let vis = l.visible_items(main + 1.0..main + 2.0);
                    assert!(
                        vis.iter().any(|r| r.contains(&pos)),
                        "{mode:?} {pos} {vis:?}"
                    );
                }
                assert!(l.place(50).is_none());
            }
        }
    }

    #[test]
    fn only_visible_rows_are_listed() {
        let l = Layout::new(
            ViewMode::Details,
            5_000_000,
            &[],
            &|_| false,
            metrics(800.0, 600.0),
        );
        let top = 4_000_000.0 * 26.0;
        let v = l.visible_items(top..top + 600.0);
        assert_eq!(v, vec![4_000_000..4_000_024]);
        assert!((l.total - 130_000_000.0).abs() < 1.0);
    }

    #[test]
    fn steps_cross_groups_and_skip_collapsed_ones() {
        let groups = [span("a", 0, 3), span("b", 3, 5), span("c", 8, 4)];
        let l = Layout::new(
            ViewMode::Details,
            12,
            &groups,
            &|g| g == "b",
            metrics(800.0, 600.0),
        );
        assert_eq!(l.step(2, Step::Down, 600.0), Some(8));
        assert_eq!(l.step(8, Step::Up, 600.0), Some(2));
        assert_eq!(l.step(11, Step::Down, 600.0), None);
        assert_eq!(l.step(0, Step::Up, 600.0), None);
        assert_eq!(l.step(0, Step::End, 600.0), Some(11));
        assert_eq!(
            l.step(4, Step::Down, 600.0),
            Some(8),
            "focus inside a collapsed group"
        );
        assert_eq!(l.step(0, Step::PageDown, 600.0), Some(11));
        assert_eq!(l.step(1, Step::Left, 600.0), None);
    }

    #[test]
    fn grid_steps_clamp_to_short_lines() {
        let l = Layout::new(ViewMode::Large, 10, &[], &|_| false, metrics(580.0, 600.0));
        assert_eq!(l.per_line, 4);
        assert_eq!(l.step(3, Step::Down, 600.0), Some(7));
        assert_eq!(l.step(7, Step::Down, 600.0), Some(9));
        assert_eq!(l.step(9, Step::Down, 600.0), None);
        assert_eq!(l.step(3, Step::Right, 600.0), Some(4));
        assert_eq!(l.step(4, Step::Left, 600.0), Some(3));
    }

    #[test]
    fn list_view_flows_in_columns() {
        let l = Layout::new(ViewMode::List, 100, &[], &|_| false, metrics(800.0, 260.0));
        assert_eq!(l.per_line, 10);
        assert_eq!(l.step(0, Step::Right, 800.0), Some(10));
        assert_eq!(l.step(9, Step::Down, 800.0), Some(10));
        assert_eq!(l.place(10), Some((200.0, 0.0)));
    }

    #[test]
    fn rectangle_selection() {
        let l = Layout::new(ViewMode::Large, 10, &[], &|_| false, metrics(580.0, 600.0));
        let (w, h) = (f64::from(l.cell.x), f64::from(l.cell.y));
        assert_eq!(
            l.in_rect(10.0..h + 20.0, w + 10.0..2.0 * w + 20.0, 4.0),
            vec![1, 2, 5, 6]
        );
        assert_eq!(l.in_rect(0.0..3.0, 0.0..500.0, 4.0), Vec::<u32>::new());
        let l = Layout::new(
            ViewMode::Details,
            100_000,
            &[],
            &|_| false,
            metrics(500.0, 600.0),
        );
        assert_eq!(l.in_rect(0.0..l.total, 0.0..10.0, 0.0).len(), 100_000);
    }

    #[test]
    fn degenerate_sizes_do_not_panic() {
        for mode in MODES {
            for size in [(0.0, 0.0), (1.0, 1.0), (-5.0, -5.0)] {
                let l = Layout::new(
                    mode,
                    3,
                    &[span("a", 0, 3)],
                    &|_| false,
                    metrics(size.0, size.1),
                );
                assert!(l.per_line >= 1);
                l.visible_items(0.0..100.0);
                l.hit(0.0, 0.0);
                l.step(0, Step::PageDown, size.1);
            }
            let empty = Layout::new(mode, 0, &[], &|_| false, metrics(100.0, 100.0));
            assert_eq!(
                (empty.first(), empty.last(), empty.hit(5.0, 5.0)),
                (None, None, Hit::Empty)
            );
            assert_eq!(empty.step(0, Step::Down, 10.0), None);
        }
    }
}
