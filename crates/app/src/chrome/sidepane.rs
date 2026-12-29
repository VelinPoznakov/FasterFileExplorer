//! Preview and details pane on the right.
use super::fonts::medium;
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{self, IconButton};
use super::worker::{Job, Poll};
use crate::Action;
use crate::kinds;
use crate::panes;
use crate::pictures::Pic;
use crate::state::App;
use eframe::egui::{self, Rect, Sense, Ui, pos2, vec2};
use fx_core::entry::{
    ATTR_ARCHIVE, ATTR_COMPRESSED, ATTR_ENCRYPTED, ATTR_HIDDEN, ATTR_READONLY, ATTR_REPARSE_POINT,
    ATTR_SYSTEM,
};
use fx_core::i18n::{tr, tr_msg, trc, trf, trn};
use fx_core::settings::SidePane;
use fx_core::{Entry, FileKind, Location, format};
use fx_fs::size::DirSize;
use fx_shell::images::ImageKey;
use fx_shell::system::format_time;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_TEXT: usize = 256 * 1024;
/// Very long lines are cut: laying them out would stall the UI and nobody reads them here.
const MAX_LINE: usize = 1000;
const MAX_ZIP_ITEMS: usize = 500;
/// The selection must rest this long before anything is read, so holding an arrow key stays smooth.
const SETTLE: Duration = Duration::from_millis(120);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Subject {
    path: PathBuf,
    modified: u64,
    size: u64,
}

struct FolderInfo {
    folders: u64,
    files: u64,
}

enum Loaded {
    Text {
        lines: Vec<String>,
        truncated: bool,
        encoding: &'static str,
    },
    Zip {
        items: Vec<(String, bool, u64)>,
        more: usize,
    },
    Failed(String),
    /// Nothing to show beyond the icon.
    Plain,
}

#[derive(Default)]
pub struct SideState {
    subject: Option<Subject>,
    since: Option<Instant>,
    started: bool,
    content: Option<Loaded>,
    content_job: Option<Job<Loaded>>,
    folder: Option<Result<FolderInfo, String>>,
    folder_job: Option<Job<Result<FolderInfo, String>>>,
    size: Option<DirSize>,
    size_job: Option<Job<Option<DirSize>>>,
}

fn poll<T: Send + 'static>(slot: &mut Option<Job<T>>, into: &mut Option<T>) {
    match slot.as_ref().map(Job::poll) {
        Some(Poll::Ready(v)) => {
            *into = Some(v);
            *slot = None;
        }
        Some(Poll::Lost) => *slot = None,
        _ => {}
    }
}

impl SideState {
    /// Forget everything about the previous item; its jobs are cancelled by being dropped.
    fn set_subject(&mut self, subject: Option<Subject>) {
        if self.subject != subject {
            *self = Self {
                subject,
                since: Some(Instant::now()),
                ..Self::default()
            };
        }
    }

    fn pump(&mut self) {
        poll(&mut self.content_job, &mut self.content);
        poll(&mut self.folder_job, &mut self.folder);
        let mut size = None;
        poll(&mut self.size_job, &mut size);
        if let Some(size) = size {
            self.size = size;
        }
    }

    /// Start reading once the selection has settled.
    fn start(&mut self, ctx: &egui::Context, entry: &Entry, preview: bool) {
        if self.started {
            return;
        }
        let (Some(subject), Some(since)) = (&self.subject, self.since) else {
            return;
        };
        let waited = since.elapsed();
        if waited < SETTLE {
            ctx.request_repaint_after(SETTLE - waited);
            return;
        }
        self.started = true;
        let path = subject.path.clone();
        // Contents that are only in the cloud would be downloaded by reading them.
        if entry.is_cloud_only() {
            return;
        }
        if entry.is_dir() {
            if entry.is_link() {
                return;
            }
            let dir = path.clone();
            self.folder_job = Some(Job::spawn(ctx, "folder-info", move |_| {
                let list = fx_fs::list::read_all(&dir).map_err(|e| e.to_string())?;
                let folders = list.iter().filter(|e| e.is_dir()).count() as u64;
                Ok(FolderInfo {
                    folders,
                    files: list.len() as u64 - folders,
                })
            }));
            self.size_job = Some(Job::spawn(ctx, "folder-size", move |cancel| {
                fx_fs::size::dir_size(&path, cancel)
            }));
        } else if preview {
            let ext = entry.ext().to_lowercase();
            let name_only = ext.is_empty();
            if ext == "zip" {
                self.content_job = Some(Job::spawn(ctx, "zip-preview", move |_| read_zip(&path)));
            } else if FileKind::is_texty(&ext) || (name_only && subject.size < 1 << 20) {
                self.content_job = Some(Job::spawn(ctx, "text-preview", move |_| read_text(&path)));
            }
        }
    }
}

/// WORKER.
fn read_text(path: &Path) -> Loaded {
    match fx_fs::preview::load_text(path, MAX_TEXT) {
        Ok(Some(p)) => {
            let cut = |l: &str| match l.char_indices().nth(MAX_LINE) {
                Some((i, _)) => format!("{}…", &l[..i]),
                None => l.replace('\t', "    "),
            };
            Loaded::Text {
                lines: p.text.lines().map(cut).collect(),
                truncated: p.truncated,
                encoding: p.encoding,
            }
        }
        Ok(None) => Loaded::Plain,
        Err(e) => Loaded::Failed(e.to_string()),
    }
}

/// WORKER.
fn read_zip(path: &Path) -> Loaded {
    match fx_fs::archive::list(path, "") {
        Ok(mut list) => {
            list.sort_by(|a, b| {
                b.is_dir()
                    .cmp(&a.is_dir())
                    .then_with(|| fx_core::view::natural_cmp(&a.name, &b.name))
            });
            let more = list.len().saturating_sub(MAX_ZIP_ITEMS);
            list.truncate(MAX_ZIP_ITEMS);
            Loaded::Zip {
                items: list
                    .into_iter()
                    .map(|e| (e.name.to_string(), e.is_dir(), e.size))
                    .collect(),
                more,
            }
        }
        Err(e) => Loaded::Failed(e.to_string()),
    }
}

pub fn show(ui: &mut Ui, app: &mut App) {
    let which = app.settings.side_pane;
    let window = ui.available_width();
    // Leave a usable file list in narrow windows.
    if which == SidePane::None || window < 520.0 || super::is_start_page(app) {
        app.chrome.side.set_subject(None);
        return;
    }
    let t = app.chrome.theme;
    let frame = egui::Frame::new()
        .fill(t.bg)
        .inner_margin(egui::Margin::symmetric(14, 10));
    egui::Panel::right("chrome-side-pane")
        .resizable(true)
        .default_size(300.0)
        .size_range(200.0..=(window * 0.6).clamp(210.0, 1200.0))
        .frame(frame)
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.horizontal(|ui| {
                for (label, pane) in [
                    (tr("Preview"), SidePane::Preview),
                    (tr("Details"), SidePane::Details),
                ] {
                    if ui.selectable_label(which == pane, label).clicked() {
                        app.push(Action::SetSidePane(pane));
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if IconButton::new(Icon::Close, tr("Close pane"))
                        .shortcut("Alt+P")
                        .size(22.0)
                        .show(ui, &t)
                        .clicked()
                    {
                        app.push(Action::SetSidePane(SidePane::None));
                    }
                });
            });
            ui.separator();
            contents(ui, app, &t, which);
        });
}

fn contents(ui: &mut Ui, app: &mut App, t: &Theme, which: SidePane) {
    let pane = app.pane();
    let count = pane.selection.len();
    if count > 1 {
        app.chrome.side.set_subject(None);
        return several(ui, app, t);
    }
    // Items inside an archive have no path on disk.
    let in_archive = matches!(pane.location(), Location::Archive { .. });
    let single = pane
        .single_selected()
        .and_then(|(i, e)| Some((e.clone(), pane.path_of(i)?)));
    let Some((entry, path)) = single else {
        app.chrome.side.set_subject(None);
        return nothing(ui, app, t);
    };
    if in_archive {
        app.chrome.side.set_subject(None);
        return header(ui, app, t, &entry, None);
    }
    let subject = Subject {
        path: path.clone(),
        modified: entry.modified,
        size: entry.size,
    };
    app.chrome.side.set_subject(Some(subject));
    app.chrome.side.pump();
    let ctx = ui.ctx().clone();
    app.chrome
        .side
        .start(&ctx, &entry, which == SidePane::Preview);
    if which == SidePane::Preview {
        preview(ui, app, t, &entry, &path)
    } else {
        details(ui, app, t, &entry, &path)
    }
}

fn nothing(ui: &mut Ui, app: &App, t: &Theme) {
    ui.add_space(24.0);
    ui.vertical_centered(|ui| {
        ui.label(egui::RichText::new(app.pane().location().title()).font(medium(15.0)));
        let n = app.pane().view.order.len();
        widgets::dim(ui, t, trn(n as u64, "{n} item", "{n} items", &[]));
        ui.add_space(8.0);
        widgets::dim(ui, t, tr("Select a file to see more about it."));
    });
}

fn several(ui: &mut Ui, app: &App, t: &Theme) {
    let pane = app.pane();
    let (mut folders, mut files) = (0usize, 0usize);
    for e in pane
        .selection
        .iter()
        .filter_map(|i| pane.entries.get(i as usize))
    {
        if e.is_dir() { folders += 1 } else { files += 1 }
    }
    ui.add_space(12.0);
    ui.label(
        egui::RichText::new(trn(
            (folders + files) as u64,
            "{n} item selected",
            "{n} items selected",
            &[],
        ))
        .font(medium(15.0)),
    );
    ui.add_space(6.0);
    let size = format::size(pane.selected_bytes);
    let mut rows = vec![(tr("Files"), format::count(files as u64))];
    if folders > 0 {
        rows.push((tr("Folders"), format::count(folders as u64)));
    }
    rows.push((tr("Size of files"), size));
    table(ui, t, &rows);
}

/// Our picture for an item; `None` as path = inside an archive.
fn picture_of(app: &App, entry: &Entry, path: Option<&Path>) -> Pic {
    match path {
        _ if !entry.is_dir() => kinds::picture(entry.ext()),
        Some(p) => super::tabs::folder_pic(app, p),
        None => Pic::Folder,
    }
}

fn kind_text(entry: &Entry) -> String {
    kinds::name(entry.ext(), entry.is_dir())
}

/// Big icon, name and type.
fn header(ui: &mut Ui, app: &mut App, t: &Theme, entry: &Entry, path: Option<&Path>) {
    ui.add_space(12.0);
    let side = 96.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), side), Sense::hover());
    let rect = Rect::from_center_size(rect.center(), egui::Vec2::splat(side));
    let ours = picture_of(app, entry, path);
    match path.filter(|_| !entry.is_dir() && kinds::has_own_icon(entry.ext())) {
        Some(path) => {
            let key = ImageKey::Item {
                path: path.to_path_buf(),
                px: widgets::px(ui, side),
            };
            widgets::file_image(ui, &mut app.images, rect, &key, ours);
        }
        None => widgets::picture(ui, &mut app.images, rect, ours),
    }
    ui.add_space(6.0);
    name_block(ui, t, entry);
}

fn name_block(ui: &mut Ui, t: &Theme, entry: &Entry) {
    ui.vertical_centered(|ui| {
        ui.add(
            egui::Label::new(egui::RichText::new(&*entry.name).font(medium(14.0)))
                .wrap()
                .selectable(true),
        );
        widgets::dim(ui, t, kind_text(entry));
    });
    ui.add_space(6.0);
}

fn preview(ui: &mut Ui, app: &mut App, t: &Theme, entry: &Entry, path: &Path) {
    let state = std::mem::take(&mut app.chrome.side);
    match &state.content {
        Some(Loaded::Text {
            lines,
            truncated,
            encoding,
        }) => text(ui, t, entry, lines, *truncated, encoding),
        Some(Loaded::Zip { items, more }) => zip(ui, app, t, entry, items, *more),
        Some(Loaded::Failed(e)) => {
            header(ui, app, t, entry, Some(path));
            widgets::dim(ui, t, trf("No preview: {error}", &[("error", &tr_msg(e))]));
        }
        Some(Loaded::Plain) => summary(ui, app, t, entry, path, &state),
        None if state.content_job.is_some() => {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| widgets::spinner(ui, t));
        }
        // Not settled yet: showing the summary now would make it flash by before the picture.
        None if !state.started && !entry.is_dir() => {}
        None => {
            if entry.is_dir() || !picture(ui, app, t, entry, path) {
                summary(ui, app, t, entry, path, &state);
            }
        }
    }
    app.chrome.side = state;
}

/// Thumbnail in the width of the pane. Returns false when the shell has none.
fn picture(ui: &mut Ui, app: &mut App, t: &Theme, entry: &Entry, path: &Path) -> bool {
    let width = ui.available_width();
    // A few fixed sizes, so that resizing the pane does not decode the picture again and again.
    let wanted = widgets::px(ui, width);
    let px = [256, 512, 1024]
        .into_iter()
        .find(|&p| p >= wanted)
        .unwrap_or(1024);
    let key = ImageKey::Thumb {
        path: path.to_path_buf(),
        px,
        stamp: entry.modified,
        cached_only: entry.is_cloud_only(),
    };
    let height = (ui.available_height() - 150.0).clamp(80.0, 900.0);
    match app.images.get(&key) {
        None => {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| widgets::spinner(ui, t));
            true
        }
        Some(None) => false,
        Some(Some(tex)) => {
            let size = tex.resolution_vec2();
            let scale = (width / size.x).min(height / size.y).min(1.0);
            let (rect, _) = ui.allocate_exact_size(vec2(width, size.y * scale), Sense::hover());
            let shown = app.images.fade_in(&key, ui.ctx());
            panes::thumbnail(ui.painter(), &tex, rect, shown, t);
            ui.add_space(8.0);
            name_block(ui, t, entry);
            table(ui, t, &basic_rows(entry));
            true
        }
    }
}

fn text(ui: &mut Ui, t: &Theme, entry: &Entry, lines: &[String], truncated: bool, encoding: &str) {
    ui.add(egui::Label::new(egui::RichText::new(&*entry.name).font(medium(13.0))).truncate());
    let count = lines.len() as u64;
    let args: [(&str, &dyn std::fmt::Display); 1] = [("encoding", &encoding)];
    let info = if truncated {
        trn(
            count,
            "{n} line, {encoding}, first part only",
            "{n} lines, {encoding}, first part only",
            &args,
        )
    } else {
        trn(
            count,
            "{n} line, {encoding}",
            "{n} lines, {encoding}",
            &args,
        )
    };
    widgets::dim(ui, t, info);
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let row = ui.text_style_height(&egui::TextStyle::Monospace) + 2.0;
    let digits = lines.len().max(1).ilog10() as usize + 1;
    let gutter = widgets::text_width(ui, &"0".repeat(digits), font.clone()) + 12.0;
    egui::Frame::new()
        .fill(t.field)
        .corner_radius(t.radius())
        .inner_margin(6)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::both()
                .id_salt("text-preview")
                .auto_shrink([false, false])
                .show_rows(ui, row, lines.len(), |ui, range| {
                    for n in range {
                        let galley =
                            ui.painter()
                                .layout_no_wrap(lines[n].clone(), font.clone(), t.text);
                        let (rect, _) = ui.allocate_exact_size(
                            vec2(gutter + galley.size().x, row),
                            Sense::hover(),
                        );
                        let number = pos2(rect.left() + gutter - 10.0, rect.center().y);
                        ui.painter().text(
                            number,
                            egui::Align2::RIGHT_CENTER,
                            n + 1,
                            font.clone(),
                            t.text_dim,
                        );
                        ui.painter()
                            .galley(pos2(rect.left() + gutter, rect.top()), galley, t.text);
                    }
                });
        });
}

fn zip(
    ui: &mut Ui,
    app: &mut App,
    t: &Theme,
    entry: &Entry,
    items: &[(String, bool, u64)],
    more: usize,
) {
    ui.add(egui::Label::new(egui::RichText::new(&*entry.name).font(medium(13.0))).truncate());
    let total = items.len() + more;
    widgets::dim(
        ui,
        t,
        format!(
            "{}, {}",
            trn(total as u64, "{n} item", "{n} items", &[]),
            format::size(entry.size)
        ),
    );
    let row = t.row_height;
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::vertical()
        .id_salt("zip-preview")
        .auto_shrink([false, false])
        .show_rows(ui, row, items.len() + usize::from(more > 0), |ui, range| {
            for n in range {
                let (rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), row), Sense::hover());
                let Some((name, dir, size)) = items.get(n) else {
                    widgets::line(
                        ui,
                        rect.left_center(),
                        &trf("and {n} more", &[("n", &format::count(more as u64))]),
                        widgets::small(ui),
                        t.text_dim,
                        rect.width(),
                    );
                    continue;
                };
                let icon = Rect::from_center_size(
                    pos2(rect.left() + 9.0, rect.center().y),
                    egui::Vec2::splat(18.0),
                );
                let ext = Path::new(name).extension().unwrap_or_default();
                let pic = match dir {
                    true => Pic::Folder,
                    false => kinds::picture(&ext.to_string_lossy()),
                };
                widgets::picture(ui, &mut app.images, icon, pic);
                widgets::line(
                    ui,
                    pos2(rect.left() + 26.0, rect.center().y),
                    name,
                    widgets::body(ui),
                    t.text,
                    rect.width() - 100.0,
                );
                if !dir {
                    ui.painter().text(
                        rect.right_center() - vec2(8.0, 0.0),
                        egui::Align2::RIGHT_CENTER,
                        format::size(*size),
                        widgets::small(ui),
                        t.text_dim,
                    );
                }
            }
        });
}

fn basic_rows(entry: &Entry) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    if !entry.is_dir() {
        rows.push((tr("Size"), super::properties::bytes(entry.size)));
    }
    for (label, time) in [
        (tr("Modified"), entry.modified),
        (tr("Created"), entry.created),
    ] {
        if time != 0 {
            rows.push((label, format_time(time)));
        }
    }
    if let Some(r) = &entry.recycle {
        rows.push((tr("Deleted"), format_time(r.deleted)));
        rows.push((
            tr("Original location"),
            r.original_dir.display().to_string(),
        ));
    }
    rows
}

/// Always the same rows for a folder, so that nothing below them moves when the numbers arrive.
fn folder_rows(entry: &Entry, state: &SideState) -> Vec<(&'static str, String)> {
    if !entry.is_dir() || entry.is_link() || entry.is_cloud_only() {
        return Vec::new();
    }
    let unknown = |running: bool| {
        if running || !state.started {
            tr("Calculating...")
        } else {
            tr("Unknown")
        }
        .to_owned()
    };
    let contains = match &state.folder {
        Some(Ok(info)) => super::properties::files_and_folders(info.files, info.folders),
        Some(Err(e)) => tr_msg(e).into_owned(),
        None => unknown(state.folder_job.is_some()),
    };
    let size = match &state.size {
        Some(s) => {
            let args: [(&str, &dyn std::fmt::Display); 1] = [("size", &format::size(s.bytes))];
            if s.inaccessible > 0 {
                trn(
                    s.files,
                    "{size} in {n} file (incomplete)",
                    "{size} in {n} files (incomplete)",
                    &args,
                )
            } else {
                trn(s.files, "{size} in {n} file", "{size} in {n} files", &args)
            }
        }
        None => unknown(state.size_job.is_some()),
    };
    vec![(tr("Contains"), contains), (tr("Total size"), size)]
}

fn summary(ui: &mut Ui, app: &mut App, t: &Theme, entry: &Entry, path: &Path, state: &SideState) {
    header(ui, app, t, entry, Some(path));
    let mut rows = folder_rows(entry, state);
    rows.extend(basic_rows(entry));
    if entry.is_cloud_only() {
        rows.push((tr("Availability"), tr("Only in the cloud").into()));
    }
    table(ui, t, &rows);
}

fn attributes(entry: &Entry) -> String {
    let names = [
        (ATTR_READONLY, tr("Read-only")),
        (ATTR_HIDDEN, tr("Hidden")),
        (ATTR_SYSTEM, trc("System", "attribute")),
        (ATTR_ARCHIVE, tr("Archive")),
        (ATTR_COMPRESSED, tr("Compressed")),
        (ATTR_ENCRYPTED, tr("Encrypted")),
        (ATTR_REPARSE_POINT, tr("Link")),
    ];
    let set: Vec<&str> = names
        .iter()
        .filter(|(bit, _)| entry.attrs & bit != 0)
        .map(|(_, n)| *n)
        .collect();
    if set.is_empty() {
        tr("None").into()
    } else {
        set.join(", ")
    }
}

fn details(ui: &mut Ui, app: &mut App, t: &Theme, entry: &Entry, path: &Path) {
    egui::ScrollArea::vertical()
        .id_salt("details-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            header(ui, app, t, entry, Some(path));
            // Buttons come before everything that is still being calculated: they never move.
            ui.horizontal(|ui| {
                widgets::dim(ui, t, tr("Path"));
                if IconButton::new(Icon::Copy, tr("Copy path"))
                    .size(22.0)
                    .show(ui, t)
                    .clicked()
                {
                    ui.ctx().copy_text(path.display().to_string());
                    app.push(Action::Toast {
                        text: tr("Path copied").into(),
                        error: false,
                    });
                }
            });
            ui.add(
                egui::Label::new(path.display().to_string())
                    .wrap()
                    .selectable(true),
            );
            ui.add_space(6.0);
            if widgets::plain_button(ui, tr("Properties"), true).clicked() {
                app.push(Action::Properties);
            }
            ui.add_space(8.0);
            let mut rows = vec![(tr("Kind"), kind_text(entry))];
            rows.extend(basic_rows(entry));
            rows.push((tr("Attributes"), attributes(entry)));
            if entry.is_cloud_only() {
                rows.push((tr("Availability"), tr("Only in the cloud").into()));
            }
            rows.extend(folder_rows(entry, &app.chrome.side));
            table(ui, t, &rows);
        });
}

/// Caption above value: stays readable in a narrow pane.
fn table(ui: &mut Ui, t: &Theme, rows: &[(&str, String)]) {
    for (label, value) in rows {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(egui::RichText::new(*label).small().color(t.text_dim));
        ui.add(egui::Label::new(value.as_str()).wrap().selectable(true));
        ui.add_space(5.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_and_split() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(
            &file,
            format!("one\n\ttwo\n{}\n", "ю".repeat(MAX_LINE + 50)),
        )
        .unwrap();
        let Loaded::Text {
            lines, truncated, ..
        } = read_text(&file)
        else {
            panic!()
        };
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], "    two");
        assert_eq!(lines[2].chars().count(), MAX_LINE + 1);
        assert!(!truncated);
        assert!(matches!(
            read_text(&dir.path().join("missing")),
            Loaded::Failed(_)
        ));
        assert!(matches!(read_zip(&file), Loaded::Failed(_)));
    }

    #[test]
    fn a_new_subject_drops_old_work() {
        let subject = |n: &str| {
            Some(Subject {
                path: n.into(),
                modified: 0,
                size: 0,
            })
        };
        let mut s = SideState::default();
        s.set_subject(subject("a"));
        s.content = Some(Loaded::Plain);
        s.set_subject(subject("a"));
        assert!(s.content.is_some());
        s.set_subject(subject("b"));
        assert!(s.content.is_none() && !s.started);
    }
}
