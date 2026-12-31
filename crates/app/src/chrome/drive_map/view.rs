//! Drawing the dialog: where one is, the map, the list, and the choice of a drive.
use super::map::{Block, Picture, What, kind_of};
use super::{DriveMap, Wish, list_id};
use crate::chrome::dialogs::{buttons, focus_if};
use crate::chrome::icons::{self, Icon};
use crate::chrome::places::used_share;
use crate::chrome::properties::files_and_folders;
use crate::chrome::sidebar::folder_label;
use crate::chrome::start::free_text;
use crate::chrome::tabs::folder_pic;
use crate::chrome::theme::Theme;
use crate::chrome::widgets::{self, IconButton, MenuItem, plain_button};
use crate::kinds;
use crate::state::App;
use eframe::egui::{
    self, Align, Color32, CornerRadius, EventFilter, Key, Layout, Modifiers, Rect, Response,
    ScrollArea, Sense, Ui, accesskit::Role, pos2, vec2,
};
use fx_core::format;
use fx_core::i18n::{tr, tr_msg, trf, trn};
use fx_core::kind::FileKind;
use fx_core::text::LINE_END;
use fx_fs::usage::{Item, Part, ROOT, Usage};

const ROW: f32 = 40.0;
/// Width of the arrow that goes into a folder.
const ARROW: f32 = 26.0;

/// The folder on the map.
#[derive(Default)]
pub struct View {
    pub folder: u32,
    pub selected: Option<Item>,
    /// What is in the folder, largest first.
    parts: Vec<Part>,
    picture: Option<Picture>,
    /// The selection may be out of sight.
    scroll: bool,
    /// Rows that fit into the list.
    page: usize,
}

impl View {
    pub fn show(&mut self, usage: &Usage, folder: u32) {
        *self = Self {
            folder,
            parts: usage.parts(folder),
            page: self.page,
            ..Self::default()
        };
    }

    pub fn select(&mut self, item: Item) {
        self.selected = Some(item);
        self.scroll = true;
    }

    pub fn keyboard(&mut self, ui: &Ui) {
        // Otherwise the arrows would move the focus.
        let filter = EventFilter {
            vertical_arrows: true,
            ..Default::default()
        };
        ui.memory_mut(|m| m.set_focus_lock_filter(list_id(), filter));
        let Some(last) = self.parts.len().checked_sub(1) else {
            return;
        };
        let now = self.position();
        let page = self.page.max(1);
        for (key, to) in [
            (Key::ArrowDown, now.map_or(0, |n| n + 1)),
            (Key::ArrowUp, now.map_or(0, |n| n.saturating_sub(1))),
            (Key::PageDown, now.map_or(0, |n| n + page)),
            (Key::PageUp, now.map_or(0, |n| n.saturating_sub(page))),
            (Key::Home, 0),
            (Key::End, last),
        ] {
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
                self.select(self.parts[to.min(last)].item);
            }
        }
    }

    fn position(&self) -> Option<usize> {
        let selected = self.selected?;
        self.parts.iter().position(|p| p.item == selected)
    }
}

/// Name for the user.
fn name(usage: &Usage, item: Item) -> String {
    match item {
        Item::Folder(ROOT) => folder_label(usage.root()),
        Item::Others(folder) => other_files(usage.others(folder)),
        _ => usage.name(item).to_string_lossy().into_owned(),
    }
}

fn other_files(n: u64) -> String {
    trn(n, "{n} other file", "{n} other files", &[])
}

/// "film.mp4: 1.20 GB, 45% of Videos"
fn describe(usage: &Usage, name: &str, bytes: u64, folder: u32) -> String {
    trf(
        "{name}: {size}, {share} of {folder}",
        &[
            ("name", &name),
            ("size", &format::size(bytes)),
            ("share", &format::share(bytes, usage.total(folder).bytes)),
            ("folder", &self::name(usage, Item::Folder(folder))),
        ],
    )
}

pub fn small_items(n: u64) -> String {
    trn(n, "{n} small item", "{n} small items", &[])
}

fn describe_block(usage: &Usage, block: &Block, folder: u32) -> String {
    let name = match block.what {
        What::Item(item) => name(usage, item),
        What::Rest { count, .. } => small_items(count),
    };
    describe(usage, &name, block.bytes, folder)
}

const LEGEND: [FileKind; 8] = [
    FileKind::Image,
    FileKind::Video,
    FileKind::Audio,
    FileKind::Document,
    FileKind::Archive,
    FileKind::Code,
    FileKind::Executable,
    FileKind::Other,
];

fn kind_name(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Image => tr("Image"),
        FileKind::Video => tr("Video"),
        FileKind::Audio => tr("Audio"),
        FileKind::Document => tr("Document"),
        FileKind::Archive => tr("Archive"),
        FileKind::Code => tr("Program code"),
        FileKind::Executable => tr("Application"),
        _ => tr("Other files"),
    }
}

impl DriveMap {
    /// Buttons for going up and to another drive, the way to the current folder, and "Refresh".
    pub(super) fn place(&self, ui: &mut Ui, app: &App, t: &Theme, wishes: &mut Vec<Wish>) {
        const BUTTON: f32 = 32.0;
        const GAP: f32 = 14.0;
        let ready = self.is_ready();
        let up = self.usage.as_ref().filter(|_| ready);
        let up = up.and_then(|u| u.parent(Item::Folder(self.view.folder)));
        let row = vec2(ui.available_width(), BUTTON);
        ui.allocate_ui_with_layout(row, Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let button = IconButton::new(Icon::Up, tr("Up")).shortcut("Backspace");
            if button.enabled(up.is_some()).show(ui, t).clicked() {
                wishes.extend(up.map(Wish::Enter));
            }
            if IconButton::new(Icon::Drive, tr("Choose a drive"))
                .show(ui, t)
                .clicked()
            {
                wishes.push(Wish::ChooseDrive);
            }
            // From the root to the current folder.
            let mut way = Vec::new();
            if let Some(usage) = &self.usage {
                let start = Some(self.view.folder);
                way = std::iter::successors(start, |&f| usage.parent(Item::Folder(f)))
                    .map(|f| (Some(f), name(usage, Item::Folder(f))))
                    .collect();
                way.reverse();
            } else if let Some(scan) = &self.scan {
                way.push((None, folder_label(&scan.root)));
            }
            if let Some(first) = way.first_mut()
                && let Some(root) = self.root()
                && let Some(drive) = app.chrome.places.drives.iter().find(|d| d.root == root)
            {
                first.1.clone_from(&drive.name);
            }
            let busy = if self.scan.is_some() { 28.0 } else { 0.0 };
            let end = ui.max_rect().right() - BUTTON - 4.0 - busy;
            let room = end - ui.cursor().left() - 4.0;
            // Even alone in a narrow window.
            let longest = ((room - 40.0) / 8.0).clamp(4.0, 28.0) as usize;
            let shown: Vec<String> = way
                .iter()
                .map(|(_, name)| widgets::short_path(name, longest))
                .collect();
            let widths = shown.iter().map(|name| {
                let text = widgets::text_width(ui, name, widgets::small(ui));
                text + 22.0 + GAP + 2.0 * ui.spacing().item_spacing.x
            });
            // As many of the last ones as fit; the current folder is always there.
            let mut left = room;
            let fitting = widths.rev().take_while(|w| {
                left -= w;
                left >= 0.0
            });
            let first = way.len() - fitting.count().max(1).min(way.len());
            for (n, ((folder, full), text)) in way.iter().zip(&shown).enumerate().skip(first) {
                if n > 0 {
                    let (rect, _) = ui.allocate_exact_size(vec2(GAP, BUTTON), Sense::hover());
                    let glyph = Icon::ChevronRight;
                    icons::paint(ui.painter(), rect.center(), glyph, 9.0, t.text_faint);
                }
                let chip = widgets::chip(ui, t, text, full);
                if let (true, Some(folder)) = (chip.clicked(), folder) {
                    wishes.push(Wish::Enter(*folder));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if IconButton::new(Icon::Refresh, tr("Refresh"))
                    .show(ui, t)
                    .clicked()
                {
                    wishes.push(Wish::Refresh);
                }
                if self.scan.is_some() {
                    widgets::spinner(ui, t);
                }
            });
        });
    }

    fn root(&self) -> Option<&std::path::Path> {
        let scanned = self.scan.as_ref().map(|s| s.root.as_path());
        self.usage.as_ref().map(Usage::root).or(scanned)
    }

    /// Everything between the first row and the buttons, whose lower edge is to be at `bottom`.
    pub(super) fn contents(
        &mut self,
        ui: &mut Ui,
        app: &mut App,
        t: &Theme,
        bottom: f32,
        wishes: &mut Vec<Wish>,
    ) {
        const LINE: f32 = 22.0;
        let gap = ui.spacing().item_spacing.y;
        let height = bottom - ui.cursor().top();
        // Line below the map, buttons with the space above them.
        let mut below = LINE + 14.0 + 34.0 + 3.0 * gap;
        let legend = height > 420.0;
        if legend {
            below += LINE + gap;
        }
        let size = vec2(ui.available_width(), (height - below).max(60.0));
        let (area, _) = ui.allocate_exact_size(size, Sense::hover());
        let (map, list) = if area.width() >= 420.0 {
            area.split_left_right_at_x(area.right() - (area.width() * 0.34).clamp(170.0, 330.0))
        } else {
            area.split_top_bottom_at_y(area.top() + area.height() * 0.55)
        };
        let map = Rect::from_min_max(
            map.min,
            if list.top() > area.top() {
                map.max - vec2(0.0, 8.0)
            } else {
                map.max - vec2(12.0, 0.0)
            },
        );
        let mut hovered = None;
        if self.view.parts.iter().any(|p| p.bytes > 0) {
            hovered = self.map(ui, t, map, wishes);
        } else {
            ui.painter().rect_filled(map, t.radius(), t.field);
            self.nothing(ui, t, map);
        }
        self.list(ui, app, t, list, wishes);
        if legend {
            kinds_line(ui, t, LINE);
        }

        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LINE), Sense::hover());
        let (text, color) = match (hovered, &self.problem) {
            (Some(text), _) => (text, t.text),
            (None, Some(problem)) => (problem.clone(), t.danger),
            (None, None) => match self.deeper_selection() {
                Some(text) => (text, t.text),
                None => (self.summary(), t.text_dim),
            },
        };
        let font = widgets::body(ui);
        widgets::line(ui, rect.left_center(), &text, font, color, rect.width());
        widgets::describe(&resp, Role::Label, &text);
        resp.on_hover_text(text);
    }

    /// Instead of an empty map.
    fn nothing(&self, ui: &Ui, t: &Theme, area: Rect) {
        let error = self.usage.as_ref().and_then(Usage::error);
        let (text, color) = match (error, &self.usage) {
            (Some(error), _) => (tr_msg(error).into_owned(), t.danger),
            (_, Some(_)) if self.scan.is_none() => {
                (tr("Nothing here takes up space.").into(), t.text_dim)
            }
            (_, None) if self.scan.is_none() => return,
            _ => (tr("Adding up sizes...").into(), t.text_dim),
        };
        let galley = ui.painter().layout(
            text,
            widgets::body(ui),
            color,
            (area.width() - 24.0).max(40.0),
        );
        let at = area.center() - galley.size() / 2.0;
        ui.painter().with_clip_rect(area).galley(at, galley, color);
    }

    /// Something selected on the map that is not in the list, because it is in a folder further down.
    fn deeper_selection(&self) -> Option<String> {
        let usage = self.usage.as_ref()?;
        let item = self.view.selected?;
        let hidden = usage.parent(item) != Some(self.view.folder);
        hidden.then(|| {
            describe(
                usage,
                &name(usage, item),
                usage.bytes(item),
                self.view.folder,
            )
        })
    }

    fn summary(&self) -> String {
        let count = |size: fx_fs::size::DirSize| {
            let what = files_and_folders(size.files, size.dirs);
            trf(
                "{size} in {items}",
                &[("size", &format::size(size.bytes)), ("items", &what)],
            )
        };
        if let Some(scan) = &self.scan {
            let found = count(scan.progress.size());
            return trf("Found so far: {found}", &[("found", &found)]);
        }
        let Some(usage) = &self.usage else {
            return String::new();
        };
        let total = usage.total(self.view.folder);
        let mut text = count(total);
        if total.inaccessible > 0 {
            text += ". ";
            text += &trn(
                total.inaccessible,
                "{n} folder could not be read",
                "{n} folders could not be read",
                &[],
            );
        }
        if usage.cloud() > 0 && self.view.folder == ROOT {
            text += ". ";
            text += &trf(
                "{size} of it is only in the cloud",
                &[("size", &format::size(usage.cloud()))],
            );
        }
        text
    }

    /// Returns what is to be said about the block under the pointer.
    fn map(&mut self, ui: &Ui, t: &Theme, area: Rect, wishes: &mut Vec<Wish>) -> Option<String> {
        let ready = self.is_ready();
        let usage = self.usage.as_ref()?;
        let View {
            folder,
            parts,
            picture,
            selected,
            ..
        } = &mut self.view;
        if picture.as_ref().is_none_or(|p| !p.is_for(ui, t, area)) {
            *picture = Some(Picture::new(ui, t, usage, parts, *folder, area));
        }
        let picture = picture.as_ref()?;
        picture.paint(ui, t);

        let resp = ui.interact(area, ui.scope_id().with("drive-map"), Sense::CLICK);
        let label = tr("Map of the sizes. The list has the same contents.");
        widgets::describe(&resp, Role::Image, label);
        let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
        let block = pointer.and_then(|at| picture.at(at));
        if let Some(chosen) = selected
            && let what = What::Item(*chosen)
            && let Some(block) = picture.blocks.iter().find(|b| b.what == what)
        {
            picture.outline(ui, block, 2.5, t.text);
        }
        let mut text = None;
        if let Some(block) = block {
            picture.outline(ui, block, 1.5, t.text);
            match block.what {
                What::Item(item @ Item::Folder(id)) => {
                    if resp.clicked() && ready {
                        wishes.push(Wish::Enter(id));
                    } else if resp.clicked() || resp.secondary_clicked() {
                        wishes.push(Wish::Select(item));
                    }
                }
                What::Item(item) => {
                    if resp.clicked() || resp.secondary_clicked() {
                        wishes.push(Wish::Select(item));
                    }
                }
                What::Rest { folder: of, .. } => {
                    if resp.clicked() && ready && of != *folder {
                        wishes.push(Wish::Enter(of));
                    }
                }
            }
            if resp.clicked() {
                ui.memory_mut(|m| m.request_focus(list_id()));
            }
            text = Some(describe_block(usage, block, *folder));
        }
        // The menu stays about the item that was clicked, wherever the pointer goes.
        let clicked = match block.map(|b| b.what) {
            Some(What::Item(item)) if resp.secondary_clicked() => Some(item),
            Some(What::Rest { .. }) if resp.secondary_clicked() => None,
            _ => self.view.selected,
        };
        if let Some(item) = clicked {
            self.menu(&resp, t, item, wishes);
        }
        if let Some(text) = &text {
            resp.on_hover_text_at_pointer(text);
        }
        text
    }

    fn menu(&self, resp: &Response, t: &Theme, item: Item, wishes: &mut Vec<Wish>) {
        widgets::context_menu(resp, |ui| {
            if let Item::Folder(id) = item {
                let open = MenuItem::new(Icon::Folder, tr("Look inside"));
                if open.enabled(self.is_ready()).show(ui, t).clicked() {
                    wishes.push(Wish::Enter(id));
                }
            }
            let known = !matches!(item, Item::Others(_));
            let reveal = MenuItem::new(Icon::Go, tr("Show in the file list"));
            if reveal.enabled(known).show(ui, t).clicked() {
                wishes.push(Wish::Reveal(item));
            }
            let recycle = MenuItem::new(Icon::Delete, tr("Move to Recycle Bin"))
                .shortcut("Delete")
                .danger();
            if recycle
                .enabled(self.can_recycle(item))
                .show(ui, t)
                .clicked()
            {
                wishes.push(Wish::Recycle(item));
            }
        });
    }

    fn list(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, area: Rect, wishes: &mut Vec<Wish>) {
        let resp = ui.interact(area, list_id(), Sense::focusable_noninteractive());
        ui.painter().rect_filled(area, t.radius(), t.field);
        if resp.has_focus() {
            let ring = egui::Stroke::new(1.5, t.accent_text);
            let inside = egui::StrokeKind::Inside;
            ui.painter().rect_stroke(area, t.radius(), ring, inside);
        }
        let about = match (&self.usage, self.view.selected) {
            (Some(usage), Some(item)) => describe(
                usage,
                &name(usage, item),
                usage.bytes(item),
                self.view.folder,
            ),
            _ => tr("Largest files and folders").to_owned(),
        };
        widgets::describe(&resp, Role::ListBox, &about);
        if self.usage.is_none() {
            return;
        }
        let inside = area.shrink(4.0);
        self.view.page = (inside.height() / ROW) as usize;
        let scroll = std::mem::take(&mut self.view.scroll).then(|| self.view.position());
        let mut ui = ui.new_child(egui::UiBuilder::new().id_salt("largest").max_rect(inside));
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::vertical()
            .id_salt((self.view.folder, self.partial))
            .auto_shrink([false, false])
            .max_height(inside.height())
            .min_scrolled_height(inside.height())
            .show_viewport(&mut ui, |ui, seen| {
                let count = self.view.parts.len();
                let origin = ui.max_rect().min;
                let width = ui.available_width();
                let row = |n: usize| {
                    Rect::from_min_size(origin + vec2(0.0, n as f32 * ROW), vec2(width, ROW))
                };
                if let Some(Some(n)) = scroll {
                    ui.scroll_to_rect(row(n), None);
                }
                let first = (seen.top() / ROW).max(0.0) as usize;
                let last = ((seen.bottom() / ROW).max(0.0).ceil() as usize).min(count);
                for n in first..last {
                    self.row(ui, app, t, row(n), n, wishes);
                }
                let all = vec2(width, count as f32 * ROW);
                ui.allocate_rect(Rect::from_min_size(origin, all), Sense::hover());
            });
    }

    fn row(
        &self,
        ui: &mut Ui,
        app: &mut App,
        t: &Theme,
        rect: Rect,
        n: usize,
        wishes: &mut Vec<Wish>,
    ) {
        let (Some(usage), Some(&Part { item, bytes })) = (&self.usage, self.view.parts.get(n))
        else {
            return;
        };
        let resp = ui.interact(rect, ui.scope_id().with(n), Sense::CLICK);
        let on = self.view.selected == Some(item);
        widgets::paint_state(ui, t, rect.shrink2(vec2(0.0, 1.0)), &resp, on);
        let pick = |ink| if on { t.on_accent } else { ink };
        let name = name(usage, item);

        let icon = Rect::from_center_size(
            pos2(rect.left() + 20.0, rect.center().y),
            egui::Vec2::splat(24.0),
        );
        let picture = match item {
            Item::Folder(_) => usage.path(item).map(|p| folder_pic(app, &p)),
            Item::File { .. } => {
                let ext = std::path::Path::new(usage.name(item)).extension();
                Some(kinds::picture(&ext.unwrap_or_default().to_string_lossy()))
            }
            Item::Others(_) => None,
        };
        match picture {
            Some(pic) if on => widgets::picture_on_selection(ui, &mut app.images, icon, pic),
            Some(pic) => widgets::picture(ui, &mut app.images, icon, pic),
            None => icons::paint(
                ui.painter(),
                icon.center(),
                Icon::More,
                14.0,
                pick(t.text_dim),
            ),
        }

        let folder = match item {
            Item::Folder(id) if self.is_ready() => Some(id),
            _ => None,
        };
        let right = rect.right() - ARROW;
        let left = icon.right() + 8.0;
        let (upper, lower) = (rect.top() + 14.0, rect.top() + 29.0);
        let size = widgets::elided(
            ui,
            &format::size(bytes),
            widgets::small(ui),
            pick(t.text),
            90.0,
        );
        let room = right - left - size.size().x - 8.0;
        widgets::line(
            ui,
            pos2(left, upper),
            &name,
            widgets::body(ui),
            pick(t.text),
            room,
        );
        let at = pos2(right - size.size().x, upper - size.size().y / 2.0);
        ui.painter().galley(at, size, t.text);

        let whole = usage.total(self.view.folder).bytes;
        let share = format::share(bytes, whole);
        let text = widgets::elided(ui, &share, widgets::small(ui), pick(t.text_dim), 60.0);
        let at = pos2(right - text.size().x, lower - text.size().y / 2.0);
        ui.painter().galley(at, text, t.text);
        // As the numbers are of different widths, all bars end where the widest one begins.
        let bar = Rect::from_min_max(pos2(left, lower - 2.0), pos2(right - 44.0, lower + 2.0));
        if bar.width() > 10.0 {
            let kind = match item {
                Item::File { .. } => kind_of(usage.name(item)),
                _ => FileKind::Other,
            };
            let color = match (on, item) {
                (true, _) => t.on_accent,
                (_, Item::Folder(_)) => t.accent_text,
                _ => t.block(kind),
            };
            paint_bar(ui, t, bar, bytes, whole, color, on);
        }

        if let Some(id) = folder {
            let arrow = Rect::from_min_max(pos2(right, rect.top()), rect.max);
            let go = ui.interact(arrow, resp.id.with("in"), Sense::CLICK);
            let ink = pick(if go.hovered() { t.text } else { t.text_faint });
            let center = arrow.center();
            icons::paint(ui.painter(), center, Icon::ChevronRight, 11.0, ink);
            let label = trf("Look inside {folder}", &[("folder", &name)]);
            widgets::describe(&go, Role::Button, &label);
            if go.on_hover_text(tr("Look inside")).clicked() {
                wishes.push(Wish::Enter(id));
            }
        }
        if resp.clicked() || resp.secondary_clicked() {
            wishes.push(Wish::Select(item));
            ui.memory_mut(|m| m.request_focus(list_id()));
        }
        if let (true, Some(id)) = (resp.double_clicked(), folder) {
            wishes.push(Wish::Enter(id));
        }
        let mut about = describe(usage, &name, bytes, self.view.folder);
        widgets::describe_selected(&resp, Role::ListBoxOption, on, &about);
        // By the selection, not by the place: with new sizes something else may be in this row.
        let clicked = resp.secondary_clicked().then_some(item);
        if let Some(item) = clicked.or(self.view.selected) {
            self.menu(&resp, t, item, wishes);
        }
        if let Item::Folder(id) = item {
            let total = usage.total(id);
            about = format!(
                "{about}{LINE_END}{}",
                files_and_folders(total.files, total.dirs)
            );
            if usage.is_unread(id) && !self.partial {
                about = format!("{about}{LINE_END}{}", tr("This folder could not be read."));
            }
        }
        resp.on_hover_text(about);
    }

    pub(super) fn drives(
        &self,
        ui: &mut Ui,
        app: &mut App,
        t: &Theme,
        fresh: bool,
        bottom: f32,
        wishes: &mut Vec<Wish>,
    ) {
        const HEIGHT: f32 = 60.0;
        let back = self.usage.is_some() || self.scan.is_some();
        if back && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace)) {
            wishes.push(Wish::Return);
        }
        let room = bottom - ui.cursor().top() - 34.0 - 14.0 - 2.0 * ui.spacing().item_spacing.y;
        let drives = app.chrome.places.drives.clone();
        if drives.is_empty() && !app.chrome.places.drives_loaded {
            widgets::spinner(ui, t);
        }
        ScrollArea::vertical()
            .max_height(room.max(HEIGHT))
            .min_scrolled_height(room.max(HEIGHT))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (n, drive) in drives.iter().enumerate() {
                    let size = vec2(ui.available_width(), HEIGHT);
                    let used = used_share(drive);
                    ui.add_enabled_ui(used.is_some(), |ui| {
                        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                        ui.painter().rect_filled(rect, t.radius(), t.field);
                        widgets::paint_state(ui, t, rect, &resp, false);
                        let center = pos2(rect.left() + 32.0, rect.center().y);
                        let icon = Rect::from_center_size(center, egui::Vec2::splat(36.0));
                        let pic = folder_pic(app, &drive.root);
                        widgets::picture(ui, &mut app.images, icon, pic);
                        let left = icon.right() + 12.0;
                        let width = rect.right() - left - 14.0;
                        let half = width * 0.5;
                        let at = pos2(left, rect.top() + 20.0);
                        let font = crate::chrome::fonts::medium(13.5);
                        widgets::line(ui, at, &drive.name, font, t.text, half - 8.0);
                        let text = match used {
                            Some(_) => free_text(drive),
                            None => tr("Not ready").to_owned(),
                        };
                        let at = pos2(left + half, rect.top() + 20.0);
                        widgets::line(ui, at, &text, widgets::small(ui), t.text_dim, half);
                        if let Some(used) = used {
                            let at = pos2(left, rect.top() + 38.0);
                            let bar = Rect::from_min_size(at, vec2(width, 6.0));
                            widgets::usage_bar(ui, t, bar, used, false);
                        }
                        focus_if(fresh && n == 0, &resp);
                        let label = format!("{}, {text}", drive.name);
                        widgets::describe(&resp, Role::Button, &label);
                        if resp.clicked() {
                            wishes.push(Wish::Start(drive.root.clone()));
                        }
                    });
                }
            });
        buttons(ui, |ui| {
            if plain_button(ui, tr("Close"), true).clicked() {
                wishes.push(Wish::Close);
            }
            if back && plain_button(ui, tr("Back"), true).clicked() {
                wishes.push(Wish::Return);
            }
        });
    }
}

fn paint_bar(ui: &Ui, t: &Theme, bar: Rect, part: u64, whole: u64, color: Color32, on: bool) {
    let round = CornerRadius::same(widgets::PILL);
    let track = if on {
        t.on_accent.gamma_multiply(0.3)
    } else {
        t.track()
    };
    ui.painter().rect_filled(bar, round, track);
    if whole > 0 && part > 0 {
        let share = (part as f64 / whole as f64) as f32;
        let width = (bar.width() * share).max(bar.height()).min(bar.width());
        let fill = Rect::from_min_size(bar.min, vec2(width, bar.height()));
        ui.painter().rect_filled(fill, round, color);
    }
}

/// What the colours mean, as far as there is room.
fn kinds_line(ui: &mut Ui, t: &Theme, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let mut x = rect.left();
    for kind in LEGEND {
        let text = kind_name(kind);
        let width = 16.0 + widgets::text_width(ui, text, widgets::small(ui));
        if x + width > rect.right() {
            break;
        }
        let square =
            Rect::from_center_size(pos2(x + 5.0, rect.center().y), egui::Vec2::splat(10.0));
        ui.painter().rect_filled(square, 3.0, t.block(kind));
        let at = pos2(x + 16.0, rect.center().y);
        widgets::line(ui, at, text, widgets::small(ui), t.text_dim, width);
        x += width + 18.0;
    }
}
