//! Files with the same content: choose where to look, wait, choose what goes to the Recycle Bin.
mod list;
mod marks;

use super::dialogs::{buttons, title};
use super::icons::Icon;
use super::theme::Theme;
use super::tools::Tool;
use super::widgets::{self, plain_button, primary_button};
use super::worker::{Job, Poll};
use crate::Action;
use crate::state::App;
use eframe::egui::{self, Key, Modifiers, Ui};
use fx_core::format;
use fx_core::i18n::{tr, trf, trn};
use fx_core::location::{is_same_or_inside, same_path};
use fx_fs::duplicates::{self as engine, Checked, Found, Options, Progress, Refusal};
use fx_shell::places::DriveKind;
use list::List;
use marks::{Keep, Marks};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const SMALLEST: [u64; 5] = [1 << 10, 100 << 10, 1 << 20, 10 << 20, 100 << 20];

pub struct Duplicates {
    page: Page,
    /// Where to look.
    root: Option<PathBuf>,
    /// Folder of the active pane.
    current: Option<PathBuf>,
    /// Index into `SMALLEST`.
    smallest: usize,
    hidden: bool,
    /// Why the last search did not take place.
    problem: Option<&'static str>,
    /// The default button of a new page still has to receive the keyboard focus.
    fresh: bool,
}

enum Page {
    Start,
    Searching {
        job: Job<Outcome>,
        progress: Arc<Progress>,
    },
    Results(Box<Results>),
}

enum Outcome {
    /// The folder belongs to the system or to programs.
    Refused,
    Found(Option<Found>),
}

struct Results {
    /// Without the groups, which are in the list.
    found: Found,
    list: List,
    step: Step,
    /// Files that have just been handed over to the Recycle Bin.
    sent: usize,
}

enum Step {
    Choose,
    Confirm,
    Check(Job<Option<Checked>>),
    /// These have not been deleted.
    Refused(Vec<(PathBuf, Refusal)>),
}

pub fn open(app: &App) -> Option<Box<dyn Tool>> {
    let current = app.pane().location().folder().map(Path::to_path_buf);
    Some(Box::new(Duplicates {
        page: Page::Start,
        root: current.clone(),
        current,
        smallest: 0,
        hidden: false,
        problem: None,
        fresh: true,
    }))
}

impl Tool for Duplicates {
    fn width(&self) -> f32 {
        match &self.page {
            Page::Results(r) if matches!(r.step, Step::Choose | Step::Refused(_)) => 900.0,
            _ => 560.0,
        }
    }

    fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> bool {
        if fresh {
            // Closed to look at one of the files.
            if let Some(kept) = app.chrome.duplicates.take() {
                *self = *kept;
            }
            self.fresh = true;
        }
        self.pump();
        let focus = std::mem::take(&mut self.fresh);
        let close = match &mut self.page {
            Page::Start => self.start(ui, app, t, focus),
            Page::Searching { .. } => self.searching(ui, t, focus),
            Page::Results(_) => self.results(ui, app, t, focus),
        };
        if self.fresh {
            ui.ctx().request_repaint();
        }
        close
    }
}

/// WORKER.
fn search(root: &Path, cloud: &[PathBuf], mut options: Options, job: SearchJob) -> Outcome {
    options.skip = fx_shell::places::system_folders(root);
    let inside = |folders: &[PathBuf]| folders.iter().any(|f| is_same_or_inside(root, f));
    if inside(&options.skip) && !inside(cloud) {
        return Outcome::Refused;
    }
    options.one_by_one = fx_shell::ops::is_slow_in_parallel(root);
    Outcome::Found(engine::find(root, &options, job.cancel, job.progress))
}

struct SearchJob<'a> {
    cancel: &'a fx_core::CancelToken,
    progress: &'a Progress,
}

/// "1 KB" instead of "1.00 KB".
fn round_size(bytes: u64) -> String {
    let text = format::size(bytes);
    let digits = text.find(|c: char| !c.is_ascii_digit());
    let unit = text.rfind(' ');
    match digits.zip(unit) {
        Some((digits, unit)) => format!("{}{}", &text[..digits], &text[unit..]),
        None => text,
    }
}

impl Duplicates {
    fn go(&mut self, page: Page) {
        self.page = page;
        self.fresh = true;
    }

    fn begin(&mut self, app: &App) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.problem = None;
        let options = Options {
            min_size: SMALLEST[self.smallest],
            hidden: self.hidden,
            ..Options::default()
        };
        let cloud = &app.chrome.places.folders.cloud;
        let cloud: Vec<PathBuf> = cloud.iter().map(|p| p.path.clone()).collect();
        let progress = Arc::new(Progress::default());
        let live = progress.clone();
        let job = Job::spawn(&app.ctx, "duplicates", move |cancel| {
            let job = SearchJob {
                cancel,
                progress: &live,
            };
            search(&root, &cloud, options, job)
        });
        self.go(Page::Searching { job, progress });
    }

    fn pump(&mut self) {
        let Page::Searching { job, .. } = &self.page else {
            return;
        };
        let outcome = match job.poll() {
            Poll::Pending => return,
            Poll::Ready(outcome) => outcome,
            Poll::Lost => Outcome::Found(None),
        };
        match outcome {
            Outcome::Refused => {
                self.problem = Some(tr(
                    "This folder belongs to the system or to programs, which need all of their files. Choose another one.",
                ));
                self.go(Page::Start);
            }
            Outcome::Found(None) => {
                self.problem = Some(tr("The search has stopped because of an internal error."));
                self.go(Page::Start);
            }
            Outcome::Found(Some(mut found)) => {
                let marks = Marks::new(std::mem::take(&mut found.groups));
                self.go(Page::Results(Box::new(Results {
                    found,
                    list: List::new(marks, self.root.clone().unwrap_or_default()),
                    step: Step::Choose,
                    sent: 0,
                })));
            }
        }
    }

    fn start(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, focus: bool) -> bool {
        title(ui, t, Icon::Copy, t.accent_text, tr("Find duplicate files"));
        ui.label(tr(
            "Finds files with exactly the same content, whatever their names are.",
        ));
        if let Some(problem) = self.problem {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(problem).color(t.danger));
        }
        widgets::section(ui, t, tr("Where to look"));
        if let Some(current) = self.current.clone() {
            let path = current.display().to_string();
            let room = ui.available_width() - 60.0;
            let text = widgets::fitting_path(ui, &path, &widgets::body(ui), room);
            widgets::radio(ui, t, &mut self.root, Some(current), &text);
        }
        for drive in &app.chrome.places.drives {
            let is_current = |c: &PathBuf| same_path(c, &drive.root);
            if drive.kind == DriveKind::Optical
                || drive.total == 0
                || self.current.as_ref().is_some_and(is_current)
            {
                continue;
            }
            let root = Some(drive.root.clone());
            widgets::radio(ui, t, &mut self.root, root, &drive.name);
        }
        widgets::section(ui, t, tr("Smallest size"));
        ui.horizontal_wrapped(|ui| {
            for (n, size) in SMALLEST.into_iter().enumerate() {
                widgets::radio(ui, t, &mut self.smallest, n, &round_size(size));
            }
        });
        ui.add_space(4.0);
        widgets::check(ui, t, &mut self.hidden, tr("Include hidden items"));
        ui.add_space(4.0);
        widgets::dim(
            ui,
            t,
            tr(
                "Links, files that are only in the cloud, and the folders of the system and of programs are left out.",
            ),
        );
        let ready = self.root.is_some();
        let (search, cancel) = buttons(ui, |ui| {
            let cancel = plain_button(ui, tr("Cancel"), true);
            (primary_button(ui, t, tr("Search"), ready), cancel)
        });
        if focus {
            (if ready { &search } else { &cancel }).request_focus();
        }
        if search.clicked() {
            self.begin(app);
        }
        cancel.clicked()
    }

    fn searching(&mut self, ui: &mut Ui, t: &Theme, focus: bool) -> bool {
        let Page::Searching { progress, .. } = &self.page else {
            return false;
        };
        let number = |n: &std::sync::atomic::AtomicU64| n.load(Relaxed);
        title(
            ui,
            t,
            Icon::Copy,
            t.accent_text,
            tr("Looking for duplicate files..."),
        );
        let root = self.root.as_deref().unwrap_or(Path::new(""));
        let path = root.display().to_string();
        let path = widgets::fitting_path(ui, &path, &widgets::body(ui), ui.available_width());
        widgets::dim(ui, t, path);
        ui.add_space(8.0);
        let (done, total) = (number(&progress.done), number(&progress.total));
        let share = (total > 0).then(|| (done as f64 / total as f64) as f32);
        widgets::progress(ui, t, share, true);
        ui.add_space(8.0);
        let files = number(&progress.files);
        ui.label(if total == 0 {
            trn(
                files,
                "Reading the folders: {n} file so far",
                "Reading the folders: {n} files so far",
                &[],
            )
        } else {
            trf(
                "Comparing files of the same size: {percent} %",
                &[("percent", &((share.unwrap_or(0.0) * 100.0) as u32).min(100))],
            )
        });
        let size = format::size(number(&progress.spare));
        // Always there, so that nothing moves when the first ones are found.
        widgets::dim(
            ui,
            t,
            trn(
                number(&progress.groups),
                "{n} group of equal files found, {size} can be freed",
                "{n} groups of equal files found, {size} can be freed",
                &[("size", &size)],
            ),
        );
        widgets::repaint_while_visible(ui.ctx(), Duration::from_millis(100));
        let cancel = buttons(ui, |ui| plain_button(ui, tr("Cancel"), true));
        if focus {
            cancel.request_focus();
        }
        if cancel.clicked() {
            self.go(Page::Start);
        }
        false
    }

    fn results(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, focus: bool) -> bool {
        let smallest = SMALLEST[self.smallest];
        let root = self.root.as_deref().unwrap_or(Path::new(""));
        let Page::Results(results) = &mut self.page else {
            return false;
        };
        let event = match &mut results.step {
            Step::Choose => results.choose(ui, t, focus, root, smallest),
            Step::Confirm => results.confirm(ui, app, t, focus),
            Step::Check(_) => results.check(ui, app, t, focus),
            Step::Refused(_) => results.refused(ui, t, focus),
        };
        match event {
            Event::None => {}
            Event::Step(step) => {
                results.step = step;
                self.fresh = true;
            }
            Event::NewSearch => {
                // The pane may show another folder after a look at one of the files.
                let current = app.pane().location().folder().map(Path::to_path_buf);
                if self.root == self.current {
                    self.root.clone_from(&current);
                }
                self.current = current;
                self.go(Page::Start);
            }
            Event::Close => return true,
            Event::Reveal(path) => {
                app.push(Action::Reveal(path));
                let kept = Self {
                    page: std::mem::replace(&mut self.page, Page::Start),
                    root: self.root.clone(),
                    current: self.current.clone(),
                    problem: None,
                    ..*self
                };
                app.chrome.duplicates = Some(Box::new(kept));
                return true;
            }
        }
        false
    }
}

enum Event {
    None,
    Step(Step),
    /// Show this file in its folder. The results are there again when the tool is opened the next time.
    Reveal(PathBuf),
    NewSearch,
    Close,
}

/// On the pages that follow the list, Escape goes one step back. The list would be lost if it closed the dialog.
fn escape(ui: &Ui) -> bool {
    ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
}

impl Results {
    fn choose(&mut self, ui: &mut Ui, t: &Theme, focus: bool, root: &Path, smallest: u64) -> Event {
        let marks = &self.list.marks;
        let groups = marks.groups().len() as u64;
        let heading = if groups == 0 {
            tr("No duplicate files found").to_owned()
        } else {
            trn(
                groups,
                "{n} group of equal files, {size} can be freed",
                "{n} groups of equal files, {size} can be freed",
                &[("size", &format::size(marks.spare()))],
            )
        };
        title(ui, t, Icon::Copy, t.accent_text, &heading);
        let root = root.display().to_string();
        let root = widgets::fitting_path(ui, &root, &widgets::body(ui), ui.available_width());
        widgets::dim(ui, t, root);
        self.notes(ui, t, smallest);
        let mut event = Event::None;
        if groups > 0 {
            ui.horizontal_wrapped(|ui| {
                let marks = &mut self.list.marks;
                if widgets::chip(
                    ui,
                    t,
                    tr("Select all but the newest"),
                    tr("The newest file of each group stays"),
                )
                .clicked()
                {
                    marks.mark_all_but(Keep::Newest);
                }
                if widgets::chip(
                    ui,
                    t,
                    tr("Select all but the oldest"),
                    tr("The oldest file of each group stays"),
                )
                .clicked()
                {
                    marks.mark_all_but(Keep::Oldest);
                }
                if widgets::chip(ui, t, tr("Select none"), tr("Select none")).clicked() {
                    marks.clear();
                }
            });
            ui.add_space(6.0);
            let height = (ui.ctx().content_rect().height() - 330.0).clamp(90.0, 520.0);
            if let Some(path) = self.list.show(ui, t, height, focus) {
                event = Event::Reveal(path);
            }
            ui.add_space(6.0);
        }
        let (count, bytes) = self.list.marks.marked();
        // Always there, so that nothing moves.
        let text = match (count, self.sent) {
            (0, 0) => tr("Select the files that you do not need. One of each group always stays.")
                .to_owned(),
            (0, sent) => trn(
                sent as u64,
                "{n} file goes to the Recycle Bin.",
                "{n} files go to the Recycle Bin.",
                &[],
            ),
            _ => trn(
                count as u64,
                "{n} file selected, {size}",
                "{n} files selected, {size}",
                &[("size", &format::size(bytes))],
            ),
        };
        if groups > 0 || self.sent > 0 {
            widgets::dim(ui, t, text);
        }
        let (delete, close, again) = buttons(ui, |ui| {
            let close = plain_button(ui, tr("Close"), true);
            let delete =
                (groups > 0).then(|| primary_button(ui, t, tr("Move to Recycle Bin"), count > 0));
            (delete, close, plain_button(ui, tr("New search"), true))
        });
        if focus && groups == 0 {
            close.request_focus();
        }
        if delete.is_some_and(|d| d.clicked()) {
            event = Event::Step(Step::Confirm);
        }
        if again.clicked() {
            event = Event::NewSearch;
        }
        if close.clicked() {
            event = Event::Close;
        }
        event
    }

    /// What the search did not look at.
    fn notes(&self, ui: &mut Ui, t: &Theme, smallest: u64) {
        let Found {
            files,
            unreadable,
            changed,
            unread_folders,
            ..
        } = self.found;
        widgets::dim(
            ui,
            t,
            trn(
                files,
                "{n} file was looked at. Files smaller than {size} were left out.",
                "{n} files were looked at. Files smaller than {size} were left out.",
                &[("size", &round_size(smallest))],
            ),
        );
        let mut missed = Vec::new();
        if unreadable > 0 {
            missed.push(trn(
                unreadable,
                "{n} file could not be read.",
                "{n} files could not be read.",
                &[],
            ));
        }
        if changed > 0 {
            missed.push(trn(
                changed,
                "{n} file changed during the search.",
                "{n} files changed during the search.",
                &[],
            ));
        }
        if unread_folders > 0 {
            missed.push(trn(
                unread_folders,
                "{n} folder could not be opened.",
                "{n} folders could not be opened.",
                &[],
            ));
        }
        if !missed.is_empty() {
            widgets::dim(ui, t, missed.join(" "));
        }
        ui.add_space(6.0);
    }

    fn confirm(&mut self, ui: &mut Ui, app: &App, t: &Theme, focus: bool) -> Event {
        let (count, bytes) = self.list.marks.marked();
        title(
            ui,
            t,
            Icon::Delete,
            t.accent_text,
            &trn(
                count as u64,
                "Move {n} file to the Recycle Bin?",
                "Move {n} files to the Recycle Bin?",
                &[],
            ),
        );
        ui.label(tr("At least one file of each group stays where it is."));
        ui.label(trf(
            "{size} will be free once the Recycle Bin is emptied.",
            &[("size", &format::size(bytes))],
        ));
        let (delete, back) = buttons(ui, |ui| {
            let back = plain_button(ui, tr("Back"), true);
            (primary_button(ui, t, tr("Move to Recycle Bin"), true), back)
        });
        if focus {
            delete.request_focus();
        }
        if delete.clicked() {
            let marks = self.list.marks.clone();
            let job = Job::spawn(&app.ctx, "duplicates-check", move |cancel| {
                engine::recheck(&marks.choices(), cancel)
            });
            return Event::Step(Step::Check(job));
        }
        if back.clicked() || escape(ui) {
            return Event::Step(Step::Choose);
        }
        Event::None
    }

    fn check(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, focus: bool) -> Event {
        let Step::Check(job) = &self.step else {
            return Event::None;
        };
        let checked = match job.poll() {
            Poll::Pending => None,
            Poll::Ready(checked) => Some(checked.unwrap_or_default()),
            Poll::Lost => Some(Checked::default()),
        };
        if let Some(Checked { remove, refused }) = checked {
            self.sent = remove.len();
            let gone = remove.iter().chain(refused.iter().map(|(path, _)| path));
            self.list.forget(&gone.cloned().collect());
            if !remove.is_empty() {
                app.push(Action::DeleteConfirmed {
                    paths: remove,
                    permanent: false,
                });
            }
            return if !refused.is_empty() {
                Event::Step(Step::Refused(refused))
            } else if self.list.marks.is_empty() {
                Event::Close
            } else {
                Event::Step(Step::Choose)
            };
        }
        title(
            ui,
            t,
            Icon::Delete,
            t.accent_text,
            tr("Making sure that nothing has changed..."),
        );
        widgets::progress(ui, t, None, true);
        let cancel = buttons(ui, |ui| plain_button(ui, tr("Cancel"), true));
        if focus {
            cancel.request_focus();
        }
        if cancel.clicked() || escape(ui) {
            return Event::Step(Step::Choose);
        }
        Event::None
    }

    fn refused(&mut self, ui: &mut Ui, t: &Theme, focus: bool) -> Event {
        let Step::Refused(files) = &self.step else {
            return Event::None;
        };
        title(
            ui,
            t,
            Icon::Info,
            t.accent_text,
            &trn(
                files.len() as u64,
                "{n} file stays where it is",
                "{n} files stay where they are",
                &[],
            ),
        );
        let row = 40.0;
        let height = (ui.ctx().content_rect().height() - 260.0).clamp(row, 320.0);
        egui::ScrollArea::vertical()
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, true])
            .show_rows(ui, row, files.len(), |ui, range| {
                for (path, why) in &files[range] {
                    let why = match why {
                        Refusal::Changed => {
                            tr("It has changed since it was compared, or it is gone.")
                        }
                        Refusal::NothingStays => {
                            tr("The equal file that was to stay is gone or has changed.")
                        }
                    };
                    list::two_lines(ui, t, row, &path.display().to_string(), why);
                }
            });
        if self.sent > 0 {
            widgets::dim(
                ui,
                t,
                trn(
                    self.sent as u64,
                    "{n} file goes to the Recycle Bin.",
                    "{n} files go to the Recycle Bin.",
                    &[],
                ),
            );
        }
        let ok = buttons(ui, |ui| plain_button(ui, tr("Continue"), true));
        if focus {
            ok.request_focus();
        }
        if !ok.clicked() && !escape(ui) {
            Event::None
        } else if self.list.marks.is_empty() {
            Event::Close
        } else {
            Event::Step(Step::Choose)
        }
    }
}

#[cfg(test)]
mod tests;
