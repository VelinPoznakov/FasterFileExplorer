//! What takes up the space on a drive or in a folder: a map with a block for every folder and file, and a list of the
//! largest ones beside it.
mod layout;
mod map;
mod view;

use super::dialogs::{buttons, title};
use super::icons::Icon;
use super::theme::Theme;
use super::tools::Tool;
use super::widgets::{self, IconButton, plain_button};
use super::worker::{Job, Poll};
use crate::Action;
use crate::state::App;
use eframe::egui::{self, Id, Key, Modifiers, Ui};
use fx_core::Location;
use fx_core::i18n::{tr, tr_msg};
use fx_core::ops::{OpOutcome, OpRecord};
use fx_fs::usage::{self, Item, Progress, ROOT, Usage};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use view::View;

/// While a scan is running, the picture of what has been found so far is made anew this often. A quick scan shows none.
const PREVIEW_EVERY: Duration = Duration::from_millis(500);
/// The numbers change more often.
const COUNT_EVERY: Duration = Duration::from_millis(100);

pub fn open(app: &App) -> Option<Box<dyn Tool>> {
    let mut tool = DriveMap::default();
    match start_folder(app.pane().location()) {
        Some(folder) => tool.scan(&app.ctx, folder),
        None => tool.choosing = true,
    }
    Some(Box::new(tool))
}

/// `None`: the user is asked for a drive.
fn start_folder(location: &Location) -> Option<PathBuf> {
    match location {
        Location::Folder(folder) => Some(folder.clone()),
        Location::Search { root, .. } => root.clone(),
        Location::Archive { zip, .. } => zip.parent().map(PathBuf::from),
        _ => None,
    }
}

struct Scan {
    job: Job<Option<Usage>>,
    progress: Arc<Progress>,
    root: PathBuf,
    preview_at: Instant,
    /// Deleted in the meantime; it may have been counted before that.
    removed: Vec<PathBuf>,
}

/// What the user asks for during a frame. It is done afterwards.
enum Wish {
    Start(PathBuf),
    Refresh,
    ChooseDrive,
    /// Back from the choice of a drive.
    Return,
    Enter(u32),
    Select(Item),
    Reveal(Item),
    /// Show the current folder in the file list.
    GoThere,
    Recycle(Item),
    Close,
}

#[derive(Default)]
struct DriveMap {
    usage: Option<Usage>,
    /// `usage` is only what has been found so far.
    partial: bool,
    scan: Option<Scan>,
    /// A drive is being chosen.
    choosing: bool,
    view: View,
    problem: Option<String>,
}

impl DriveMap {
    fn scan(&mut self, ctx: &egui::Context, root: PathBuf) {
        // The same folder again: the old picture stays until the new one is there.
        if self.partial || self.usage.as_ref().is_some_and(|u| u.root() != root) {
            self.usage = None;
            self.view = View::default();
        }
        self.partial = false;
        self.choosing = false;
        self.problem = None;
        let progress = Arc::new(Progress::default());
        let (folder, found) = (root.clone(), progress.clone());
        self.scan = Some(Scan {
            job: Job::spawn(ctx, "usage", move |cancel| {
                usage::scan(&folder, &found, cancel)
            }),
            progress,
            root,
            preview_at: Instant::now() + PREVIEW_EVERY,
            removed: Vec::new(),
        });
    }

    fn pump(&mut self, ctx: &egui::Context) {
        let Some(scan) = &mut self.scan else {
            return;
        };
        match scan.job.poll() {
            Poll::Pending => {
                widgets::repaint_while_visible(ctx, COUNT_EVERY);
                let wanted = self.usage.is_none() || self.partial;
                if wanted && Instant::now() >= scan.preview_at {
                    let preview = scan.progress.preview(&scan.root);
                    scan.preview_at = Instant::now() + PREVIEW_EVERY;
                    self.partial = true;
                    self.change(|usage| *usage = Some(preview));
                }
            }
            Poll::Ready(Some(mut new)) => {
                for path in &scan.removed {
                    if let Some(item) = new.find(path) {
                        new.remove(item);
                    }
                }
                self.scan = None;
                self.partial = false;
                self.change(|usage| *usage = Some(new));
            }
            Poll::Ready(None) | Poll::Lost => {
                self.scan = None;
                self.problem = Some(tr("The folder could not be read.").into());
            }
        }
    }

    /// Numbers of folders and files mean something else afterwards, so the place and the selection are found again by path.
    fn change(&mut self, change: impl FnOnce(&mut Option<Usage>)) {
        let path = |item| self.usage.as_ref().and_then(|u| u.path(item));
        let folder = path(Item::Folder(self.view.folder));
        let selected = self.view.selected.and_then(path);
        change(&mut self.usage);
        let Some(usage) = &self.usage else {
            return;
        };
        // If the folder is gone, the next one above it.
        let folder = folder.iter().flat_map(|f| f.ancestors()).find_map(|f| {
            usage.find(f).and_then(|item| match item {
                Item::Folder(id) => Some(id),
                _ => None,
            })
        });
        self.view.show(usage, folder.unwrap_or(ROOT));
        self.view.selected = selected.and_then(|s| usage.find(&s));
    }

    /// Up to date and complete, so that something can be done with it.
    fn is_ready(&self) -> bool {
        self.usage.is_some() && !self.partial
    }

    fn grant(&mut self, app: &mut App, wish: Wish) -> bool {
        let path = |item| self.usage.as_ref().and_then(|u| u.path(item));
        match wish {
            Wish::Start(root) => self.scan(&app.ctx, root),
            Wish::Refresh => {
                let scanned = self.scan.as_ref().map(|s| &s.root);
                let shown = self.usage.as_ref().map(Usage::root);
                if let Some(root) = scanned.map(PathBuf::as_path).or(shown) {
                    self.scan(&app.ctx, root.to_path_buf());
                }
            }
            Wish::ChooseDrive => {
                self.choosing = true;
                app.chrome.places.refresh_drives(&app.ctx.clone());
            }
            Wish::Return => self.choosing = false,
            Wish::Enter(folder) => {
                if let Some(usage) = self.usage.as_ref().filter(|_| self.is_ready()) {
                    let from = self.view.folder;
                    self.view.show(usage, folder);
                    // On the way up, the folder one comes from is easy to find again.
                    if usage.parent(Item::Folder(from)) == Some(folder) {
                        self.view.select(Item::Folder(from));
                    }
                }
            }
            Wish::Select(item) => self.view.select(item),
            Wish::Reveal(item) => {
                if let Some(path) = path(item) {
                    app.push(Action::Reveal(path));
                    return true;
                }
            }
            Wish::GoThere => {
                if let Some(path) = path(Item::Folder(self.view.folder)) {
                    app.push(Action::Navigate(Location::Folder(path)));
                    return true;
                }
            }
            Wish::Recycle(item) => {
                if let Some(path) = path(item).filter(|_| self.can_recycle(item)) {
                    self.problem = None;
                    app.push(Action::ConfirmDelete {
                        paths: vec![path],
                        permanent: false,
                    });
                }
            }
            Wish::Close => return true,
        }
        false
    }

    /// Never the folder that was asked for, which may be a whole drive.
    fn can_recycle(&self, item: Item) -> bool {
        self.is_ready() && !matches!(item, Item::Folder(ROOT) | Item::Others(_))
    }

    /// Up, down, Enter and so on, unless a button has the keyboard.
    fn keyboard(&mut self, ui: &Ui, wishes: &mut Vec<Wish>) {
        if egui::Popup::is_any_open(ui.ctx()) {
            return;
        }
        let press = |key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        let ready = self.is_ready();
        let Some(usage) = &self.usage else {
            return;
        };
        if ready && press(Key::Backspace) {
            wishes.extend(
                usage
                    .parent(Item::Folder(self.view.folder))
                    .map(Wish::Enter),
            );
        }
        if ui.memory(|m| m.focused()).is_some_and(|f| f != list_id()) {
            return;
        }
        self.view.keyboard(ui);
        let Some(item) = self.view.selected else {
            return;
        };
        if press(Key::Enter)
            && let (Item::Folder(id), true) = (item, ready)
        {
            wishes.push(Wish::Enter(id));
        }
        if press(Key::Delete) {
            wishes.push(Wish::Recycle(item));
        }
    }
}

/// The list has the keyboard most of the time.
fn list_id() -> Id {
    Id::unique("drive-map-list")
}

impl Tool for DriveMap {
    fn width(&self) -> f32 {
        1100.0
    }

    fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> bool {
        self.pump(ui.ctx());
        // The same as in `dialogs::show`.
        let room = (ui.ctx().content_rect().height() - 60.0).max(100.0);
        let bottom = ui.cursor().top() + room;
        let mut wishes = Vec::new();
        if self.choosing {
            title(
                ui,
                t,
                Icon::Drive,
                t.accent_text,
                tr("Which drive do you want to look at?"),
            );
            self.drives(ui, app, t, fresh, bottom, &mut wishes);
        } else {
            // In a small window the map needs the space more.
            if room > 340.0 {
                let text = tr("What takes up the space");
                title(ui, t, Icon::Drive, t.accent_text, text);
            }
            self.keyboard(ui, &mut wishes);
            self.place(ui, app, t, &mut wishes);
            self.contents(ui, app, t, bottom, &mut wishes);
            // Not before the list is there: in the first frame of a dialog everything is still switched off.
            if fresh {
                ui.memory_mut(|m| m.request_focus(list_id()));
            }
            self.actions(ui, t, &mut wishes);
        }
        let mut close = false;
        for wish in wishes {
            close |= self.grant(app, wish);
        }
        close
    }

    fn op_finished(&mut self, outcome: &OpOutcome) {
        let gone: Vec<&Path> = outcome
            .records
            .iter()
            .filter_map(|r| match r {
                OpRecord::Recycled { original: path, .. } | OpRecord::DeletedForever { path } => {
                    Some(path.as_path())
                }
                _ => None,
            })
            .collect();
        if let Some(scan) = &mut self.scan {
            scan.removed.extend(gone.iter().map(PathBuf::from));
        }
        if self.is_ready() && !gone.is_empty() {
            self.change(|usage| {
                let Some(usage) = usage else {
                    return;
                };
                for path in gone {
                    if let Some(item) = usage.find(path) {
                        usage.remove(item);
                    }
                }
            });
        }
        // Messages at the bottom of the window wait until this dialog is closed.
        let usage = self.usage.as_ref();
        let ours = |path: &Path| usage.is_some_and(|u| path.starts_with(u.root()));
        if let Some(error) = outcome.errors.iter().find(|e| ours(&e.path)) {
            let name = super::sidebar::folder_label(&error.path);
            self.problem = Some(format!("{name}: {}", tr_msg(&error.message)));
        }
    }
}

impl DriveMap {
    fn actions(&self, ui: &mut Ui, t: &Theme, wishes: &mut Vec<Wish>) {
        let captions = [
            tr("Close"),
            tr("Move to Recycle Bin"),
            tr("Show in the file list"),
        ];
        let padding = 2.0 * ui.spacing().button_padding.x;
        let gap = ui.spacing().item_spacing.x;
        let widths = captions.map(|text| {
            let text = widgets::text_width(ui, text, widgets::body(ui));
            (text + padding).max(92.0) + gap
        });
        // With a high zoom only pictures fit.
        let short = widths.iter().sum::<f32>() > ui.available_width();
        let button = |ui: &mut Ui, icon, text, enabled| {
            if short {
                IconButton::new(icon, text).enabled(enabled).show(ui, t)
            } else {
                plain_button(ui, text, enabled)
            }
        };
        let selected = self.view.selected;
        let [close, recycle, reveal] = captions;
        buttons(ui, |ui| {
            if plain_button(ui, close, true).clicked() {
                wishes.push(Wish::Close);
            }
            let item = selected.filter(|&i| self.can_recycle(i));
            let clicked = button(ui, Icon::Delete, recycle, item.is_some()).clicked();
            if let (true, Some(item)) = (clicked, item) {
                wishes.push(Wish::Recycle(item));
            }
            // Without a selection it is about the folder on the map.
            let item = selected.filter(|i| !matches!(i, Item::Others(_)));
            let shown = self.usage.as_ref().is_some_and(|u| u.error().is_none());
            if button(ui, Icon::Go, reveal, shown).clicked() {
                wishes.push(item.map_or(Wish::GoThere, Wish::Reveal));
            }
        });
    }
}

#[cfg(test)]
mod tests;
