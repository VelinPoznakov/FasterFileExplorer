//! Properties of one or several items: facts, sizes, attributes and the name.
use super::Call;
use super::dialogs::{buttons, title};
use super::icons::Icon;
use super::places::used_share;
use super::theme::Theme;
use super::widgets::{self, IconButton, plain_button, primary_button};
use super::worker::{Job, take};
use crate::Action;
use crate::kinds;
use crate::pictures::Pic;
use crate::state::App;
use eframe::egui::{
    self, Align, Key, Layout, Modifiers, Rect, Sense, TextEdit, Ui, accesskit::Role, vec2,
};
use fx_core::entry::{ATTR_HIDDEN, ATTR_READONLY};
use fx_core::i18n::{tr, tr_msg, trf, trn};
use fx_core::ops::OpRequest;
use fx_core::rename::validate_name;
use fx_core::{CancelToken, Entry, Location, format};
use fx_fs::size::DirSize;
use fx_shell::places::{Drive, DriveKind};
use fx_shell::system::format_time;
use rayon::prelude::*;
use std::path::{Path, PathBuf};

/// Read by the first worker.
struct Facts {
    entries: Vec<Entry>,
    /// Why the first unreadable item could not be read.
    error: Option<String>,
    target: Option<PathBuf>,
}

/// State of an attribute over all items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attr {
    Off,
    On,
    Mixed,
}

impl Attr {
    fn of(entries: &[Entry], bit: u32) -> Self {
        let set = entries.iter().filter(|e| e.attrs & bit != 0).count();
        match set {
            0 => Self::Off,
            n if n == entries.len() => Self::On,
            _ => Self::Mixed,
        }
    }
}

struct Attribute {
    label: &'static str,
    bit: u32,
    was: Attr,
    now: Attr,
}

pub struct Properties {
    paths: Vec<PathBuf>,
    drive: Option<Drive>,
    /// Shown name; editable for a single ordinary item.
    name: String,
    old_name: String,
    can_rename: bool,
    /// Items of the Recycle Bin are described by their original name and place, and cannot be changed.
    recycled: Option<Entry>,
    facts: Option<Facts>,
    facts_job: Option<Job<Facts>>,
    size: Option<Option<DirSize>>,
    size_job: Option<Job<Option<DirSize>>>,
    allocated: Option<Option<u64>>,
    allocated_job: Option<Job<Option<u64>>>,
    attributes: [Attribute; 2],
    /// The focus is on a button other than OK, which Enter then presses.
    elsewhere: bool,
}

/// WORKER.
fn read_facts(paths: &[PathBuf]) -> Facts {
    let results: Vec<_> = paths.par_iter().map(|p| fx_fs::list::stat(p)).collect();
    let error = results
        .iter()
        .find_map(|r| r.as_ref().err())
        .map(ToString::to_string);
    let target = match paths {
        [one] if is_shortcut(one) => fx_shell::launch::resolve_shortcut(one),
        _ => None,
    };
    Facts {
        entries: results.into_iter().flatten().collect(),
        error,
        target,
    }
}

fn is_shortcut(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

/// WORKER.
fn total_size(paths: &[PathBuf], cancel: &CancelToken) -> Option<DirSize> {
    let mut sum = DirSize::default();
    for p in paths {
        sum += fx_fs::size::dir_size(p, cancel)?;
    }
    Some(sum)
}

#[cfg(windows)]
mod disk {
    //! Space really taken by a file: differs from its size for compressed, sparse and cloud files.
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
        fn GetDiskFreeSpaceW(
            root: *const u16,
            sectors: *mut u32,
            bytes: *mut u32,
            free: *mut u32,
            total: *mut u32,
        ) -> i32;
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    /// Size of an allocation unit on the volume of `path`.
    pub fn cluster(path: &Path) -> u64 {
        let root = path.ancestors().last().unwrap_or(path);
        let (mut sectors, mut bytes, mut free, mut total) = (0, 0, 0, 0);
        let name = wide(root);
        // SAFETY: a NUL-terminated string and four valid out pointers.
        let ok = unsafe {
            GetDiskFreeSpaceW(
                name.as_ptr(),
                &mut sectors,
                &mut bytes,
                &mut free,
                &mut total,
            )
        };
        let size = u64::from(sectors) * u64::from(bytes);
        if ok != 0 && size > 0 { size } else { 4096 }
    }

    /// `known` is used when the file cannot be asked.
    pub fn allocated(file: &Path, known: u64, cluster: u64) -> u64 {
        let mut high = 0;
        let name = wide(&fx_fs::list::verbatim(file));
        // SAFETY: a NUL-terminated string and a valid out pointer. Asks for metadata only, nothing is downloaded.
        let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &mut high) };
        let bytes = if low == u32::MAX {
            known
        } else {
            u64::from(high) << 32 | u64::from(low)
        };
        bytes.div_ceil(cluster) * cluster
    }
}

#[cfg(not(windows))]
mod disk {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    /// Of APFS.
    pub fn cluster(_: &Path) -> u64 {
        4096
    }

    /// `known` is used when the file cannot be asked.
    pub fn allocated(file: &Path, known: u64, cluster: u64) -> u64 {
        // Whatever the volume, the system counts in blocks of this size.
        const BLOCK: u64 = 512;
        match std::fs::symlink_metadata(file) {
            Ok(m) => m.blocks() * BLOCK,
            Err(_) => known.div_ceil(cluster) * cluster,
        }
    }
}

/// WORKER. `None` when cancelled. Links are not followed, like in `dir_size`.
fn total_allocated(paths: &[PathBuf], cancel: &CancelToken) -> Option<u64> {
    let mut sum = 0u64;
    let cluster = paths.first().map_or(4096, |p| disk::cluster(p));
    let mut dirs = Vec::new();
    for p in paths {
        match fx_fs::list::stat(p) {
            Ok(e) if e.is_link() => {}
            Ok(e) if e.is_dir() => dirs.push(p.clone()),
            Ok(e) => sum += disk::allocated(p, e.size, cluster),
            Err(_) => {}
        }
    }
    while let Some(dir) = dirs.pop() {
        if cancel.is_cancelled() {
            return None;
        }
        // What cannot be read is reported as "incomplete" by the other total.
        let _ = fx_fs::list::list_dir(&dir, cancel, &mut |batch| {
            sum += batch
                .par_iter()
                .filter(|e| !e.is_dir() && !e.is_link())
                .map(|e| disk::allocated(&e.path(&dir), e.size, cluster))
                .sum::<u64>();
            let sub = batch.iter().filter(|e| e.is_dir() && !e.is_link());
            dirs.extend(sub.map(|e| e.path(&dir)));
        });
    }
    (!cancel.is_cancelled()).then_some(sum)
}

impl Properties {
    pub fn new(app: &App, paths: Vec<PathBuf>) -> Option<Self> {
        let first = paths.first()?.clone();
        let single = paths.len() == 1;
        let drives = &app.chrome.places.drives;
        let drive = drives
            .iter()
            .find(|d| single && fx_core::location::same_path(&d.root, &first))
            .cloned();
        let is_it = |e: &&Entry| e.recycle.as_ref().is_some_and(|r| r.physical == first);
        let recycled = app
            .pane()
            .entries
            .iter()
            .find(is_it)
            .filter(|_| single)
            .cloned();
        let name = match (&drive, &recycled) {
            (Some(d), _) => d.name.clone(),
            (_, Some(e)) => e.name.to_string(),
            _ if single => super::sidebar::folder_label(&first),
            _ => trn(paths.len() as u64, "{n} item", "{n} items", &[]),
        };
        let in_bin = recycled.is_some() || *app.pane().location() == Location::RecycleBin;
        let exact_name = first.file_name().is_some_and(|n| n.to_str().is_some());
        let (ctx, p1, p2, p3) = (&app.ctx, paths.clone(), paths.clone(), paths.clone());
        // Adding up a whole drive would take minutes; the file system knows the answer.
        let measure = drive.is_none();
        Some(Self {
            can_rename: single && drive.is_none() && !in_bin && exact_name,
            old_name: name.clone(),
            name,
            recycled,
            facts: None,
            facts_job: Some(Job::spawn(ctx, "properties", move |_| read_facts(&p1))),
            size: None,
            size_job: measure
                .then(|| Job::spawn(ctx, "properties-size", move |c| total_size(&p2, c))),
            allocated: None,
            allocated_job: measure
                .then(|| Job::spawn(ctx, "properties-disk", move |c| total_allocated(&p3, c))),
            attributes: [
                (tr("Read-only"), ATTR_READONLY),
                (tr("Hidden"), ATTR_HIDDEN),
            ]
            .map(|(label, bit)| Attribute {
                label,
                bit,
                was: Attr::Off,
                now: Attr::Off,
            }),
            drive,
            paths,
            elsewhere: false,
        })
    }

    fn pump(&mut self) {
        if let Some(f) = take(&mut self.facts_job) {
            for a in &mut self.attributes {
                a.was = Attr::of(&f.entries, a.bit);
                a.now = a.was;
            }
            self.facts = Some(f);
        }
        if let Some(s) = take(&mut self.size_job) {
            self.size = Some(s);
        }
        if let Some(s) = take(&mut self.allocated_job) {
            self.allocated = Some(s);
        }
    }

    fn entry(&self) -> Option<&Entry> {
        match (&self.recycled, &self.facts) {
            (Some(e), _) => Some(e),
            (_, Some(f)) if self.paths.len() == 1 => f.entries.first(),
            _ => None,
        }
    }

    fn type_text(&self) -> String {
        if let Some(d) = &self.drive {
            return format!("{}, {}", drive_name(d.kind), d.file_system);
        }
        let entries = match (&self.recycled, &self.facts) {
            (Some(e), _) => std::slice::from_ref(e),
            (_, Some(f)) => &f.entries,
            _ => return "...".into(),
        };
        let mut types = entries.iter().map(|e| (e.ext().to_lowercase(), e.is_dir()));
        let Some(first) = types.next() else {
            return tr("Unknown").into();
        };
        if types.all(|t| t == first) {
            kinds::name(&first.0, first.1)
        } else {
            tr("Different kinds").into()
        }
    }

    fn location_text(&self) -> String {
        if let Some(r) = self.recycled.as_ref().and_then(|e| e.recycle.as_ref()) {
            return trf(
                "{folder} (deleted)",
                &[("folder", &r.original_dir.display())],
            );
        }
        match self.paths.first().and_then(|p| p.parent()) {
            Some(dir) if self.paths.iter().all(|p| p.parent() == Some(dir)) => {
                dir.display().to_string()
            }
            Some(_) => tr("Different folders").into(),
            None => tr("This PC").into(),
        }
    }

    /// The folder all items are in, if it can be visited.
    fn folder(&self) -> Option<&Path> {
        let dir = self.paths.first()?.parent()?;
        let same = self.paths.iter().all(|p| p.parent() == Some(dir));
        (same && self.recycled.is_none()).then_some(dir)
    }

    /// Always the same rows for the same selection, so that nothing moves while the values arrive.
    fn rows(&self) -> Vec<(&'static str, String)> {
        let mut rows = vec![
            (tr("Kind"), self.type_text()),
            (tr("Location"), self.location_text()),
        ];
        if let Some(d) = &self.drive {
            rows.push((tr("Used"), bytes(d.total.saturating_sub(d.free))));
            rows.push((tr("Free"), bytes(d.free)));
            rows.push((tr("Capacity"), bytes(d.total)));
            return rows;
        }
        let wait = |running: bool| {
            if running {
                tr("Calculating...")
            } else {
                tr("Unknown")
            }
            .to_owned()
        };
        let measuring = self.size_job.is_some();
        let size = self.size.flatten();
        rows.push((
            tr("Size"),
            match size {
                Some(s) if s.inaccessible > 0 => {
                    trf("{size}, incomplete", &[("size", &bytes(s.bytes))])
                }
                Some(s) => bytes(s.bytes),
                None => wait(measuring),
            },
        ));
        let allocated = self.allocated.flatten();
        rows.push((
            tr("Size on disk"),
            allocated.map_or_else(|| wait(self.allocated_job.is_some()), bytes),
        ));
        let contains = match (size, self.entry()) {
            (None, _) => wait(measuring),
            (Some(_), Some(e)) if !e.is_dir() => "-".into(),
            (Some(s), one) => {
                // Selected folders themselves are not part of the total of their contents.
                let entries = self.facts.iter().flat_map(|f| &f.entries);
                let own = entries.filter(|e| one.is_none() && e.is_dir()).count() as u64;
                files_and_folders(s.files, s.dirs + own)
            }
        };
        rows.push((tr("Contains"), contains));
        if self.paths.len() == 1 {
            let time = |of: fn(&Entry) -> u64| {
                self.entry()
                    .map_or_else(|| "...".into(), |e| format_time(of(e)))
            };
            rows.push((tr("Created"), time(|e| e.created)));
            rows.push((tr("Modified"), time(|e| e.modified)));
        }
        rows
    }

    fn renamed(&self) -> bool {
        self.can_rename && self.name != self.old_name
    }

    fn problem(&self) -> Option<String> {
        if self.renamed() {
            return validate_name(&self.name).err().map(|e| e.to_string());
        }
        let error = self.facts.as_ref()?.error.as_ref()?;
        Some(tr_msg(error).into_owned())
    }

    /// Returns true when the dialog is done.
    pub fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> bool {
        self.pump();
        // Before the name field sees it: that would drop the focus, also when the name is refused.
        let enter = !self.elsewhere && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        title(ui, t, Icon::Info, t.accent_text, tr("Properties"));
        self.name_field(ui, app);
        // A line for problems that is always there.
        let problem = self.problem();
        let line = egui::RichText::new(problem.as_deref().unwrap_or(" ")).color(t.danger);
        ui.add(egui::Label::new(line).truncate());

        let rows = self.rows();
        let room = (ui.ctx().content_rect().height() - 340.0).max(60.0);
        let left = egui::ScrollArea::vertical()
            .id_salt("facts")
            .max_height(room)
            .min_scrolled_height(room)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let folder = self.folder();
                for (label, value) in &rows {
                    match &folder {
                        Some(dir) if *label == tr("Location") => {
                            copyable(ui, t, label, value, &dir.display().to_string())
                        }
                        _ => fact(ui, t, label, value),
                    }
                }
                if let Some(used) = self.drive.as_ref().and_then(used_share) {
                    let size = vec2(ui.available_width(), 10.0);
                    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                    let bar = Rect::from_center_size(rect.center(), vec2(rect.width(), 6.0));
                    widgets::usage_bar(ui, t, bar, used, false);
                }
                self.target_row(ui, app, t)
            })
            .inner;
        self.attribute_boxes(ui, t);

        let changed = self.renamed() || self.attributes.iter().any(|a| a.now != a.was);
        let ok = problem.is_none() || !changed;
        let (apply, cancel, windows) = buttons(ui, |ui| {
            let cancel = plain_button(ui, tr("Cancel"), true);
            let apply = primary_button(ui, t, tr("OK"), ok);
            // Security, sharing, previous versions... stay the business of the system.
            let native = cfg!(windows)
                .then(|| plain_button(ui, tr("Windows properties..."), self.recycled.is_none()));
            (apply, cancel, native)
        });
        if fresh {
            apply.request_focus();
        }
        if windows.as_ref().is_some_and(egui::Response::clicked) {
            let paths = self.paths.clone();
            app.chrome.fire(ui.ctx(), "windows-properties", move || {
                fx_shell::launch::properties(&paths)
            });
            return true;
        }
        self.elsewhere = cancel.has_focus() || windows.is_some_and(|w| w.has_focus());
        if ok && (apply.clicked() || enter) {
            if changed {
                self.apply(ui.ctx(), app);
            }
            return true;
        }
        cancel.clicked() || left
    }

    fn name_field(&mut self, ui: &mut Ui, app: &mut App) {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(40.0), Sense::hover());
            if let [path] = self.paths.as_slice() {
                let key = fx_shell::images::ImageKey::Item {
                    path: path.clone(),
                    px: widgets::px(ui, 40.0),
                };
                let ours = self.picture(app, path);
                widgets::file_image(ui, &mut app.images, rect, &key, ours);
            }
            let field = TextEdit::singleline(&mut self.name)
                .id_salt("name")
                .desired_width(f32::INFINITY);
            let resp = ui.add_enabled(self.can_rename, field);
            let enabled = self.can_rename;
            resp.widget_info(|| egui::WidgetInfo::labeled(Role::TextInput, enabled, tr("Name")));
        });
    }

    /// Known folders and drives have pictures of their own; a folder may have a dot in its name.
    fn picture(&self, app: &App, path: &Path) -> Pic {
        match self.entry() {
            Some(e) if !e.is_dir() => kinds::picture(e.ext()),
            _ => super::tabs::folder_pic(app, path),
        }
    }

    /// Returns true when the user went to the target of the shortcut.
    fn target_row(&self, ui: &mut Ui, app: &mut App, t: &Theme) -> bool {
        if self.paths.len() != 1 || !is_shortcut(&self.paths[0]) {
            return false;
        }
        let target = self.facts.as_ref().and_then(|f| f.target.clone());
        ui.horizontal(|ui| {
            let text = match (&target, &self.facts) {
                (Some(p), _) => p.display().to_string(),
                (None, Some(_)) => tr("Not found").into(),
                (None, None) => "...".into(),
            };
            let go = IconButton::new(Icon::Go, tr("Show target"))
                .enabled(target.is_some())
                .size(22.0)
                .show(ui, t);
            fact(ui, t, tr("Target"), &text);
            let followed = target.filter(|_| go.clicked());
            app.actions.extend(followed.clone().map(Action::Reveal));
            followed.is_some()
        })
        .inner
    }

    fn attribute_boxes(&mut self, ui: &mut Ui, t: &Theme) {
        ui.add_space(6.0);
        let known = self.facts.as_ref().is_some_and(|f| !f.entries.is_empty());
        let enabled = known && self.recycled.is_none() && self.drive.is_none();
        ui.horizontal(|ui| {
            for a in &mut self.attributes {
                let mut on = a.now == Attr::On;
                let mixed = a.now == Attr::Mixed;
                ui.add_enabled_ui(enabled, |ui| {
                    if widgets::check_mixed(ui, t, &mut on, mixed, a.label).changed() {
                        a.now = if on { Attr::On } else { Attr::Off };
                    }
                });
            }
        });
    }

    /// Attributes first (they need the old name), then the name.
    fn apply(&mut self, ctx: &egui::Context, app: &mut App) {
        let rename = self.renamed().then(|| Action::RunOp {
            label: trf("Rename {name}", &[("name", &self.old_name)]),
            request: OpRequest::Rename {
                renames: vec![(self.paths[0].clone(), self.name.clone())],
            },
        });
        let mask = |to: Attr| {
            let changed = self.attributes.iter().filter(|a| a.now != a.was);
            changed.filter(|a| a.now == to).fold(0, |m, a| m | a.bit)
        };
        let (set, clear) = (mask(Attr::On), mask(Attr::Off));
        if set | clear == 0 {
            app.actions.extend(rename);
            return;
        }
        let paths = std::mem::take(&mut self.paths);
        app.undo.barrier(match paths.as_slice() {
            [_] => trf("Change attributes of {name}", &[("name", &self.old_name)]),
            many => trn(
                many.len() as u64,
                "Change attributes of {n} item",
                "Change attributes of {n} items",
                &[],
            ),
        });
        let job = Job::spawn(ctx, "attributes", move |_| {
            let change = |p: &PathBuf| fx_shell::launch::set_attributes(p, set, clear).err();
            let errors: Vec<String> = paths.iter().filter_map(change).collect();
            match errors.as_slice() {
                [] => Ok(()),
                [one] => Err(one.clone()),
                [first, ..] => Err(trn(
                    errors.len() as u64,
                    "Attributes of {n} item could not be changed: {error}",
                    "Attributes of {n} items could not be changed: {error}",
                    &[("error", &tr_msg(first))],
                )),
            }
        });
        app.chrome.calls.push(Call {
            job,
            success: None,
            then: rename,
        });
    }
}

/// "1.23 MB (1,289,748 bytes)"
pub fn bytes(n: u64) -> String {
    trn(
        n,
        "{size} ({n} byte)",
        "{size} ({n} bytes)",
        &[("size", &format::size(n))],
    )
}

/// "12 files, 1 folder"
pub fn files_and_folders(files: u64, folders: u64) -> String {
    let files = trn(files, "{n} file", "{n} files", &[]);
    let folders = trn(folders, "{n} folder", "{n} folders", &[]);
    format!("{files}, {folders}")
}

fn drive_name(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::Fixed => tr("Fixed drive"),
        DriveKind::Removable => tr("Removable drive"),
        DriveKind::Network => tr("Network drive"),
        DriveKind::Optical => tr("Optical drive"),
        DriveKind::RamDisk => tr("RAM disk"),
        DriveKind::Unknown => tr("Drive"),
    }
}

/// The same with a button that copies the value.
fn copyable(ui: &mut Ui, t: &Theme, label: &str, value: &str, text: &str) {
    const BUTTON: f32 = 22.0;
    let room = vec2(ui.available_width(), BUTTON);
    ui.allocate_ui_with_layout(room, Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let copy = IconButton::new(Icon::Copy, tr("Copy path")).size(BUTTON);
        if copy.show(ui, t).clicked() {
            ui.ctx().copy_text(text.to_owned());
        }
        fact(ui, t, label, value);
    });
}

/// One line, whatever the length of the value; the tooltip has all of it.
fn fact(ui: &mut Ui, t: &Theme, label: &str, value: &str) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let split = 116.0;
    let font = widgets::body(ui);
    widgets::line(
        ui,
        rect.left_center(),
        label,
        font.clone(),
        t.text_dim,
        split - 6.0,
    );
    let at = rect.left_center() + vec2(split, 0.0);
    widgets::line(ui, at, value, font, t.text, rect.width() - split);
    widgets::describe(&resp, Role::Label, &format!("{label}: {value}"));
    resp.on_hover_text(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a"), vec![1u8; 10_000]).unwrap();
        std::fs::write(dir.path().join("sub/b"), vec![1u8; 5000]).unwrap();
        let paths = [dir.path().to_path_buf()];
        let cancel = CancelToken::new();
        let size = total_size(&paths, &cancel).unwrap();
        assert_eq!((size.bytes, size.files, size.dirs), (15_000, 2, 1));
        let cluster = disk::cluster(dir.path());
        let whole = |n: u64| n.div_ceil(cluster) * cluster;
        assert_eq!(
            total_allocated(&paths, &cancel),
            Some(whole(10_000) + whole(5000))
        );
        cancel.cancel();
        assert_eq!(total_allocated(&paths, &cancel), None);
    }

    #[test]
    fn attributes_of_several_items() {
        let e = |attrs| Entry::new("x".as_ref(), attrs, 0, 0, 0);
        assert_eq!(Attr::of(&[e(0), e(0)], ATTR_HIDDEN), Attr::Off);
        assert_eq!(Attr::of(&[e(2), e(2)], ATTR_HIDDEN), Attr::On);
        assert_eq!(Attr::of(&[e(2), e(0)], ATTR_HIDDEN), Attr::Mixed);
    }
}
