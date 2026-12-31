//! Command palette (Ctrl+Shift+P) and "go to folder" (Ctrl+P).
use super::address;
use super::combos;
use super::icons::{self, Icon};
use super::places::Places;
use super::toolbar::{VIEW_MODES, can};
use super::widgets;
use crate::Action;
use crate::action::ToolKind;
use crate::state::App;
use eframe::egui::{
    self, Id, Key, Modal, Modifiers, Sense, TextEdit, Ui, accesskit::Role, pos2, vec2,
};
use fx_core::i18n::{in_english, msg, tr, tr_msg, trf};
use fx_core::settings::{SidePane, ThemeChoice};
use fx_core::tags::Tag;
use fx_core::view::{Column, GroupBy};
use fx_core::{Location, location::same_path};
use std::path::PathBuf;

#[derive(Clone, Debug)]
struct Command {
    title: String,
    /// Finds the command as well, whatever the language is.
    english: String,
    /// Path or key combination shown on the right.
    detail: String,
    icon: Icon,
    action: Action,
    /// Folders rank below commands with the same score.
    folder: bool,
}

pub struct Palette {
    text: String,
    folders_only: bool,
    all: Vec<Command>,
    /// Indices into `all`, best first.
    hits: Vec<usize>,
    picked: usize,
    fresh: bool,
}

fn field_id() -> Id {
    Id::unique("chrome-palette-edit")
}

/// Every character of `query` in order; higher is better. Word starts and runs count most.
pub fn fuzzy(query: &str, text: &str) -> Option<i32> {
    let text: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let mut score = 0;
    let mut at = 0;
    let mut last: Option<usize> = None;
    for q in query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
    {
        let starts = |i: usize| i == 0 || !text[i - 1].is_alphanumeric();
        let next = last.map(|l| l + 1).filter(|&n| text.get(n) == Some(&q));
        // A run continues; else prefer the next word start over a hit in the middle of a word.
        let found = next
            .or_else(|| (at..text.len()).find(|&i| text[i] == q && starts(i)))
            .or_else(|| (at..text.len()).find(|&i| text[i] == q))?;
        score += if Some(found) == next {
            8
        } else if starts(found) {
            6
        } else {
            1
        };
        score -= (found - at).min(5) as i32 / 2;
        last = Some(found);
        at = found + 1;
    }
    Some(score * 4 - text.len().min(60) as i32 / 6)
}

fn commands(app: &App) -> Vec<Command> {
    let c = can(app);
    let mut v = Vec::new();
    let mut add = |on: bool, icon: Icon, english: &str, detail: &str, action: Action| {
        if on {
            v.push(Command {
                title: tr_msg(english).into_owned(),
                english: english.into(),
                detail: combos::shown(detail).into(),
                icon,
                action,
                folder: false,
            });
        }
    };
    let any = c.items > 0;
    add(true, Icon::Add, msg("New tab"), "Ctrl+T", Action::NewTab);
    add(
        true,
        Icon::Copy,
        msg("Duplicate tab"),
        "",
        Action::DuplicateTab(app.active_tab),
    );
    add(
        true,
        Icon::Close,
        msg("Close tab"),
        "Ctrl+W",
        Action::CloseTab(app.active_tab),
    );
    add(
        app.tabs.len() > 1,
        Icon::Close,
        msg("Close other tabs"),
        "",
        Action::CloseOtherTabs(app.active_tab),
    );
    add(
        true,
        Icon::Undo,
        msg("Reopen closed tab"),
        "Ctrl+Shift+T",
        Action::ReopenClosedTab,
    );
    add(
        true,
        Icon::NewWindow,
        msg("New window"),
        "Ctrl+N",
        Action::NewWindow,
    );
    add(
        true,
        Icon::Close,
        msg("Close window"),
        "Alt+F4",
        Action::CloseWindow,
    );
    add(
        c.create,
        Icon::NewFolder,
        msg("New folder"),
        "Ctrl+Shift+N",
        Action::NewFolder,
    );
    add(
        c.create,
        Icon::Document,
        msg("New text document"),
        "",
        Action::NewFile(tr("New Text Document.txt").into()),
    );
    add(
        any,
        Icon::Folder,
        msg("Open"),
        "Enter",
        Action::OpenSelection,
    );
    add(
        any && !c.bin,
        Icon::Add,
        msg("Open in new tab"),
        "",
        Action::OpenSelectionNewTab,
    );
    add(
        cfg!(windows) && c.disk && c.items == 1,
        Icon::OpenWith,
        msg("Open with..."),
        "",
        Action::OpenWith,
    );
    add(
        cfg!(windows) && c.disk && c.items == 1,
        Icon::Shield,
        msg("Run as administrator"),
        "",
        Action::RunAsAdmin,
    );
    add(c.cut, Icon::Cut, msg("Cut"), "Ctrl+X", Action::Cut);
    add(c.copy, Icon::Copy, msg("Copy"), "Ctrl+C", Action::Copy);
    add(c.paste, Icon::Paste, msg("Paste"), "Ctrl+V", Action::Paste);
    add(
        c.paste,
        Icon::Link,
        msg("Paste shortcut"),
        "",
        Action::PasteShortcut,
    );
    add(
        c.copy,
        Icon::Link,
        msg("Copy as path"),
        "Ctrl+Shift+C",
        Action::CopyPath,
    );
    add(c.disk, Icon::Copy, msg("Duplicate"), "", Action::Duplicate);
    add(c.rename, Icon::Rename, msg("Rename"), "F2", Action::Rename);
    add(
        c.rename && c.items > 1,
        Icon::Rename,
        msg("Bulk rename"),
        "",
        Action::ShowBulkRename,
    );
    add(
        true,
        Icon::Drive,
        msg("What takes up the space"),
        "",
        Action::ShowTool(ToolKind::DriveMap),
    );
    add(
        true,
        Icon::Copy,
        msg("Find duplicate files"),
        "",
        Action::ShowTool(ToolKind::Duplicates),
    );
    add(
        true,
        Icon::DualPane,
        msg("Compare folders"),
        "",
        Action::ShowTool(ToolKind::Compare),
    );
    add(
        c.delete,
        Icon::Delete,
        msg("Delete"),
        "Delete",
        Action::Delete,
    );
    add(
        c.delete,
        Icon::Delete,
        msg("Delete permanently"),
        "Shift+Delete",
        Action::DeletePermanently,
    );
    add(
        c.disk,
        Icon::Link,
        msg("Create shortcut"),
        "",
        Action::CreateShortcut,
    );
    add(
        c.disk,
        Icon::Zip,
        msg("Compress to ZIP file"),
        "",
        Action::CompressToZip,
    );
    add(
        c.extract,
        Icon::Zip,
        msg("Extract all"),
        "",
        Action::ExtractAll,
    );
    add(
        c.disk,
        Icon::Hidden,
        msg("Toggle hidden attribute"),
        "",
        Action::ToggleHiddenAttribute,
    );
    add(
        c.copy || c.create,
        Icon::Info,
        msg("Properties"),
        "Alt+Enter",
        Action::Properties,
    );
    add(
        c.create || c.copy,
        Icon::Terminal,
        msg("Open terminal here"),
        "",
        Action::OpenTerminal,
    );
    add(
        c.bin && any,
        Icon::Restore,
        msg("Restore selected items"),
        "",
        Action::RestoreSelection,
    );
    add(
        c.bin,
        Icon::Restore,
        msg("Restore all items"),
        "",
        Action::RestoreAll,
    );
    add(
        app.chrome.places.bin.0 > 0,
        Icon::Delete,
        msg("Empty Recycle Bin"),
        "",
        Action::ConfirmEmptyRecycleBin,
    );
    if let Some(label) = app.undo.undo_label() {
        add(
            true,
            Icon::Undo,
            &in_english("Undo {action}", &[("action", &label)]),
            "Ctrl+Z",
            Action::Undo,
        );
    }
    if let Some(label) = app.undo.redo_label() {
        add(
            true,
            Icon::Redo,
            &in_english("Redo {action}", &[("action", &label)]),
            "Ctrl+Y",
            Action::Redo,
        );
    }
    add(
        c.list,
        Icon::SelectAll,
        msg("Select all"),
        "Ctrl+A",
        Action::SelectAll,
    );
    add(
        any,
        Icon::SelectAll,
        msg("Select none"),
        "",
        Action::SelectNone,
    );
    add(
        c.list,
        Icon::SelectAll,
        msg("Invert selection"),
        "",
        Action::InvertSelection,
    );
    add(
        app.pane().history.can_back(),
        Icon::Back,
        msg("Back"),
        "Alt+Left",
        Action::Back,
    );
    add(
        app.pane().history.can_forward(),
        Icon::Forward,
        msg("Forward"),
        "Alt+Right",
        Action::Forward,
    );
    add(true, Icon::Up, msg("Parent folder"), "Alt+Up", Action::Up);
    add(true, Icon::Refresh, msg("Refresh"), "F5", Action::Refresh);
    add(
        true,
        Icon::Go,
        msg("Edit address"),
        "Ctrl+L",
        Action::FocusAddress,
    );
    add(
        true,
        Icon::Search,
        msg("Search"),
        "Ctrl+F",
        Action::FocusSearch,
    );
    add(
        matches!(app.pane().location(), Location::Search { .. }),
        Icon::Search,
        msg("Save this search"),
        "",
        Action::SaveSearch,
    );
    let tags = app.tags.now();
    for tag in Tag::ALL {
        add(
            c.disk && any,
            Icon::Color,
            &in_english("Set or remove tag: {name}", &[("name", &tags.name(tag))]),
            "",
            Action::ToggleTag(tag),
        );
    }
    for tag in tags.in_use().iter() {
        add(
            true,
            Icon::Color,
            &in_english(
                "Show everything with tag: {name}",
                &[("name", &tags.name(tag))],
            ),
            "",
            Action::Navigate(tag.location()),
        );
    }
    for (n, (mode, label, icon)) in VIEW_MODES.into_iter().enumerate() {
        add(
            c.list,
            icon,
            &in_english("View: {name}", &[("name", &label)]),
            &format!("Ctrl+Shift+{}", n + 1),
            Action::SetViewMode(mode),
        );
    }
    for (label, column) in [
        (msg("Sort by name"), Column::Name),
        (msg("Sort by date modified"), Column::Modified),
        (msg("Sort by kind"), Column::Type),
        (msg("Sort by size"), Column::Size),
    ] {
        add(c.list, Icon::Sort, label, "", Action::SortBy(column));
    }
    for (label, group) in [
        (msg("Group by nothing"), GroupBy::None),
        (msg("Group by name"), GroupBy::Name),
        (msg("Group by date modified"), GroupBy::Modified),
        (msg("Group by kind"), GroupBy::Type),
        (msg("Group by size"), GroupBy::Size),
    ] {
        add(c.list, Icon::Group, label, "", Action::SetGroup(group));
    }
    add(
        c.list,
        Icon::Details,
        msg("Size all columns to fit"),
        "",
        Action::AutoSizeColumns,
    );
    add(
        true,
        Icon::DualPane,
        msg("Toggle dual pane"),
        "",
        Action::ToggleDualPane,
    );
    add(
        app.tab().panes.len() > 1,
        Icon::DualPane,
        msg("Switch pane"),
        "F6",
        Action::SwitchPane,
    );
    add(
        true,
        Icon::SidePane,
        msg("Show preview pane"),
        "",
        Action::SetSidePane(SidePane::Preview),
    );
    add(
        true,
        Icon::SidePane,
        msg("Show details pane"),
        "",
        Action::SetSidePane(SidePane::Details),
    );
    add(
        true,
        Icon::SidePane,
        msg("Hide side pane"),
        "",
        Action::SetSidePane(SidePane::None),
    );
    add(
        true,
        Icon::SidePane,
        msg("Toggle sidebar"),
        "",
        Action::ToggleSidebar,
    );
    add(
        true,
        Icon::Hidden,
        msg("Toggle hidden items"),
        "Ctrl+H",
        Action::ToggleShowHidden,
    );
    add(
        true,
        Icon::Document,
        msg("Toggle file name extensions"),
        "",
        Action::ToggleShowExtensions,
    );
    add(
        true,
        Icon::Check,
        msg("Toggle item check boxes"),
        "",
        Action::ToggleCheckboxes,
    );
    add(
        true,
        Icon::Folder,
        msg("Toggle folder sizes"),
        "",
        Action::ToggleFolderSizes,
    );
    add(
        true,
        Icon::View,
        msg("Toggle compact view"),
        "",
        Action::ToggleCompact,
    );
    for (label, theme) in [
        (msg("Theme: system"), ThemeChoice::System),
        (msg("Theme: light"), ThemeChoice::Light),
        (msg("Theme: dark"), ThemeChoice::Dark),
    ] {
        add(true, Icon::Color, label, "", Action::SetTheme(theme));
    }
    add(
        cfg!(windows),
        Icon::MapDrive,
        msg("Map network drive"),
        "",
        Action::MapNetworkDrive,
    );
    add(
        true,
        Icon::Settings,
        msg("Settings"),
        "Ctrl+,",
        Action::ShowSettings,
    );
    add(
        true,
        Icon::Keyboard,
        msg("Keyboard shortcuts"),
        "F1",
        Action::ShowShortcuts,
    );
    v
}

fn folders(app: &App) -> Vec<Command> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut v: Vec<Command> = [
        (Location::Home, "Home"),
        (Location::ThisPc, "This PC"),
        (Location::Network, "Network"),
        (Location::RecycleBin, "Recycle Bin"),
    ]
    .into_iter()
    .map(|(l, english)| Command {
        title: l.title(),
        english: english.into(),
        detail: String::new(),
        icon: super::tabs::location_glyph(&l),
        action: Action::Navigate(l),
        folder: true,
    })
    .collect();
    let mut add = |title: String, path: &std::path::Path, icon: Icon| {
        if !seen.iter().any(|s| same_path(s, path)) {
            seen.push(path.to_path_buf());
            let detail = path.display().to_string();
            v.push(Command {
                english: String::new(),
                title,
                detail,
                icon,
                action: Action::Navigate(Location::Folder(path.to_path_buf())),
                folder: true,
            });
        }
    };
    let places: &Places = &app.chrome.places;
    for p in &app.settings.pinned {
        add(super::sidebar::folder_label(p), p, Icon::Pin);
    }
    for k in places.folders.known.iter().chain(&places.folders.cloud) {
        add(k.name.clone(), &k.path, Icon::Folder);
    }
    for d in &places.drives {
        add(d.name.clone(), &d.root, Icon::Drive);
    }
    for p in &app.settings.recent_folders {
        add(super::sidebar::folder_label(p), p, Icon::Clock);
    }
    v
}

impl Palette {
    pub fn new(app: &App, folders_only: bool) -> Self {
        let mut all = if folders_only {
            Vec::new()
        } else {
            commands(app)
        };
        all.extend(folders(app));
        let hits = (0..all.len()).collect();
        Self {
            text: String::new(),
            folders_only,
            all,
            hits,
            picked: 0,
            fresh: true,
        }
    }

    fn filter(&mut self) {
        let mut scored: Vec<(i32, usize)> = self
            .all
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let title = fuzzy(&self.text, &c.title).max(fuzzy(&self.text, &c.english));
                let path = if c.folder {
                    fuzzy(&self.text, &c.detail).map(|s| s - 12)
                } else {
                    None
                };
                Some((
                    title.max(path)? - i32::from(c.folder && !self.folders_only) * 2,
                    i,
                ))
            })
            .collect();
        scored.sort_by_key(|&(score, i)| (std::cmp::Reverse(score), i));
        self.hits = scored.into_iter().map(|(_, i)| i).collect();
        self.picked = 0;
    }

    /// Text that is an address rather than a search.
    fn is_address(&self) -> bool {
        let t = self.text.trim();
        t.contains(['\\', '/', '%']) || t.get(1..2) == Some(":")
    }
}

/// Runs what was chosen.
enum Choice {
    Action(Action),
    Address(String),
}

pub fn show(ui: &Ui, app: &mut App) {
    let Some(mut p) = app.chrome.palette.take() else {
        return;
    };
    let ctx = ui.ctx().clone();
    let t = app.chrome.theme;
    let screen = ctx.content_rect();
    let width = (screen.width() - 40.0).clamp(160.0, 560.0);
    let area = Modal::default_area(Id::unique("chrome-palette")).anchor(
        egui::Align2::CENTER_TOP,
        vec2(0.0, (screen.height() * 0.1).min(80.0)),
    );
    let frame = egui::Frame::popup(ui.style())
        .corner_radius(super::theme::DIALOG_RADIUS)
        .inner_margin(10);
    let mut chosen: Option<Choice> = None;
    let modal = Modal::new(Id::unique("chrome-palette"))
        .area(area)
        .backdrop_color(t.veil())
        .frame(frame)
        .show(&ctx, |ui| {
            ui.set_width(width);
            let press = |ui: &Ui, k: Key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
            let count = p.hits.len() + usize::from(p.is_address());
            let mut moved = false;
            if count > 0 {
                for (key, step) in [
                    (Key::ArrowDown, 1),
                    (Key::ArrowUp, count - 1),
                    (Key::PageDown, 8.min(count - 1)),
                    (Key::PageUp, count - 8.min(count - 1)),
                ] {
                    if press(ui, key) {
                        p.picked = (p.picked + step) % count;
                        moved = true;
                    }
                }
            }
            let enter = press(ui, Key::Enter);
            let hint = if p.folders_only {
                tr("Go to folder: type a name or a path")
            } else {
                tr("Type a command or a folder")
            };
            let field = TextEdit::singleline(&mut p.text)
                .id(field_id())
                .hint_text(hint)
                .desired_width(f32::INFINITY)
                .margin(egui::Margin::symmetric(8, 7));
            let resp = ui.add(field.lock_focus(true));
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(Role::TextInput, true, tr("Command palette"))
            });
            if p.fresh || !resp.has_focus() {
                resp.request_focus();
            }
            if resp.changed() {
                p.filter();
                moved = true;
            }
            ui.add_space(4.0);
            let address = p.is_address();
            let count = p.hits.len() + usize::from(address);
            if count == 0 {
                widgets::dim(ui, &t, tr("Nothing found"));
            }
            p.picked = p.picked.min(count.saturating_sub(1));
            let row = t.row_height.max(30.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            let height = (screen.height() * 0.65).clamp(row * 2.0, 440.0);
            egui::ScrollArea::vertical()
                .max_height(height)
                .min_scrolled_height(height)
                .auto_shrink([false, true])
                .show_viewport(ui, |ui, view| {
                    let origin = ui.max_rect().min;
                    let width = ui.available_width();
                    for n in 0..count {
                        let y = n as f32 * row;
                        let rect =
                            egui::Rect::from_min_size(origin + vec2(0.0, y), vec2(width, row));
                        if n == p.picked && moved {
                            ui.scroll_to_rect(rect, None);
                        }
                        if y + row < view.top() || y > view.bottom() {
                            continue;
                        }
                        let go;
                        let c = if address && n == 0 {
                            go = Command {
                                english: String::new(),
                                title: trf("Go to {address}", &[("address", &p.text.trim())]),
                                detail: String::new(),
                                icon: Icon::Go,
                                action: Action::FocusPane,
                                folder: true,
                            };
                            &go
                        } else {
                            &p.all[p.hits[n - usize::from(address)]]
                        };
                        let resp = ui.interact(rect, Id::unique(("palette-row", n)), Sense::CLICK);
                        let on = n == p.picked;
                        widgets::paint_state(ui, &t, rect, &resp, on);
                        let pick = |ink| if on { t.on_accent } else { ink };
                        icons::paint(
                            ui.painter(),
                            pos2(rect.left() + 18.0, rect.center().y),
                            c.icon,
                            15.0,
                            pick(t.accent_text),
                        );
                        let left = rect.left() + 38.0;
                        let used = widgets::line(
                            ui,
                            pos2(left, rect.center().y),
                            &c.title,
                            widgets::body(ui),
                            pick(t.text),
                            rect.width() - 60.0,
                        );
                        let room = rect.right() - 10.0 - (left + used + 16.0);
                        if !c.detail.is_empty() && room > 40.0 {
                            let g = widgets::elided(
                                ui,
                                &c.detail,
                                widgets::small(ui),
                                pick(t.text_dim),
                                room,
                            );
                            let at = pos2(
                                rect.right() - 10.0 - g.size().x,
                                rect.center().y - g.size().y / 2.0,
                            );
                            ui.painter().galley(at, g, t.text);
                        }
                        widgets::describe(&resp, Role::ListBoxOption, &c.title);
                        if resp.clicked() || (enter && n == p.picked) {
                            chosen = Some(if address && n == 0 {
                                Choice::Address(p.text.clone())
                            } else {
                                Choice::Action(c.action.clone())
                            });
                        }
                    }
                    ui.allocate_rect(
                        egui::Rect::from_min_size(origin, vec2(width, count as f32 * row)),
                        Sense::hover(),
                    );
                });
            // The chosen row may have been scrolled out of view.
            if enter && chosen.is_none() && count > 0 {
                chosen = Some(if address && p.picked == 0 {
                    Choice::Address(p.text.clone())
                } else {
                    Choice::Action(
                        p.all[p.hits[p.picked - usize::from(address)]]
                            .action
                            .clone(),
                    )
                });
            }
        });
    p.fresh = false;
    match chosen {
        Some(Choice::Action(a)) => {
            app.push(Action::FocusPane);
            app.push(a);
        }
        Some(Choice::Address(text)) => address::submit(&ctx, app, &text),
        None if modal.should_close() => app.push(Action::FocusPane),
        None => app.chrome.palette = Some(p),
    }
}

#[cfg(test)]
mod tests {
    use super::fuzzy;

    #[test]
    fn fuzzy_prefers_word_starts_and_runs() {
        assert!(fuzzy("nf", "New folder") > fuzzy("nf", "Confine"));
        assert!(fuzzy("sett", "Settings") > fuzzy("sett", "Select theme and tint"));
        assert!(fuzzy("xyz", "New folder").is_none());
        assert!(fuzzy("", "anything").is_some());
        assert!(fuzzy("НОВ", "Новата папка").is_some());
        assert!(fuzzy("new tab", "New tab") > fuzzy("new tab", "Open in new tab"));
    }
}
