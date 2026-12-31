//! The coloured tags in this window: kept in memory, brought into the file that all windows share, shown in the panes.
use super::theme::Theme;
use super::widgets::{self, menu_separator};
use super::worker::{Job, take};
use crate::Action;
use crate::panes;
use crate::state::App;
use eframe::egui::{self, Sense, Stroke, Ui, accesskit::Role, vec2};
use fx_core::Location;
use fx_core::i18n::{tr_msg, trf, trn};
use fx_core::ops::OpRecord;
use fx_core::tags::{Change, MAX_TAGGED, Stored, Tag, TagSet, Tags};
use rayon::prelude::*;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Pause before trying again to write a file that can't be written.
const RETRY: Duration = Duration::from_secs(5);

/// Up to so many moved items are looked for in the file even if this window knows of no tags.
const MAX_UNKNOWN: usize = 500;

pub struct TagStore {
    now: Arc<Tags>,
    file: Option<PathBuf>,
    /// Not in the file yet.
    pending: Vec<Change>,
    todo: Todo,
    /// On their way into the file.
    sent: Vec<Change>,
    job: Option<Job<Done>>,
    /// State of the file when it was read last.
    seen: Option<Stamp>,
    not_before: Option<Instant>,
    /// The user knows that saving does not work.
    told: bool,
    window_focused: bool,
}

/// What to look at besides.
#[derive(Default)]
struct Todo {
    /// Another window may have written the file.
    file: bool,
    /// Moved, but perhaps not everything.
    moved: Vec<PathBuf>,
    /// The Recycle Bin has been emptied.
    bin: bool,
}

type Stamp = (SystemTime, u64);

struct Done {
    /// `None`: nothing new. The path is where a damaged file was kept.
    result: io::Result<Option<(Tags, Option<PathBuf>)>>,
    seen: Option<Stamp>,
}

impl TagStore {
    pub fn new(settings_file: Option<&Path>) -> Self {
        let file = settings_file.map(|f| f.with_file_name("tags.json"));
        Self {
            now: Arc::default(),
            todo: Todo {
                file: file.is_some(),
                ..Default::default()
            },
            file,
            pending: Vec::new(),
            sent: Vec::new(),
            job: None,
            seen: None,
            not_before: None,
            told: false,
            window_focused: true,
        }
    }
    pub fn now(&self) -> &Arc<Tags> {
        &self.now
    }
    fn change(&mut self, change: Change) {
        Arc::make_mut(&mut self.now).apply(&change);
        self.pending.push(change);
    }
    /// The tags go where the items have gone.
    pub fn follow(&mut self, records: &[OpRecord]) {
        // Another window may have given them tags in the meantime.
        let all = self.file.is_some() && records.len() <= MAX_UNKNOWN;
        if self.now.is_empty() && !all {
            return;
        }
        let mut now = (*self.now).clone();
        let (steps, moved) = now.follow(records, all);
        if !steps.is_empty() {
            self.now = Arc::new(now);
            self.pending.extend(steps);
            self.todo.moved.extend(moved);
        }
    }
    pub fn bin_emptied(&mut self) {
        self.todo.bin = self.now.recycled().next().is_some();
    }
    fn is_idle(&self) -> bool {
        self.pending.is_empty() && !self.todo.file && !self.todo.bin && self.todo.moved.is_empty()
    }

    /// Everything that has to be done, to be run on a worker.
    fn work(&mut self) -> impl FnOnce() -> Done + Send + use<> {
        let (tags, file, seen) = (self.now.clone(), self.file.clone(), self.seen);
        self.sent = std::mem::take(&mut self.pending);
        let mut changes = self.sent.clone();
        let todo = std::mem::take(&mut self.todo);
        move || {
            let mut gone = Vec::new();
            if todo.bin {
                gone = panes::tagged::gone_from_bin(&tags);
            }
            for from in &todo.moved {
                gone.extend(panes::tagged::gone_from(&tags, from));
            }
            let mut now = (*tags).clone();
            let forget = (!gone.is_empty()).then_some(Change::Forget(gone));
            if let Some(forget) = &forget {
                now.apply(forget);
            }
            let Some(file) = file else {
                let result = Ok(forget.map(|_| (now, None)));
                return Done { result, seen };
            };
            changes.extend(forget);
            if changes.is_empty() {
                return look(now, &file, seen);
            }
            // What others write from now on has to be read again.
            let result = now.save(&file, &changes).map(Some);
            Done { result, seen: None }
        }
    }
    /// Returns a message for the user.
    fn done(&mut self, done: Done) -> Option<String> {
        let sent = std::mem::take(&mut self.sent);
        self.seen = done.seen;
        match done.result {
            Ok(None) => {
                self.told = false;
                None
            }
            Ok(Some((mut now, kept))) => {
                self.told = false;
                self.pending.iter().for_each(|c| now.apply(c));
                if !now.is_same(&self.now) {
                    self.now = Arc::new(now);
                }
                kept.map(|path| {
                    trf(
                        "The file with your tags was damaged. It has been kept as {path}.",
                        &[("path", &path.display())],
                    )
                })
            }
            Err(e) => {
                self.pending.splice(0..0, sent);
                self.todo.file = true;
                self.not_before = Some(Instant::now() + RETRY);
                (!std::mem::replace(&mut self.told, true)).then(|| {
                    trf(
                        "The tags could not be saved. This will be tried again. {error}",
                        &[("error", &tr_msg(&e.to_string()))],
                    )
                })
            }
        }
    }
    /// At exit: what is not in the file yet.
    pub fn finish(&mut self) {
        if let Some(done) = self.job.take().and_then(Job::wait) {
            self.done(done);
        }
        self.pending.splice(0..0, std::mem::take(&mut self.sent));
        if !self.pending.is_empty() && self.file.is_some() {
            let work = self.work();
            if let Err(e) = work().result {
                eprintln!("Could not save the tags: {e}");
            }
        }
    }
}

fn look(tags: Tags, file: &Path, seen: Option<Stamp>) -> Done {
    // Before reading: whatever changes after this is noticed the next time.
    let stamp = std::fs::metadata(file)
        .ok()
        .and_then(|m| Some((m.modified().ok()?, m.len())));
    if stamp.is_none() || stamp == seen {
        return Done {
            result: Ok(None),
            seen: stamp,
        };
    }
    let result = Tags::load(file).map(|stored| match stored {
        Stored::Tags(now) => Some((*now, None)),
        Stored::Missing => None,
        // What this window knows goes into a new file with the next change.
        Stored::Damaged(kept) => Some((tags, Some(kept))),
    });
    Done {
        seen: stamp.filter(|_| result.is_ok()),
        result,
    }
}

pub fn pump(ctx: &egui::Context, app: &mut App) {
    let focused = ctx.input(|i| i.focused);
    let store = &mut app.tags;
    if focused && !std::mem::replace(&mut store.window_focused, focused) {
        store.todo.file |= store.file.is_some();
    }
    store.window_focused = focused;
    let message = take(&mut store.job).and_then(|done| store.done(done));
    if store.job.is_none() {
        // The worker has died.
        store.pending.splice(0..0, std::mem::take(&mut store.sent));
        let wait = store.not_before.map(|at| at - Instant::now());
        if let Some(wait) = wait.filter(|w| !w.is_zero()) {
            ctx.request_repaint_after(wait);
        } else if !store.is_idle() {
            store.not_before = None;
            let work = store.work();
            store.job = Some(Job::spawn(ctx, "tags", move |_| work()));
        }
    }
    let now = app.tags.now.clone();
    for pane in app.tabs.iter_mut().flat_map(|t| &mut t.panes) {
        panes::set_tags(pane, &now);
    }
    if let Some(text) = message {
        app.chrome.toasts.add(text, true, None);
    }
}

/// Tags of the selected items: those that all of them have, and those that any of them has.
pub fn of_selection(app: &App) -> (TagSet, TagSet) {
    let (tags, pane) = (&app.tags.now, app.pane());
    let none = (TagSet::NONE, TagSet::NONE);
    let nothing_here = match pane.location() {
        Location::Folder(dir) => tags.list(Some(dir)).next().is_none(),
        _ => tags.is_empty(),
    };
    if nothing_here {
        return none;
    }
    let paths = pane.selected_paths();
    if paths.is_empty() {
        return none;
    }
    // With 200,000 selected items this would take half a second on one core.
    let sets = paths.par_iter().with_min_len(256).map(|p| tags.of(p));
    sets.map(|set| (set, set)).reduce(
        || (TagSet::ALL, TagSet::NONE),
        |a, b| (a.0.and(b.0), a.1.or(b.1)),
    )
}

/// Give the tag to all selected items, or take it away if all have it.
pub fn toggle(app: &mut App, tag: Tag) {
    let pane = app.pane();
    if !matches!(
        pane.location(),
        Location::Folder(_) | Location::Search { .. }
    ) {
        return;
    }
    let paths = pane.selected_paths();
    if paths.is_empty() {
        return;
    }
    let remove = of_selection(app).0.contains(tag);
    if !remove && app.tags.now.is_full_for(&paths) {
        let text = trn(
            MAX_TAGGED as u64,
            "At most {n} item can have tags.",
            "At most {n} items can have tags.",
            &[],
        );
        app.push(Action::Toast { text, error: true });
        return;
    }
    let (on, off) = match remove {
        true => (TagSet::NONE, tag.into()),
        false => (tag.into(), TagSet::NONE),
    };
    app.tags.change(Change::Set {
        paths,
        add: on,
        remove: off,
    });
}

/// `gone`: found missing while the list of a tag was made. While something is being moved, a file can be missing for a
/// moment; the next look will tell.
pub fn forget(app: &mut App, gone: Vec<PathBuf>) {
    if app.ops.is_empty() {
        app.tags.change(Change::Forget(gone));
    }
}

pub fn rename(app: &mut App, tag: Tag, name: &str) {
    // The name of the colour, in whatever language, is no name of its own.
    let own = match Tag::of_word(name) {
        Some(t) if t == tag => "",
        _ => name,
    };
    app.tags.change(Change::Name(tag, own.to_owned()));
}

/// The row of colours in the context menu. `state` is what `of_selection` said.
pub fn menu_row(ui: &mut Ui, app: &mut App, t: &Theme, (all, any): (TagSet, TagSet)) {
    menu_separator(ui, t);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for tag in Tag::ALL {
            let (rect, resp) = ui.allocate_exact_size(vec2(29.0, 30.0), Sense::click());
            let on = all.contains(tag);
            let radius = if resp.hovered() || resp.has_focus() {
                8.5
            } else {
                7.0
            };
            let color = t.tag(tag);
            ui.painter().circle_filled(rect.center(), radius, color);
            if any.contains(tag) {
                // A thin ring: only some of the items have it.
                let width = if on { 2.0 } else { 1.0 };
                let ring = Stroke::new(width, t.text);
                ui.painter().circle_stroke(rect.center(), 11.0, ring);
            }
            let round = egui::CornerRadius::same(9);
            widgets::focus_ring(ui, t, rect.shrink(1.0), &resp, round);
            let name = app.tags.now.name(tag);
            widgets::describe_selected(&resp, Role::CheckBox, on, &name);
            if resp.clicked() {
                app.push(Action::ToggleTag(tag));
                ui.close();
            }
            resp.on_hover_text(name);
        }
    });
}
