//! Address bar in edit mode: completion while typing and interpretation of the result.
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{self};
use super::worker::{Job, Poll, take};
use crate::Action;
use crate::state::App;
use eframe::egui::{
    self, Id, Key, Modifiers, Popup, PopupCloseBehavior, Rect, Sense, TextEdit, Ui,
    accesskit::Role,
    pos2,
    text::{CCursor, CCursorRange},
    vec2,
};
use fx_core::Location;
use fx_core::i18n::{tr, trf};
use fx_core::location::ParseError;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

pub fn field_id() -> Id {
    Id::unique("chrome-address-edit")
}

const MAX_SUGGESTIONS: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// Shown in the list.
    pub label: String,
    /// Replaces the whole text.
    pub text: String,
    pub is_dir: bool,
}

/// Contents of the folder the user is typing a name in.
struct Listing {
    dir: PathBuf,
    /// Name, is a folder. Sorted naturally, folders first.
    items: Vec<(String, bool)>,
}

struct Edit {
    pane: u64,
    text: String,
    /// What the user typed; `text` may show a highlighted suggestion instead.
    typed: String,
    fresh: bool,
    cursor_to_end: bool,
    picked: Option<usize>,
    suggestions: Vec<Suggestion>,
    popup: Option<Rect>,
}

#[derive(Default)]
pub struct Address {
    edit: Option<Edit>,
    listing: Option<Listing>,
    listing_job: Option<Job<Listing>>,
    /// Folder being listed by `listing_job`.
    listing_dir: Option<PathBuf>,
    resolving: Option<Job<Target>>,
}

/// Where an address leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Go(Location),
    File(PathBuf),
    /// Hand over to the classic Explorer: `shell:` and control panel addresses, web links, bare servers.
    External(String),
    Terminal,
    Nothing,
    Error(String),
}

pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

impl Address {
    pub fn is_editing(&self) -> bool {
        self.edit.is_some()
    }
    pub fn cancel(&mut self) {
        self.edit = None;
        self.listing_job = None;
        self.listing_dir = None;
    }
    pub fn begin(&mut self, pane: u64, text: String) {
        self.edit = Some(Edit {
            pane,
            typed: text.clone(),
            text,
            fresh: true,
            cursor_to_end: false,
            picked: None,
            suggestions: Vec::new(),
            popup: None,
        });
    }
}

pub fn begin(app: &mut App) {
    let pane = app.pane();
    let (id, text) = (pane.id, pane.location().address());
    app.chrome.address.begin(id, text);
}

pub fn pump(ctx: &egui::Context, app: &mut App) {
    // The edit belongs to one pane: switching tabs or panes abandons it.
    let pane = app.pane().id;
    if app
        .chrome
        .address
        .edit
        .as_ref()
        .is_some_and(|e| e.pane != pane)
    {
        app.chrome.address.cancel();
    }
    let a = &mut app.chrome.address;
    if let Some(l) = take(&mut a.listing_job) {
        a.listing = Some(l);
        refresh_suggestions(ctx, app);
    }
    let Some(job) = &app.chrome.address.resolving else {
        return;
    };
    let target = match job.poll() {
        Poll::Pending => return,
        Poll::Ready(target) => target,
        Poll::Lost => Target::Error(tr("The address could not be checked.").into()),
    };
    app.chrome.address.resolving = None;
    match target {
        Target::Go(loc) => app.push(Action::Navigate(loc)),
        Target::File(path) => app.push(Action::OpenPath(path)),
        Target::External(text) => app.push(Action::OpenInExplorer(text)),
        Target::Terminal => app.push(Action::OpenTerminal),
        Target::Nothing => {}
        Target::Error(text) => app.push(Action::Toast { text, error: true }),
    }
}

/// Interpret what was typed without touching the disk. Folders still have to be checked by `verify`.
pub fn interpret(input: &str, cwd: Option<&Path>, env: &dyn Fn(&str) -> Option<String>) -> Target {
    let text = input.trim();
    let lower = text.to_lowercase();
    match lower.as_str() {
        "" => return Target::Nothing,
        "cmd" | "cmd.exe" | "powershell" | "powershell.exe" | "pwsh" | "wt" | "wt.exe" => {
            return Target::Terminal;
        }
        "control" | "control panel" => return Target::External("shell:ControlPanelFolder".into()),
        _ => {}
    }
    let external = [
        "shell:",
        "::{",
        "ms-settings:",
        "http://",
        "https://",
        "control panel\\",
    ];
    if external.iter().any(|p| lower.starts_with(p)) {
        return Target::External(text.to_owned());
    }
    match Location::parse(text, cwd, env) {
        Ok(Location::Folder(p)) if is_bare_server(&p) => {
            Target::External(p.to_string_lossy().into_owned())
        }
        Ok(loc) => Target::Go(loc),
        Err(ParseError::Empty) => Target::Nothing,
        Err(ParseError::Invalid(_)) => Target::Error(not_found(text)),
    }
}

fn not_found(text: &str) -> String {
    trf(
        "Cannot find '{text}'. Check the spelling and try again.",
        &[("text", &text)],
    )
}

/// `\\server` without a share is not a folder.
fn is_bare_server(p: &Path) -> bool {
    let s = p.to_string_lossy();
    s.strip_prefix("\\\\").is_some_and(|rest| {
        !rest.trim_end_matches('\\').is_empty() && !rest.trim_end_matches('\\').contains('\\')
    })
}

/// WORKER. Look at the disk: folder, file or nothing there.
fn verify(target: Target, typed: &str) -> Target {
    let Target::Go(loc) = target else {
        return target;
    };
    let is_file = |p: &Path| std::fs::metadata(fx_fs::list::verbatim(p)).is_ok_and(|m| m.is_file());
    let path = match loc.resolve_archive(&is_file) {
        Location::Folder(path) => path,
        other => return Target::Go(other),
    };
    match std::fs::metadata(fx_fs::list::verbatim(&path)) {
        Ok(m) if m.is_dir() => Target::Go(Location::Folder(path)),
        Ok(_) => Target::File(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Target::Error(not_found(typed)),
        // Let the pane show the exact reason (access denied, drive not ready...).
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            Target::Go(Location::Folder(path))
        }
        Err(e) => Target::Error(trf(
            "Cannot open '{text}': {error}",
            &[("text", &typed), ("error", &e)],
        )),
    }
}

/// Go to what was typed.
pub fn submit(ctx: &egui::Context, app: &mut App, text: &str) {
    let text = text.trim().to_owned();
    let cwd = app.pane().location().folder().map(Path::to_path_buf);
    app.chrome.address.cancel();
    app.push(Action::FocusPane);
    app.chrome.address.resolving = Some(Job::spawn(ctx, "address", move |_| {
        let target = interpret(&text, cwd.as_deref(), &env);
        verify(target, &text)
    }));
}

/// Split at the last separator: (folder part including the separator, name being typed).
fn split_typed(text: &str) -> Option<(&str, &str)> {
    let i = text.rfind(['\\', '/'])?;
    Some((&text[..=i], &text[i + 1..]))
}

/// Entries whose name starts with `prefix` first, then those containing it.
fn matching<'a>(items: &'a [(String, bool)], prefix: &str) -> Vec<&'a (String, bool)> {
    let p = prefix.to_lowercase();
    let (mut starts, mut contains) = (Vec::new(), Vec::new());
    for item in items {
        let name = item.0.to_lowercase();
        if name.starts_with(&p) {
            starts.push(item);
        } else if p.chars().count() >= 2 && name.contains(&p) {
            contains.push(item);
        }
    }
    starts.extend(contains);
    starts.truncate(MAX_SUGGESTIONS);
    starts
}

fn refresh_suggestions(ctx: &egui::Context, app: &mut App) {
    let Some(edit) = &app.chrome.address.edit else {
        return;
    };
    let typed = edit.typed.trim_start_matches(['"', ' ']).to_owned();
    let cwd = app.pane().location().folder().map(Path::to_path_buf);
    let mut out = Vec::new();
    match split_typed(&typed) {
        Some((dir_text, prefix)) => {
            if let Ok(Location::Folder(dir)) = Location::parse(dir_text, cwd.as_deref(), &env)
                && !is_bare_server(&dir)
            {
                let a = &mut app.chrome.address;
                match &a.listing {
                    Some(l) if l.dir == dir => {
                        out.extend(
                            matching(&l.items, prefix)
                                .into_iter()
                                .map(|(name, is_dir)| Suggestion {
                                    label: name.clone(),
                                    text: format!("{dir_text}{name}"),
                                    is_dir: *is_dir,
                                }),
                        );
                    }
                    _ if a.listing_dir.as_ref() == Some(&dir) && a.listing_job.is_some() => {}
                    _ => {
                        a.listing_dir = Some(dir.clone());
                        a.listing_job = Some(Job::spawn(ctx, "completion", move |cancel| {
                            list_for_completion(dir, cancel)
                        }));
                    }
                }
            }
        }
        None if !typed.is_empty() => {
            let p = typed.to_lowercase();
            let virtuals = [
                Location::Home,
                Location::ThisPc,
                Location::Network,
                Location::RecycleBin,
            ];
            out.extend(
                virtuals
                    .iter()
                    .map(Location::title)
                    .filter(|t| t.to_lowercase().starts_with(&p))
                    .map(|t| Suggestion {
                        label: t.clone(),
                        text: t,
                        is_dir: true,
                    }),
            );
            let folders = app
                .settings
                .pinned
                .iter()
                .chain(&app.settings.recent_folders);
            for f in folders {
                let text = f.to_string_lossy().into_owned();
                let hit = f
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().to_lowercase().contains(&p));
                if hit && !out.iter().any(|s| s.text == text) {
                    out.push(Suggestion {
                        label: text.clone(),
                        text,
                        is_dir: true,
                    });
                }
            }
            out.truncate(MAX_SUGGESTIONS);
        }
        None => {}
    }
    if let Some(edit) = &mut app.chrome.address.edit {
        // The completed text itself is not worth offering.
        out.retain(|s| !s.text.eq_ignore_ascii_case(&edit.typed));
        edit.suggestions = out;
        edit.picked = None;
    }
}

/// WORKER.
fn list_for_completion(dir: PathBuf, cancel: &fx_core::CancelToken) -> Listing {
    let mut items = Vec::new();
    // Errors simply mean there is nothing to suggest.
    let _ = fx_fs::list::list_dir(&dir, cancel, &mut |batch| {
        items.extend(
            batch
                .into_iter()
                .filter(|e| !(e.is_hidden() && e.is_system()))
                .map(|e| (e.name.to_string(), e.is_dir())),
        );
    });
    items.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| fx_core::view::natural_cmp(&a.0, &b.0))
    });
    Listing { dir, items }
}

fn put_cursor(ctx: &egui::Context, id: Id, text: &str, select_all: bool) {
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    let end = CCursor::new(text.chars().count());
    let start = if select_all { CCursor::new(0) } else { end };
    state
        .cursor
        .set_char_range(Some(CCursorRange::two(start, end)));
    TextEdit::store_state(ctx, id, state);
}

pub fn show(ui: &mut Ui, app: &mut App, rect: Rect) {
    let t = app.chrome.theme;
    let id = field_id();
    let ctx = ui.ctx().clone();
    let Some(mut edit) = app.chrome.address.edit.take() else {
        return;
    };

    // Keys must be taken before the text field sees them.
    let focused = ui.memory(|m| m.has_focus(id));
    let key = |k: Key| focused && ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
    let (down, up, tab, enter) = (
        key(Key::ArrowDown),
        key(Key::ArrowUp),
        key(Key::Tab),
        key(Key::Enter),
    );
    let escape = ui.input(|i| i.key_pressed(Key::Escape));
    let n = edit.suggestions.len();
    if n > 0 && (down || up) {
        // One extra stop: back to what was typed.
        let pos = edit.picked.map_or(0, |p| p + 1);
        let next = if down {
            (pos + 1) % (n + 1)
        } else {
            (pos + n) % (n + 1)
        };
        edit.picked = next.checked_sub(1);
        edit.text = edit
            .picked
            .map_or_else(|| edit.typed.clone(), |p| edit.suggestions[p].text.clone());
        edit.cursor_to_end = true;
    }
    let mut changed = false;
    if tab && let Some(s) = edit.suggestions.get(edit.picked.unwrap_or(0)) {
        edit.text = if s.is_dir && s.text.contains(['\\', '/']) {
            format!("{}{MAIN_SEPARATOR}", s.text)
        } else {
            s.text.clone()
        };
        edit.cursor_to_end = true;
        changed = true;
    }
    if edit.cursor_to_end {
        put_cursor(&ctx, id, &edit.text, false);
        edit.cursor_to_end = false;
    }

    super::nav::paint_field(ui, &t, rect, true);
    let inner = rect.shrink2(vec2(18.0, 2.0));
    let field = TextEdit::singleline(&mut edit.text)
        .id(id)
        .frame(egui::Frame::NONE)
        .background_color(egui::Color32::TRANSPARENT)
        .margin(egui::Margin::ZERO)
        .align(egui::Align2::LEFT_CENTER)
        .desired_width(inner.width())
        .hint_text(tr("Type a path, a name or a command"))
        .lock_focus(true);
    let resp = ui.place(inner, field);
    resp.widget_info(|| egui::WidgetInfo::labeled(Role::TextInput, true, tr("Address")));
    if edit.fresh {
        resp.request_focus();
        put_cursor(&ctx, id, &edit.text, true);
    }
    if resp.changed() {
        changed = true;
    }
    if changed {
        edit.typed.clone_from(&edit.text);
        edit.picked = None;
    }

    let mut go: Option<String> = enter.then(|| edit.text.clone());
    if !edit.suggestions.is_empty() && !edit.fresh {
        if let Some(text) = suggestions(ui, &t, rect, &mut edit) {
            go = Some(text);
        }
    } else {
        edit.popup = None;
    }

    let on_popup = edit
        .popup
        .is_some_and(|r| ctx.input(|i| i.pointer.interact_pos().is_some_and(|p| r.contains(p))));
    let left = !edit.fresh && !resp.has_focus() && !on_popup && go.is_none();
    edit.fresh = false;
    if escape || left {
        app.chrome.address.cancel();
        if escape {
            app.push(Action::FocusPane);
        }
        return;
    }
    app.chrome.address.edit = Some(edit);
    if let Some(text) = go {
        submit(&ctx, app, &text);
    } else if changed {
        refresh_suggestions(&ctx, app);
    }
}

/// The list below the field; returns the text of a clicked item.
fn suggestions(ui: &Ui, t: &Theme, anchor: Rect, edit: &mut Edit) -> Option<String> {
    let mut clicked = None;
    let shown = Popup::new(
        Id::unique("chrome-address-suggestions"),
        ui.ctx().clone(),
        anchor,
        ui.layer_id(),
    )
    .close_behavior(PopupCloseBehavior::IgnoreClicks)
    .gap(6.0)
    .width(anchor.width() - 12.0)
    .show(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for (n, s) in edit.suggestions.iter().enumerate() {
            let (rect, item) =
                ui.allocate_exact_size(vec2(ui.available_width(), t.row_height), Sense::CLICK);
            let on = edit.picked == Some(n);
            widgets::paint_state(ui, t, rect, &item, on);
            let pick = |ink| if on { t.on_accent } else { ink };
            let icon = if s.is_dir {
                Icon::Folder
            } else {
                Icon::Document
            };
            super::icons::paint(
                ui.painter(),
                pos2(rect.left() + 14.0, rect.center().y),
                icon,
                14.0,
                pick(t.accent_text),
            );
            widgets::line(
                ui,
                pos2(rect.left() + 30.0, rect.center().y),
                &s.label,
                widgets::body(ui),
                pick(t.text),
                rect.width() - 36.0,
            );
            widgets::describe(&item, Role::ListBoxOption, &s.label);
            if item.clicked() {
                clicked = Some(s.text.clone());
            }
        }
    });
    edit.popup = shown.map(|r| r.response.rect);
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    fn none(_: &str) -> Option<String> {
        None
    }

    #[cfg(windows)]
    #[test]
    fn commands_and_shell_addresses() {
        assert_eq!(interpret("  ", None, &none), Target::Nothing);
        assert_eq!(interpret("CMD", None, &none), Target::Terminal);
        assert_eq!(
            interpret("shell:startup", None, &none),
            Target::External("shell:startup".into())
        );
        assert_eq!(
            interpret("Control Panel", None, &none),
            Target::External("shell:ControlPanelFolder".into())
        );
        assert_eq!(
            interpret("\\\\server", None, &none),
            Target::External("\\\\server".into())
        );
        assert!(matches!(interpret("a<b*?", None, &none), Target::Error(_)));
    }

    #[cfg(windows)]
    #[test]
    fn virtual_names_and_variables() {
        assert_eq!(
            interpret("this pc", None, &none),
            Target::Go(Location::ThisPc)
        );
        let env = |k: &str| (k.eq_ignore_ascii_case("work")).then(|| "C:\\Work".to_owned());
        assert_eq!(
            interpret("%WORK%\\a", None, &env),
            Target::Go(Location::Folder("C:\\Work\\a".into()))
        );
    }

    #[test]
    fn verification_tells_files_from_folders() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let go = |p: &Path| Target::Go(Location::Folder(p.to_path_buf()));
        assert_eq!(verify(go(dir.path()), ""), go(dir.path()));
        assert_eq!(verify(go(&file), ""), Target::File(file.clone()));
        let zip = dir.path().join("p.zip");
        std::fs::write(&zip, "").unwrap();
        assert_eq!(
            verify(go(&zip.join("in").join("ner")), ""),
            Target::Go(Location::Archive {
                zip,
                inner: "in/ner".into()
            })
        );
        assert!(
            matches!(verify(go(&dir.path().join("nope")), "nope"), Target::Error(m) if m.contains("nope"))
        );
    }

    #[test]
    fn completion_prefers_prefix_matches() {
        let items: Vec<(String, bool)> = ["Projects", "Old projects", "Pictures", "x"]
            .map(|s| (s.to_owned(), true))
            .into();
        let names: Vec<&str> = matching(&items, "pr")
            .into_iter()
            .map(|i| i.0.as_str())
            .collect();
        assert_eq!(names, ["Projects", "Old projects"]);
        assert_eq!(matching(&items, "").len(), 4);
        assert_eq!(split_typed("C:\\Us"), Some(("C:\\", "Us")));
        assert_eq!(split_typed("docs"), None);
    }
}
