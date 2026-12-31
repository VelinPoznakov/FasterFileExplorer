//! Differences between two folders, and making them equal: choose the folders, look at what is different, look at what is
//! going to happen.
mod preview;
mod result;

use super::address::env;
use super::dialogs::{buttons, focus_if, title};
use super::icons::Icon;
use super::theme::Theme;
use super::tools::Tool;
use super::widgets::{self, IconButton, MenuItem, plain_button, primary_button};
use super::worker::{Job, Poll};
use crate::state::{App, Pane};
use eframe::egui::accesskit::Role;
use eframe::egui::{self, Key, Modifiers, TextEdit, Ui, WidgetInfo};
use fx_core::Location;
use fx_core::compare::{Clock, Comparison, Side};
use fx_core::format;
use fx_core::i18n::{tr, trf, trn};
use fx_core::location::{is_same_or_inside, same_path};
use fx_fs::compare::{Progress, Refusal, compare};
use fx_shell::places::{self, Drive, DriveKind};
use preview::Preview;
use result::Shown;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

pub fn open(app: &App) -> Option<Box<dyn Tool>> {
    Some(Box::new(Compare::new(app)))
}

enum Page {
    Choose,
    Reading {
        job: Job<Result<Shown, String>>,
        progress: Arc<Progress>,
    },
    Result,
    Preview(Box<Preview>),
}

struct Compare {
    /// As typed, left and right.
    folders: [String; 2],
    contents: bool,
    problem: Option<String>,
    page: Page,
    /// Kept while the preview is open.
    result: Option<Shown>,
    /// The default button of a new page still has to receive the keyboard focus.
    fresh: bool,
}

/// What a page wants after a frame.
enum Next {
    Stay,
    Go(Page),
    Close,
}

fn address(pane: &Pane) -> String {
    match pane.location() {
        folder @ Location::Folder(_) => folder.address(),
        _ => String::new(),
    }
}

/// What the drive of a folder can do.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    /// How many bytes its Recycle Bin takes without dropping anything. 0: there is none.
    bin: u64,
    free: Option<u64>,
}

impl Place {
    fn of(folder: &Path, drive: Option<&Drive>) -> Self {
        let has_bin = |d: &Drive| {
            d.kind == DriveKind::Fixed
                || (cfg!(target_os = "macos") && d.kind == DriveKind::Removable)
        };
        let bin = if drive.is_some_and(has_bin) {
            room(folder)
        } else {
            0
        };
        Self {
            bin,
            free: drive.filter(|d| d.total > 0).map(|d| d.free),
        }
    }
}

/// Once its limit is reached, the Recycle Bin silently drops what has been in it for the longest time.
fn room(folder: &Path) -> u64 {
    // Tests leave the Recycle Bin of the user alone.
    if cfg!(test) {
        5 << 30
    } else {
        fx_shell::bin_limit::room(folder).unwrap_or(u64::MAX)
    }
}

/// `real`: where the folder really is. A link may lead to another drive.
fn drive_of<'a>(path: &Path, real: &Path, drives: &'a [Drive]) -> Option<&'a Drive> {
    let around = |path: &Path| {
        let around = drives.iter().filter(|d| is_same_or_inside(path, &d.root));
        around.max_by_key(|d| d.root.as_os_str().len())
    };
    let real = real.to_string_lossy();
    if real.starts_with(r"\\?\UNC\") {
        // On another computer, whatever drive the link to it is on. That one's Recycle Bin is of no use there.
        return around(path).filter(|d| d.kind == DriveKind::Network);
    }
    around(Path::new(real.trim_start_matches(r"\\?\"))).or_else(|| around(path))
}

/// WORKER.
fn read(
    [left, right]: [PathBuf; 2],
    contents: bool,
    progress: &Progress,
    cancel: &fx_core::CancelToken,
) -> Result<Shown, String> {
    let drives = places::drives();
    let drive = |path: &Path| {
        drive_of(
            path,
            &std::fs::canonicalize(path).unwrap_or_default(),
            &drives,
        )
    };
    let on = [drive(&left), drive(&right)];
    let system = |drive: Option<&Drive>| drive.map_or("", |d| d.file_system.as_str()).to_owned();
    let clock = Clock::of(&system(on[0]), &system(on[1]));
    let all = compare(&left, &right, clock, contents, progress, cancel);
    let all = all.map_err(|refusal| match refusal {
        Refusal::Cancelled => String::new(),
        Refusal::Same => tr("Both are the same folder. Choose two different ones.").into(),
        Refusal::Inside(_) => {
            tr("One of these folders is inside the other one. They cannot be compared.").into()
        }
        Refusal::Unreadable(side, e) => {
            let folder = if side == Side::Left { &left } else { &right };
            match e.kind() {
                ErrorKind::NotFound | ErrorKind::NotADirectory => not_found(folder.display()),
                _ => trf(
                    "Cannot check {folder}: {error}",
                    &[("folder", &folder.display()), ("error", &e)],
                ),
            }
        }
    })?;
    let places = [Place::of(&left, on[0]), Place::of(&right, on[1])];
    Ok(Shown::new(all, places))
}

fn not_found(text: impl std::fmt::Display) -> String {
    trf(
        "Cannot find '{text}'. Check the spelling and try again.",
        &[("text", &text)],
    )
}

/// The last parts of two paths, or all of them if those are the same.
fn names(all: &Comparison) -> [String; 2] {
    let paths = [&all.left, &all.right];
    let names = paths.map(|p| Location::Folder(p.clone()).title());
    if names[0].to_lowercase() == names[1].to_lowercase() {
        paths.map(|p| widgets::short_path(&p.display().to_string(), 48))
    } else {
        names
    }
}

/// "12 files, 3 folders (5 MB)"
fn amount(files: u64, folders: u64, bytes: u64) -> String {
    let mut parts = Vec::new();
    if files > 0 || folders == 0 {
        parts.push(trn(files, "{n} file", "{n} files", &[]));
    }
    if folders > 0 {
        parts.push(trn(folders, "{n} folder", "{n} folders", &[]));
    }
    format!("{} ({})", parts.join(", "), format::size(bytes))
}

impl Compare {
    /// The folders of both panes, or the current one and another that is still to be chosen.
    fn new(app: &App) -> Self {
        let folders = match app.tab().panes.as_slice() {
            [left, right] => [address(left), address(right)],
            _ => [address(app.pane()), String::new()],
        };
        Self {
            folders,
            contents: false,
            problem: None,
            page: Page::Choose,
            result: None,
            fresh: true,
        }
    }

    fn start(&mut self, ctx: &egui::Context) -> Result<Page, String> {
        let parse = |text: &str| match Location::parse(text, None, &env) {
            Ok(Location::Folder(path)) if path.is_absolute() => Ok(path),
            _ if text.trim().is_empty() => Err(tr("Choose both folders first.").to_owned()),
            _ => Err(not_found(text.trim())),
        };
        let folders = [parse(&self.folders[0])?, parse(&self.folders[1])?];
        let progress = Arc::new(Progress::default());
        let (seen, contents) = (progress.clone(), self.contents);
        let job = Job::spawn(ctx, "compare", move |cancel| {
            read(folders, contents, &seen, cancel)
        });
        Ok(Page::Reading { job, progress })
    }

    fn choose(&mut self, ui: &mut Ui, app: &App, t: &Theme, fresh: bool) -> Next {
        title(ui, t, Icon::DualPane, t.accent_text, tr("Compare folders"));
        widgets::dim(
            ui,
            t,
            tr(
                "Shows what is different. Nothing is changed before you have seen and confirmed it.",
            ),
        );
        let mut open: Vec<PathBuf> = Vec::new();
        for pane in app.tabs.iter().flat_map(|tab| &tab.panes) {
            if let Some(folder) = pane.location().folder()
                && !open.iter().any(|p| same_path(p, folder))
            {
                open.push(folder.to_owned());
            }
        }
        let empty = self.folders.iter().position(|f| f.trim().is_empty());
        for (n, (label, other)) in [
            (tr("Left folder"), tr("Open folders for the left side")),
            (tr("Right folder"), tr("Open folders for the right side")),
        ]
        .into_iter()
        .enumerate()
        {
            widgets::section(ui, t, label);
            ui.horizontal(|ui| {
                let text = &mut self.folders[n];
                let field = TextEdit::singleline(text)
                    .id_salt(label)
                    .desired_width((ui.available_width() - 90.0).max(60.0))
                    .hint_text(tr("Path of a folder"));
                let field = ui.add(field);
                field.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, label));
                focus_if(fresh && empty == Some(n), &field);
                let list = IconButton::new(Icon::ChevronDown, other)
                    .enabled(!open.is_empty())
                    .show(ui, t);
                widgets::drop_down(&list, |ui| {
                    for folder in &open {
                        let shown = Location::Folder(folder.clone()).address();
                        let short = widgets::short_path(&shown, 70);
                        if MenuItem::new(Icon::Folder, &short).show(ui, t).clicked() {
                            *text = shown;
                        }
                    }
                });
                if n == 0 {
                    let swap = IconButton::new(Icon::Sort, tr("Swap left and right"));
                    if swap.show(ui, t).clicked() {
                        self.folders.swap(0, 1);
                    }
                }
            });
        }
        ui.add_space(10.0);
        widgets::check(ui, t, &mut self.contents, tr("Compare contents"));
        widgets::dim(
            ui,
            t,
            tr(
                "Files of the same size are read completely. That takes longer, but finds what the date does not show.",
            ),
        );
        if let Some(problem) = &self.problem {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(problem).color(t.danger));
        }
        let ready = self.folders.iter().all(|f| !f.trim().is_empty());
        let (ok, cancel) = buttons(ui, |ui| {
            let cancel = plain_button(ui, tr("Cancel"), true);
            (primary_button(ui, t, tr("Compare"), ready), cancel)
        });
        focus_if(fresh && empty.is_none(), &ok);
        // Enter in one of the fields.
        let nobody = ui.memory(|m| m.focused().is_none());
        let enter = nobody && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        if cancel.clicked() {
            return Next::Close;
        }
        if ready && (ok.clicked() || enter) {
            self.problem = None;
            match self.start(ui.ctx()) {
                Ok(page) => return Next::Go(page),
                Err(problem) => self.problem = Some(problem),
            }
        }
        Next::Stay
    }
}

fn reading(ui: &mut Ui, t: &Theme, fresh: bool, progress: &Progress) -> Next {
    title(ui, t, Icon::DualPane, t.accent_text, tr("Comparing..."));
    let (read, all) = (progress.read.load(Relaxed), progress.to_read.load(Relaxed));
    let share = (all > 0).then_some((read as f64 / all as f64) as f32);
    widgets::progress(ui, t, share, true);
    ui.add_space(6.0);
    let items = progress.items.load(Relaxed);
    let mut text = trn(items, "{n} item read", "{n} items read", &[]);
    if all > 0 {
        text = trf(
            "Contents: {done} of {total}",
            &[("done", &format::size(read)), ("total", &format::size(all))],
        );
    }
    widgets::dim(ui, t, text);
    widgets::animate(ui.ctx());
    let cancel = buttons(ui, |ui| plain_button(ui, tr("Cancel"), true));
    focus_if(fresh, &cancel);
    if cancel.clicked() {
        Next::Go(Page::Choose)
    } else {
        Next::Stay
    }
}

impl Tool for Compare {
    fn width(&self) -> f32 {
        match self.page {
            Page::Result => 860.0,
            _ => 640.0,
        }
    }

    fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> bool {
        if let Page::Reading { job, .. } = &self.page {
            let page = match job.poll() {
                Poll::Pending => None,
                Poll::Ready(Ok(shown)) => {
                    self.result = Some(shown);
                    Some(Page::Result)
                }
                Poll::Ready(Err(problem)) => {
                    self.problem = Some(problem);
                    Some(Page::Choose)
                }
                Poll::Lost => {
                    self.problem = Some(tr("The folders could not be compared.").into());
                    Some(Page::Choose)
                }
            };
            if let Some(page) = page {
                self.page = page;
                self.fresh = true;
            }
        }
        let fresh = std::mem::take(&mut self.fresh) || fresh;
        let next = match (&mut self.page, &mut self.result) {
            (Page::Reading { progress, .. }, _) => reading(ui, t, fresh, progress),
            (Page::Result, Some(shown)) => shown.show(ui, t, fresh),
            (Page::Preview(preview), Some(shown)) => preview.show(ui, app, t, fresh, shown),
            _ => self.choose(ui, app, t, fresh),
        };
        match next {
            Next::Stay => false,
            Next::Close => true,
            Next::Go(page) => {
                self.page = page;
                self.fresh = true;
                ui.ctx().request_repaint();
                false
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn links_to_other_computers_have_no_recycle_bin() {
        let drive = |root: &str, kind| Drive {
            root: root.into(),
            name: root.into(),
            kind,
            file_system: "NTFS".into(),
            total: 100,
            free: 50,
            ejectable: false,
        };
        let drives = [
            drive(r"C:\", DriveKind::Fixed),
            drive(r"D:\", DriveKind::Fixed),
            drive(r"Z:\", DriveKind::Network),
        ];
        let of = |path: &str, real: &str| {
            let found = drive_of(path.as_ref(), real.as_ref(), &drives);
            let place = Place::of(path.as_ref(), found);
            (found.and_then(|d| d.root.to_str()), place.bin > 0)
        };
        assert_eq!(of(r"C:\a", r"\\?\C:\a"), (Some(r"C:\"), true));
        assert_eq!(of(r"C:\link", r"\\?\D:\a"), (Some(r"D:\"), true));
        assert_eq!(of(r"C:\link", r"\\?\UNC\nas\share\a"), (None, false));
        assert_eq!(of(r"Z:\a", r"\\?\UNC\nas\share\a"), (Some(r"Z:\"), false));
        assert_eq!(of(r"\\nas\share", r"\\?\UNC\nas\share"), (None, false));
        // Could not be found out.
        assert_eq!(of(r"C:\a", ""), (Some(r"C:\"), true));
    }
}
