//! Formatted texts and image keys of the rows on screen, computed once per item.
use super::paint::{self, Text};
use crate::chrome::Theme;
use crate::kinds;
use crate::pictures::{Pic, outline_width};
use crate::state::{ImageCache, Specials, special_key};
use eframe::egui::{Align, Color32, FontId, Galley, Painter, Rect};
use fx_core::tags::{TagSet, Tags};
use fx_core::view::Column;
use fx_core::{Entry, format};
use fx_shell::images::ImageKey;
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
    /// Items inside an archive have no path of their own.
    pub archive: bool,
    pub show_ext: bool,
    /// Icon edge in physical pixels.
    pub px: u32,
    /// The view is large enough for content thumbnails.
    pub thumbs: bool,
    /// Folders with pictures of their own.
    pub specials: &'a Specials,
    pub tags: &'a Tags,
}

pub struct Row {
    pub name: String,
    pub tags: TagSet,
    cells: [OnceCell<String>; 8],
    thumb: Option<ImageKey>,
    own: Option<ImageKey>,
    /// Ours, always there.
    pic: Pic,
    px: u32,
    laid_out: RefCell<[Option<LaidOut>; 8]>,
}

/// A text together with everything (except the text itself) that decides how it looks.
struct LaidOut {
    style: (FontId, Color32, f32, usize, Align),
    mark: Option<(Range<usize>, Color32)>,
    galley: Arc<Galley>,
    /// All of the name, if only a part of it is on screen and in `galley`.
    full: Option<String>,
}

#[derive(Default)]
pub struct RowCache {
    rows: HashMap<u32, Rc<Row>>,
    /// Settings the rows depend on; the special folders by address, the tags by version.
    stamp: (bool, u32, bool, usize, u64),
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
        let specials = std::ptr::from_ref(src.specials).addr();
        let stamp = (
            src.show_ext,
            src.px,
            src.thumbs,
            specials,
            src.tags.version(),
        );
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
        // Folders are always drawn with our pictures, whatever their desktop.ini says.
        let own = on_disk && !e.is_cloud_only() && kinds::brings_icon(e);
        let own = if own {
            path().map(|path| ImageKey::Item { path, px })
        } else {
            None
        };
        let visual = fx_shell::thumbnail::is_supported(&ext);
        let thumb = if src.thumbs && on_disk && visual && !e.is_dir() {
            path().map(|path| ImageKey::Thumb {
                path,
                px,
                stamp: e.modified,
                cached_only: e.is_cloud_only(),
            })
        } else {
            None
        };
        let pic = if e.is_dir() {
            let special = path().and_then(|p| src.specials.get(&special_key(&p)));
            special.copied().unwrap_or(Pic::Folder)
        } else {
            kinds::picture(&ext)
        };
        let tags = if src.tags.is_empty() || !on_disk || e.recycle.is_some() {
            TagSet::NONE
        } else {
            path().map_or(TagSet::NONE, |p| src.tags.of(&p))
        };
        let name = display_name(e, src.show_ext).to_owned();
        Self {
            name,
            tags,
            cells: Default::default(),
            thumb,
            own,
            pic,
            px,
            laid_out: RefCell::default(),
        }
    }

    /// Lay out a text of this row, or take it from the last frame. `slot` tells the texts of a row apart; 0 is the name.
    pub fn text(&self, p: &Painter, slot: usize, t: Text) -> Arc<Galley> {
        // Folders of search results often differ at the end only.
        let path = t.text.contains(std::path::MAIN_SEPARATOR);
        self.lay_out(p, slot, t, path).0
    }

    /// The same for the name, which gives way in the middle. `true` = not all of it can be seen.
    pub fn name(&self, p: &Painter, t: Text) -> (Arc<Galley>, bool) {
        self.lay_out(p, 0, t, true)
    }

    fn lay_out(&self, p: &Painter, slot: usize, t: Text, middle: bool) -> (Arc<Galley>, bool) {
        let style = (t.font.clone(), t.color, t.width, t.rows, t.align);
        let mut slots = self.laid_out.borrow_mut();
        let slot = &mut slots[slot];
        if let Some(old) = slot
            && old.style == style
            && old.mark == t.mark
            && old.full.as_deref().unwrap_or(&old.galley.job.text) == t.text
        {
            return (old.galley.clone(), old.full.is_some());
        }
        let text = t.text;
        let mark = t.mark.clone();
        let (galley, cut_off) = match middle {
            true => paint::name(p, t),
            false => (paint::galley(p, t), false),
        };
        *slot = Some(LaidOut {
            style,
            mark,
            full: cut_off.then(|| text.to_owned()),
            galley: galley.clone(),
        });
        (galley, cut_off)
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
            Column::Type => kinds::of(e),
            Column::Size if e.is_dir() => String::new(),
            Column::Size => format::size(e.size),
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

    /// The best image that is ready; requests better ones. `on_selection`: painted on the strong selection colour.
    pub fn paint_icon(
        &self,
        p: &Painter,
        images: &mut ImageCache,
        rect: Rect,
        opacity: f32,
        on_selection: bool,
        theme: &Theme,
    ) {
        let thumb = self.thumb.as_ref().and_then(|key| {
            let tex = images.get(key).flatten()?;
            Some((tex, images.fade_in(key, p.ctx())))
        });
        if thumb.as_ref().is_none_or(|(_, shown)| *shown < 1.0) {
            let own = self.own.as_ref().and_then(|key| images.get(key).flatten());
            if let Some(tex) = own {
                paint::picture(p, &tex, rect, opacity);
            } else if on_selection {
                if let Some(tex) = images.picture_on_selection(self.pic, self.px) {
                    let more = outline_width(self.px) as f32 / p.pixels_per_point();
                    paint::picture(p, &tex, rect.expand(more), opacity);
                }
            } else if let Some(tex) = images.picture(self.pic, self.px) {
                paint::picture(p, &tex, rect, opacity);
            }
        }
        if let Some((tex, shown)) = thumb {
            paint::thumbnail(p, &tex, rect, opacity * shown, theme);
        }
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
