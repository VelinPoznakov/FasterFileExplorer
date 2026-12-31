//! The map: blocks as large as the files and folders they stand for.
use super::layout::squarify;
use super::view::small_items;
use crate::chrome::theme::Theme;
use crate::chrome::{fonts, widgets};
use eframe::egui::{Color32, Mesh, Pos2, Rect, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use fx_core::format;
use fx_core::kind::FileKind;
use fx_fs::usage::{Item, Part, Usage};
use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;

/// Folders are opened this many levels deep.
const LEVELS: u8 = 2;
/// Whatever would become smaller is drawn as one block together with everything else that is too small.
const LEAST_AREA: f32 = 40.0;
/// Height of the line with the name of a folder.
const HEADER: f32 = 18.0;
/// Space around what is in a folder.
const EDGE: f32 = 3.0;
/// A folder shows its contents from this size on.
const ROOM: eframe::egui::Vec2 = vec2(44.0, 40.0);
/// Smaller blocks have sharp corners, which costs next to nothing even for thousands of them.
const ROUND: f32 = 22.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Item(Item),
    /// Many small files and folders of this folder.
    Rest {
        folder: u32,
        count: u64,
    },
}

#[derive(Clone, Debug)]
pub struct Block {
    pub rect: Rect,
    pub what: What,
    pub bytes: u64,
    pub kind: FileKind,
    depth: u8,
    /// Contents are drawn inside.
    open: bool,
}

pub fn kind_of(name: &OsStr) -> FileKind {
    let ext = Path::new(name).extension().unwrap_or_default();
    FileKind::from_ext(&ext.to_string_lossy())
}

/// Blocks for everything in a folder. Those inside others come after them.
pub fn blocks(usage: &Usage, parts: &[Part], folder: u32, area: Rect) -> Vec<Block> {
    let mut out = Vec::new();
    fill(usage, parts, folder, area, 0, &mut out);
    out
}

fn fill(usage: &Usage, parts: &[Part], folder: u32, area: Rect, depth: u8, out: &mut Vec<Block>) {
    let total: u64 = parts.iter().fold(0, |sum, p| sum.saturating_add(p.bytes));
    if total == 0 || !area.is_positive() {
        return;
    }
    let scale = f64::from(area.area()) / total as f64;
    let own = parts.partition_point(|p| {
        !matches!(p.item, Item::Others(_)) && p.bytes as f64 * scale >= f64::from(LEAST_AREA)
    });
    let (single, small) = parts.split_at(own);
    let mut sizes: Vec<u64> = single.iter().map(|p| p.bytes).collect();
    let rest = small
        .iter()
        .fold(0u64, |sum, p| sum.saturating_add(p.bytes));
    sizes.push(rest);
    let rects = squarify(&sizes, area);
    for (part, &rect) in single.iter().zip(&rects) {
        let is_folder = matches!(part.item, Item::Folder(_));
        let open = is_folder && depth < LEVELS && rect.width() >= ROOM.x && rect.height() >= ROOM.y;
        out.push(Block {
            rect,
            what: What::Item(part.item),
            bytes: part.bytes,
            kind: if is_folder {
                FileKind::Folder
            } else {
                kind_of(usage.name(part.item))
            },
            depth,
            open,
        });
        if let (Item::Folder(id), true) = (part.item, open) {
            let inside =
                Rect::from_min_max(rect.min + vec2(EDGE, HEADER), rect.max - vec2(EDGE, EDGE));
            fill(usage, &usage.parts(id), id, inside, depth + 1, out);
        }
    }
    if rest > 0 {
        let count = small.iter().map(|p| match p.item {
            Item::Others(folder) => usage.others(folder),
            _ => 1,
        });
        out.push(Block {
            rect: rects[own],
            what: What::Rest {
                folder,
                count: count.sum(),
            },
            bytes: rest,
            kind: FileKind::Other,
            depth,
            open: false,
        });
    }
}

/// The map of one folder in one place, made once and then only drawn.
pub struct Picture {
    pub area: Rect,
    pub blocks: Vec<Block>,
    shapes: Vec<Shape>,
    labels: Vec<Label>,
    /// For another theme or another scale it has to be made again.
    look: (bool, f32),
}

struct Label {
    at: Pos2,
    width: f32,
    name: String,
    /// In the line below.
    size: Option<String>,
    heading: bool,
}

impl Picture {
    pub fn new(ui: &Ui, t: &Theme, usage: &Usage, parts: &[Part], folder: u32, area: Rect) -> Self {
        let blocks = blocks(usage, parts, folder, area);
        let mut shapes = Vec::new();
        let mut small = Mesh::default();
        for block in &blocks {
            let fill = color(t, block);
            let rect = shown(ui, block.rect);
            if rect.width().min(rect.height()) >= ROUND || block.open {
                shapes.push(Shape::rect_filled(rect, 4.0, fill));
            } else {
                small.add_colored_rect(rect, fill);
            }
        }
        // Nothing is ever inside a small one, so they may come last.
        shapes.push(Shape::Mesh(Arc::new(small)));
        let labels = blocks.iter().filter_map(|b| label(usage, b)).collect();
        Self {
            area,
            blocks,
            shapes,
            labels,
            look: (t.dark, ui.pixels_per_point()),
        }
    }

    pub fn is_for(&self, ui: &Ui, t: &Theme, area: Rect) -> bool {
        self.area == area && self.look == (t.dark, ui.pixels_per_point())
    }

    pub fn at(&self, pos: Pos2) -> Option<&Block> {
        self.blocks.iter().rev().find(|b| b.rect.contains(pos))
    }

    pub fn paint(&self, ui: &Ui, t: &Theme) {
        ui.painter().extend(self.shapes.iter().cloned());
        for label in &self.labels {
            let font = if label.heading {
                fonts::medium(12.5)
            } else {
                widgets::small(ui)
            };
            widgets::line(ui, label.at, &label.name, font, t.text, label.width);
            if let Some(size) = &label.size {
                let below = label.at + vec2(0.0, 15.0);
                widgets::line(ui, below, size, widgets::small(ui), t.text, label.width);
            }
        }
    }

    /// Draw a line around a block.
    pub fn outline(&self, ui: &Ui, block: &Block, width: f32, color: Color32) {
        let rect = shown(ui, block.rect);
        let round = if rect.width().min(rect.height()) >= ROUND || block.open {
            4.0
        } else {
            0.0
        };
        let stroke = Stroke::new(width, color);
        ui.painter()
            .rect_stroke(rect, round, stroke, StrokeKind::Inside);
    }
}

fn color(t: &Theme, block: &Block) -> Color32 {
    match block.kind {
        FileKind::Folder => t.folder_block(block.depth),
        kind => t.block(kind),
    }
}

/// Sharp edges on whole pixels, with a gap to the neighbours if there is room for one.
fn shown(ui: &Ui, rect: Rect) -> Rect {
    let scale = ui.pixels_per_point();
    let whole = |v: f32| (v * scale).round() / scale;
    let gap = |length: f32| if length >= 4.0 { 1.0 } else { 0.0 };
    let min = pos2(whole(rect.min.x), whole(rect.min.y));
    let max = pos2(
        whole(rect.max.x - gap(rect.width())),
        whole(rect.max.y - gap(rect.height())),
    );
    Rect::from_min_max(min, max.max(min))
}

fn label(usage: &Usage, block: &Block) -> Option<Label> {
    const PAD: f32 = 6.0;
    let room = block.rect.size();
    if room.x < 44.0 || room.y < 18.0 {
        return None;
    }
    let y = if block.open { HEADER / 2.0 } else { 11.0 };
    Some(Label {
        at: block.rect.min + vec2(PAD, y),
        width: room.x - 2.0 * PAD,
        name: match block.what {
            What::Item(item) => usage.name(item).to_string_lossy().into_owned(),
            What::Rest { count, .. } => small_items(count),
        },
        size: (!block.open && room.y >= 36.0).then(|| format::size(block.bytes)),
        heading: block.open,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_core::CancelToken;
    use fx_fs::usage::{Progress, ROOT, scan};

    fn write(path: &Path, size: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::File::create(path).unwrap().set_len(size).unwrap();
    }

    #[test]
    fn everything_is_on_the_map_with_the_right_area() {
        let t = tempfile::tempdir().unwrap();
        write(&t.path().join("videos/film.mp4"), 600_000);
        write(&t.path().join("videos/old/clip.mp4"), 200_000);
        write(&t.path().join("photo.jpg"), 150_000);
        for i in 0..50 {
            write(&t.path().join(format!("small/{i}.txt")), 1000);
        }
        for i in 0..40 {
            write(&t.path().join(format!("tiny {i}")), 1);
        }
        std::fs::create_dir(t.path().join("empty")).unwrap();
        let usage = scan(t.path(), &Progress::default(), &CancelToken::new()).unwrap();
        let total = usage.total(ROOT).bytes;
        let area = Rect::from_min_size(pos2(5.0, 5.0), vec2(600.0, 400.0));
        let parts = usage.parts(ROOT);
        let blocks = blocks(&usage, &parts, ROOT, area);

        let first: Vec<&Block> = blocks.iter().filter(|b| b.depth == 0).collect();
        let sum: u64 = first.iter().map(|b| b.bytes).sum();
        assert_eq!(sum, total);
        for block in &first {
            let share = block.rect.area() / area.area();
            let expected = block.bytes as f32 / total as f32;
            assert!((share - expected).abs() < 1e-3, "{block:?}");
        }
        // 40 tiny files and an empty folder.
        let rest = first.last().unwrap();
        assert_eq!((rest.bytes, rest.kind), (40, FileKind::Other));
        assert_eq!(
            rest.what,
            What::Rest {
                folder: ROOT,
                count: 41
            }
        );

        let find = |name: &str| {
            let item = usage.find(&t.path().join(name)).unwrap();
            blocks.iter().find(|b| b.what == What::Item(item)).unwrap()
        };
        assert_eq!(find("photo.jpg").kind, FileKind::Image);
        assert_eq!(find("videos/old/clip.mp4").depth, 2);
        for (inner, outer) in [
            ("videos/film.mp4", "videos"),
            ("videos/old", "videos"),
            ("videos/old/clip.mp4", "videos/old"),
        ] {
            assert!(find(outer).rect.contains_rect(find(inner).rect));
        }
    }

    #[test]
    fn a_map_of_very_many_files_stays_small() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..3000 {
            write(&t.path().join(format!("{}/{i}", i % 300)), 100 + i % 7);
        }
        let usage = scan(t.path(), &Progress::default(), &CancelToken::new()).unwrap();
        let area = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 100.0));
        let blocks = blocks(&usage, &usage.parts(ROOT), ROOT, area);
        assert!(blocks.len() < 600, "{}", blocks.len());
        for size in [vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(-3.0, 9.0)] {
            let area = Rect::from_min_size(Pos2::ZERO, size);
            assert!(super::blocks(&usage, &usage.parts(ROOT), ROOT, area).len() <= 1);
        }
    }
}
