//! Files with the same content: choose where to look, wait, choose what goes to the Recycle Bin.
mod list;
mod marks;

use super::dialogs::{buttons, title};
use super::icons::Icon;
use super::theme::Theme;
use super::tools::Tool;
use super::widgets::{self, plain_button, primary_button};
use super::worker::{Job, Poll};
use crate::state::App;
use crate::{Action, panes};
use eframe::egui::{self, Key, Modifiers, Ui};
use fx_core::format;
use fx_core::i18n::{tr, tr_msg, trf, trn};
use fx_core::location::{is_same_or_inside, same_path};
use fx_core::ops::{EqualFiles, OpError, OpOutcome, OpRecord};
use fx_fs::duplicates::{self as engine, Found, Options, Progress};
#[cfg(not(test))]
use fx_shell::bin_limit::bin_limit;
use fx_shell::places::{DriveKind, real_path, system_folders};
use list::List;
use marks::{Keep, Marks};
use std::collections::HashSet;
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
    /// The search begins when no operation is running any more.
    Waiting,
    Searching {
        job: Job<Outcome>,
        progress: Arc<Progress>,
    },
    Results(Box<Results>),
}

enum Outcome {
    /// The folder belongs to the system or to programs.
    Refused,
    /// With what may go to the Recycle Bin, see `bin_room`.
    Found(Found, Option<u64>),
    Failed,
}

struct Results {
    /// Without the groups, which are in the list.
    found: Found,
    list: List,
    step: Step,
    /// See `bin_room`.
    room: Option<u64>,
    /// Of the files. A search does not leave the drive.
    drive: u64,
    /// Files that have been moved to the Recycle Bin.
    sent: usize,
    problem: Option<&'static str>,
}

enum Step {
    Choose,
    Confirm,
    /// The request is being put together, and no other operation may be running.
    Prepare(Job<Vec<EqualFiles>>, Option<Vec<EqualFiles>>),
    /// The engine compares once more, and moves.
    Work {
        report: panes::Report,
        cancelled: bool,
    },
    /// These have not been moved.
    Refused(Vec<OpError>),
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
            Page::Waiting => self.waiting(ui, app, t, focus),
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
    let real = real_path(root);
    options.skip = closed_folders(root, &real);
    let inside = |folders: &[PathBuf]| {
        let holds = |f: &PathBuf| is_same_or_inside(root, f) || is_same_or_inside(&real, f);
        folders.iter().any(holds)
    };
    let left_out = |path: &Path| path.iter().any(engine::is_always_left_out);
    if left_out(root) || left_out(&real) || inside(&options.skip) && !inside(cloud) {
        return Outcome::Refused;
    }
    options.one_by_one = fx_shell::ops::is_slow_in_parallel(root);
    match engine::find(root, &options, job.cancel, job.progress) {
        Some(found) => Outcome::Found(found, bin_room(root)),
        None => Outcome::Failed,
    }
}

fn closed_folders(root: &Path, real: &Path) -> Vec<PathBuf> {
    let mut all = system_folders(root);
    all.extend(system_folders(real));
    // The folders of the tests are in one of these.
    #[cfg(test)]
    all.retain(|f| !real_path(&std::env::temp_dir()).starts_with(f));
    by_all_names(all, root, real)
}

/// `real` is where `root` leads to. The search meets what is in there under the name of `root`.
fn by_all_names(mut folders: Vec<PathBuf>, root: &Path, real: &Path) -> Vec<PathBuf> {
    folders.extend(folders.iter().map(|f| real_path(f)).collect::<Vec<_>>());
    let below = |f: &PathBuf| {
        let rest = f.iter().skip(real.iter().count());
        is_same_or_inside(f, real).then(|| root.join(rest.collect::<PathBuf>()))
    };
    folders.extend(folders.iter().filter_map(below).collect::<Vec<_>>());
    folders
}

/// How much this tool may move to the Recycle Bin until the program ends: half of what it holds, as there is something in it
/// already, and Windows deletes the oldest items for good to make room. `None`: any amount. 0: there is no Recycle Bin.
fn bin_room(root: &Path) -> Option<u64> {
    #[cfg(windows)]
    let unknown = || Some(unknown_room(fx_shell::bin_limit::drive_size(root)));
    #[cfg(not(windows))]
    let unknown = || None;
    bin_limit(root).map_or_else(unknown, |holds| Some(holds.div_ceil(2)))
}

#[cfg(windows)]
fn unknown_room(drive: Option<u64>) -> u64 {
    const MOST: u64 = 5 << 30;
    drive.map_or(MOST, |size| (size / 50).min(MOST))
}

/// The one of a test is described by a file.
#[cfg(test)]
fn bin_limit(root: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(root.join("bin-limit")).ok()?;
    text.parse().ok()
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
        if panes::is_pending(app) {
            return self.go(Page::Waiting);
        }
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
            Poll::Lost => Outcome::Failed,
        };
        match outcome {
            Outcome::Refused => {
                self.problem = Some(tr(
                    "This folder belongs to the system or to programs, which need all of their files. Choose another one.",
                ));
                self.go(Page::Start);
            }
            Outcome::Failed => {
                self.problem = Some(tr("The search has stopped because of an internal error."));
                self.go(Page::Start);
            }
            Outcome::Found(mut found, room) => {
                let first = found.groups.first().and_then(|g| g.files.first());
                let drive = first.map_or(0, |f| f.compared().volume);
                let mut marks = Marks::new(std::mem::take(&mut found.groups));
                if room == Some(0) {
                    marks.lock();
                }
                self.go(Page::Results(Box::new(Results {
                    found,
                    list: List::new(marks, self.root.clone().unwrap_or_default()),
                    step: Step::Choose,
                    room,
                    drive,
                    sent: 0,
                    problem: None,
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

    fn waiting(&mut self, ui: &mut Ui, app: &App, t: &Theme, focus: bool) -> bool {
        if !panes::is_pending(app) {
            self.begin(app);
        }
        if wait_page(ui, t, focus) {
            self.go(Page::Start);
        }
        false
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
        let share = (total > 0).then_some((done as f64 / total as f64) as f32);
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
                "{n} group of equal files found, up to {size} can be freed",
                "{n} groups of equal files found, up to {size} can be freed",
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
            Step::Choose => results.choose(ui, app, t, focus, root, smallest),
            Step::Confirm => results.confirm(ui, app, t, focus),
            Step::Prepare(..) => results.prepare(ui, app, t, focus),
            Step::Work { .. } => results.work(ui, app, t, focus),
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

/// Another operation could take away the copy that is to stay. Returns whether the user gives up.
fn wait_page(ui: &mut Ui, t: &Theme, focus: bool) -> bool {
    title(
        ui,
        t,
        Icon::Copy,
        t.accent_text,
        tr("Waiting for another operation"),
    );
    ui.label(tr(
        "It may move or delete some of the files. This goes on by itself as soon as it has ended.",
    ));
    ui.add_space(8.0);
    widgets::progress(ui, t, None, true);
    widgets::repaint_while_visible(ui.ctx(), Duration::from_millis(200));
    let cancel = buttons(ui, |ui| plain_button(ui, tr("Cancel"), true));
    if focus {
        cancel.request_focus();
    }
    cancel.clicked() || escape(ui)
}

impl Results {
    /// How much may go to the Recycle Bin now.
    fn room(&self, app: &App) -> u64 {
        let sent = app.chrome.recycled.get(&self.drive).copied();
        self.room
            .map_or(u64::MAX, |all| all.saturating_sub(sent.unwrap_or(0)))
    }

    fn choose(
        &mut self,
        ui: &mut Ui,
        app: &App,
        t: &Theme,
        focus: bool,
        root: &Path,
        smallest: u64,
    ) -> Event {
        let marks = &self.list.marks;
        let groups = marks.groups().len() as u64;
        let heading = if groups == 0 {
            tr("No duplicate files found").to_owned()
        } else {
            trn(
                groups,
                "{n} group of equal files, up to {size} can be freed",
                "{n} groups of equal files, up to {size} can be freed",
                &[("size", &format::size(marks.spare()))],
            )
        };
        title(ui, t, Icon::Copy, t.accent_text, &heading);
        let root = root.display().to_string();
        let root = widgets::fitting_path(ui, &root, &widgets::body(ui), ui.available_width());
        widgets::dim(ui, t, root);
        self.notes(ui, t, smallest);
        if let Some(problem) = self.problem {
            ui.label(egui::RichText::new(problem).color(t.danger));
            ui.add_space(6.0);
        }
        let mut event = Event::None;
        let locked = self.list.marks.is_locked();
        if groups > 0 && locked {
            ui.label(tr(
                "This drive has no Recycle Bin, so files removed here would be gone for good. That is why this tool only shows them. Use the button at the end of a line to show the file in the file list.",
            ));
            ui.add_space(6.0);
        }
        if groups > 0 {
            if !locked {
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
            }
            let height = (ui.ctx().content_rect().height() - 330.0).clamp(90.0, 520.0);
            if let Some(path) = self.list.show(ui, t, height, focus) {
                event = Event::Reveal(path);
            }
            ui.add_space(6.0);
        }
        let (count, bytes) = self.list.marks.marked();
        let room = self.room(app);
        // Always there, so that nothing moves.
        let text = match (count, self.sent) {
            _ if bytes > room => trf(
                "{size} selected, but only {room} may go to the Recycle Bin now, so that it does not push out older files. Select fewer.",
                &[
                    ("size", &format::size(bytes)),
                    ("room", &format::size(room)),
                ],
            ),
            (0, 0) => tr("Select the files that you do not need. One of each group always stays.")
                .to_owned(),
            (0, sent) => trn(
                sent as u64,
                "{n} file has been moved to the Recycle Bin.",
                "{n} files have been moved to the Recycle Bin.",
                &[],
            ),
            _ => trn(
                count as u64,
                "{n} file selected, {size}",
                "{n} files selected, {size}",
                &[("size", &format::size(bytes))],
            ),
        };
        if groups > 0 && !locked || self.sent > 0 {
            widgets::dim(ui, t, text);
        }
        let (delete, close, again) = buttons(ui, |ui| {
            let close = plain_button(ui, tr("Close"), true);
            let ready = count > 0 && bytes <= room;
            let delete = (groups > 0 && !locked)
                .then(|| primary_button(ui, t, tr("Move to Recycle Bin"), ready));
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
            "Up to {size} will be free once the Recycle Bin is emptied.",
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
            self.problem = None;
            let marks = self.list.marks.clone();
            let job = Job::spawn(&app.ctx, "duplicates-request", move |_| marks.choices());
            return Event::Step(Step::Prepare(job, None));
        }
        if back.clicked() || escape(ui) {
            return Event::Step(Step::Choose);
        }
        Event::None
    }

    fn prepare(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, focus: bool) -> Event {
        let Step::Prepare(job, ready) = &mut self.step else {
            return Event::None;
        };
        if ready.is_none() {
            match job.poll() {
                Poll::Pending => {}
                Poll::Ready(groups) => *ready = Some(groups),
                Poll::Lost => return self.failed(),
            }
        }
        if !panes::is_pending(app)
            && let Some(groups) = ready.take()
        {
            let label = tr("Remove duplicates").to_owned();
            return Event::Step(Step::Work {
                report: panes::recycle_copies(app, label, groups),
                cancelled: false,
            });
        }
        if wait_page(ui, t, focus) {
            return Event::Step(Step::Choose);
        }
        Event::None
    }

    fn failed(&mut self) -> Event {
        self.problem = Some(tr(
            "The check has stopped because of an internal error. Search again to see which files are still there.",
        ));
        Event::Step(Step::Choose)
    }

    fn work(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, focus: bool) -> Event {
        let Step::Work { report, cancelled } = &mut self.step else {
            return Event::None;
        };
        // Nobody else would fill it any more.
        let lost = Arc::strong_count(report) == 1;
        let outcome = report.lock().take();
        if let Some(outcome) = outcome {
            let cancelled = *cancelled;
            return self.settle(app, outcome, cancelled);
        }
        if lost {
            return self.failed();
        }
        title(
            ui,
            t,
            Icon::Delete,
            t.accent_text,
            tr("Comparing once more and moving..."),
        );
        let progress = panes::progress(app, report).filter(|p| p.in_bytes && p.total > 0);
        let share = progress.map(|p| (p.done as f64 / p.total as f64) as f32);
        widgets::progress(ui, t, share, true);
        widgets::repaint_while_visible(ui.ctx(), Duration::from_millis(100));
        let stop = buttons(ui, |ui| plain_button(ui, tr("Cancel"), !*cancelled));
        if focus {
            stop.request_focus();
        }
        // What has happened until then is shown when the engine has come to a stop.
        if stop.clicked() || escape(ui) {
            *cancelled = true;
        }
        if *cancelled {
            panes::cancel(app, report);
        }
        Event::None
    }

    /// What has gone leaves the list, and so does what could not go: something is wrong with it.
    fn settle(&mut self, app: &mut App, outcome: OpOutcome, cancelled: bool) -> Event {
        // There is an error for each one that was deleted for good.
        let sent = |record: &OpRecord| match record {
            OpRecord::Recycled { original, .. } => Some(original.clone()),
            _ => None,
        };
        let mut dealt_with: HashSet<PathBuf> = outcome.records.iter().filter_map(sent).collect();
        self.sent += dealt_with.len();
        *app.chrome.recycled.entry(self.drive).or_default() += self.list.marks.size_of(&dealt_with);
        if outcome.aborted && !cancelled {
            self.problem = Some(tr(
                "The operation stopped before the end. The files that are still in the list have not been moved.",
            ));
        }
        // Without a path it is about the operation itself.
        let (refused, broken): (Vec<OpError>, Vec<OpError>) =
            (outcome.errors.into_iter()).partition(|e| !e.path.as_os_str().is_empty());
        dealt_with.extend(refused.iter().map(|e| e.path.clone()));
        self.list.forget(&dealt_with);
        if !broken.is_empty() {
            return self.failed();
        }
        if !refused.is_empty() {
            Event::Step(Step::Refused(refused))
        } else if self.list.marks.is_empty() {
            Event::Close
        } else {
            Event::Step(Step::Choose)
        }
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
                "{n} file has not been moved",
                "{n} files have not been moved",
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
                for OpError { path, message } in &files[range] {
                    list::two_lines(ui, t, row, &path.display().to_string(), &tr_msg(message));
                }
            });
        if self.sent > 0 {
            widgets::dim(
                ui,
                t,
                trn(
                    self.sent as u64,
                    "{n} file has been moved to the Recycle Bin.",
                    "{n} files have been moved to the Recycle Bin.",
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
