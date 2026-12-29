//! Formatted texts and image keys of the rows on screen, computed once per item.
use super::paint::{self, Text};
use crate::state::ImageCache;
use eframe::egui::{Align, Color32, FontId, Galley, Painter, Rect, pos2, vec2};
use fx_core::view::Column;
use fx_core::{Entry, FileKind, format};
use fx_shell::images::{ImageKey, has_own_icon};
use fx_shell::system;
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

/// Where the entries of a list live; decides what can be shown for them.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub dir: Option<&'a Path>,
    /// Items inside a .zip have no path of their own.
    pub archive: bool,
    pub show_ext: bool,
    /// Icon edge in physical pixels.
    pub px: u32,
    /// The view is large enough for content thumbnails.
    pub thumbs: bool,
}

pub struct Row {
    pub name: String,
    pub dir: bool,
    cells: [OnceCell<String>; 8],
    thumb: Option<ImageKey>,
    own: Option<ImageKey>,
    generic: ImageKey,
    laid_out: RefCell<[Option<LaidOut>; 8]>,
}

/// A text together with everything (except the text itself) that decides how it looks.
struct LaidOut {
    style: (FontId, Color32, f32, usize, Align),
    mark: Option<(Range<usize>, Color32)>,
    galley: Arc<Galley>,
}

#[derive(Default)]
pub struct RowCache {
    rows: HashMap<u32, Rc<Row>>,
    stamp: (bool, u32, bool),
    /// Galley of a constant text. egui hands out the same one until its glyph atlas is rebuilt; then ours are void as well.
    probe: Option<Arc<Galley>>,
}

impl RowCache {
    pub fn clear(&mut self) {
        self.rows.clear();
    }
    /// Call once per frame before drawing. `visible` = number of items on screen.
    pub fn begin_frame(&mut self, p: &Painter, visible: usize, src: Source) {
        let probe = p.layout_no_wrap(
            "-".to_owned(),
            FontId::proportional(12.0),
            Color32::PLACEHOLDER,
        );
        let valid = self
            .probe
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, &probe));
        let stamp = (src.show_ext, src.px, src.thumbs);
        // Rows that were scrolled past are kept for a while, but not forever.
        if !valid || self.stamp != stamp || self.rows.len() > 2 * visible + 300 {
            self.rows.clear();
            self.stamp = stamp;
            self.probe = Some(probe);
        }
    }
    pub fn get(&mut self, idx: u32, e: &Entry, src: Source) -> Rc<Row> {
        let new = || Rc::new(Row::new(e, src));
        self.rows.entry(idx).or_insert_with(new).clone()
    }
}

/// Name as displayed: without the extension if the user prefers that.
pub fn display_name(e: &Entry, show_ext: bool) -> &str {
    let ext = e.ext();
    if show_ext || ext.is_empty() {
        &e.name
    } else {
        &e.name[..e.name.len() - ext.len() - 1]
    }
}

impl Row {
    fn new(e: &Entry, src: Source) -> Self {
        let px = src.px;
        let ext = e.ext().to_lowercase();
        let path = || {
            src.dir.map(|d| e.path(d)).or_else(|| {
                (e.parent.is_some() || e.recycle.is_some()).then(|| e.path(Path::new("")))
            })
        };
        let on_disk = !src.archive;
        // Folders with a customised icon carry one of these attributes.
        let special = e.is_dir()
            && e.attrs & (fx_core::entry::ATTR_READONLY | fx_core::entry::ATTR_SYSTEM) != 0;
        let own = on_disk && !e.is_cloud_only() && (special || (!e.is_dir() && has_own_icon(&ext)));
        let own = if own {
            path().map(|path| ImageKey::Item { path, px })
        } else {
            None
        };
        let visual = matches!(
            FileKind::of(e),
            FileKind::Image
                | FileKind::Video
                | FileKind::Audio
                | FileKind::Document
                | FileKind::Other
        );
        let thumb = if src.thumbs && on_disk && visual && !e.is_dir() && !ext.is_empty() {
            path().map(|path| ImageKey::Thumb {
                path,
                px,
                stamp: e.modified,
                cached_only: e.is_cloud_only(),
            })
        } else {
            None
        };
        let generic = if e.is_dir() {
            ImageKey::Folder { px }
        } else {
            ImageKey::Ext { ext, px }
        };
        let name = display_name(e, src.show_ext).to_owned();
        Self {
            name,
            dir: e.is_dir(),
            cells: Default::default(),
            thumb,
            own,
            generic,
            laid_out: RefCell::default(),
        }
    }

    /// Lay out a text of this row, or take it from the last frame. `slot` tells the texts of a row apart.
    pub fn text(&self, p: &Painter, slot: usize, t: Text) -> Arc<Galley> {
        let style = (t.font.clone(), t.color, t.width, t.rows, t.align);
        let mut slots = self.laid_out.borrow_mut();
        let slot = &mut slots[slot];
        if let Some(old) = slot
            && old.style == style
            && old.mark == t.mark
            && old.galley.job.text == t.text
        {
            return old.galley.clone();
        }
        let mark = t.mark.clone();
        let galley = paint::galley(p, t);
        *slot = Some(LaidOut {
            style,
            mark,
            galley: galley.clone(),
        });
        galley
    }

    /// Size of a file as shown in Tiles and Content.
    pub fn size(&self, e: &Entry) -> &str {
        self.cells[0].get_or_init(|| format::size(e.size))
    }

    /// Text of a Details cell, formatted on first use.
    pub fn cell(&self, col: Column, e: &Entry) -> &str {
        let slot = match col {
            Column::Name => return &self.name,
            Column::Modified => 1,
            Column::Type => 2,
            Column::Size => 3,
            Column::Created => 4,
            Column::Folder => 5,
            Column::Deleted => 6,
            Column::Attributes => 7,
        };
        self.cells[slot].get_or_init(|| match col {
            Column::Name => String::new(),
            Column::Modified => system::format_time(e.modified),
            Column::Created => system::format_time(e.created),
            Column::Deleted => e
                .recycle
                .as_ref()
                .map(|r| system::format_time(r.deleted))
                .unwrap_or_default(),
            Column::Type => system::type_name(e.ext(), e.is_dir()),
            Column::Size if e.is_dir() => String::new(),
            Column::Size => format::size_kb(e.size),
            Column::Folder => match &e.recycle {
                Some(r) => r.original_dir.display().to_string(),
                None => e
                    .parent
                    .as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
            },
            Column::Attributes => attributes(e.attrs),
        })
    }

    /// The best image that is ready; requests better ones.
    pub fn paint_icon(&self, p: &Painter, images: &mut ImageCache, rect: Rect, opacity: f32) {
        let ready = [&self.thumb, &self.own]
            .into_iter()
            .flatten()
            .chain([&self.generic])
            .find_map(|key| images.get(key).flatten());
        let Some(tex) = ready else {
            paint::stand_in(p, rect, self.dir, opacity);
            return;
        };
        let size = tex.resolution_vec2();
        // Never blown up: an icon of the requested size is then painted pixel by pixel.
        let ppp = p.pixels_per_point();
        let scale = (rect.width() / size.x.max(1.0))
            .min(rect.height() / size.y.max(1.0))
            .min(1.0 / ppp);
        let min = rect.center() - size * scale / 2.0;
        let snap = |v: f32| (v * ppp).round() / ppp;
        let r = Rect::from_min_size(pos2(snap(min.x), snap(min.y)), size * scale);
        let uv = Rect::from_min_size(pos2(0.0, 0.0), vec2(1.0, 1.0));
        p.image(tex.id(), r, uv, Color32::WHITE.gamma_multiply(opacity));
    }
}

fn attributes(a: u32) -> String {
    use fx_core::entry::*;
    let flags = [
        (ATTR_READONLY, 'R'),
        (ATTR_HIDDEN, 'H'),
        (ATTR_SYSTEM, 'S'),
        (ATTR_ARCHIVE, 'A'),
        (ATTR_COMPRESSED, 'C'),
        (ATTR_ENCRYPTED, 'E'),
        (ATTR_REPARSE_POINT, 'L'),
        (ATTR_OFFLINE, 'O'),
        (ATTR_PINNED, 'P'),
        (ATTR_UNPINNED, 'U'),
    ];
    flags
        .iter()
        .filter(|(bit, _)| a & bit != 0)
        .map(|(_, c)| c)
        .collect()
}
