//! Modal dialogs.
use super::bulk::BulkRename;
use super::conflicts::Conflicts;
use super::fonts::medium;
use super::icons::{self, Icon};
use super::properties::Properties;
use super::theme::Theme;
use super::widgets::{self, danger_button, plain_button, primary_button};
use crate::state::App;
use crate::{Action, panes};
use eframe::egui::{self, Id, Key, Modal, Modifiers, Response, Ui, ViewportCommand, vec2};
use fx_core::format;
use fx_core::ops::OpError;
use fx_core::settings::{StartWith, ThemeChoice};
use std::path::PathBuf;
use std::time::Duration;

pub enum Dialog {
    Delete {
        paths: Vec<PathBuf>,
        permanent: bool,
    },
    /// Something is to be done with all items of a list that is still growing.
    Partial {
        verb: String,
        count: usize,
        then: Box<Action>,
    },
    /// Undo would recycle or move items that are not what the operation left behind.
    UndoChanged {
        label: String,
        redo: bool,
        changed: Vec<PathBuf>,
    },
    EmptyBin,
    Bulk(Box<BulkRename>),
    Settings,
    Shortcuts,
    About,
    Errors {
        title: String,
        errors: Vec<OpError>,
    },
    /// The window was asked to close while operations are running.
    Busy {
        cancelling: bool,
    },
    /// An operation wants to know what to do with files that exist already.
    Conflicts(Box<Conflicts>),
    Properties(Box<Properties>),
}

struct Open {
    dialog: Dialog,
    id: Id,
    /// The default button still has to receive the keyboard focus.
    fresh: bool,
}

#[derive(Default)]
pub struct Dialogs {
    open: Option<Open>,
    /// Put aside by the question whether to close the window.
    below: Option<Open>,
    count: u64,
    /// The user agreed to close although operations are running.
    pub close_confirmed: bool,
}

/// What a dialog wants after a frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    Keep,
    Close,
}

impl Dialogs {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }
    pub fn open(&mut self, dialog: Dialog) {
        if matches!(dialog, Dialog::Busy { .. }) {
            if self
                .open
                .as_ref()
                .is_some_and(|o| matches!(o.dialog, Dialog::Busy { .. }))
            {
                return;
            }
            self.below = self.open.take();
        }
        self.count += 1;
        self.open = Some(Open {
            dialog,
            id: Id::unique(("chrome-dialog", self.count)),
            fresh: true,
        });
    }
    /// Show the errors, unless another dialog is open. Returns whether they are shown.
    pub fn open_errors(&mut self, title: &str, errors: &[OpError]) -> bool {
        let free = !self.is_open();
        if free {
            self.open(Dialog::Errors {
                title: title.to_owned(),
                errors: errors.to_vec(),
            });
        }
        free
    }
}

pub fn show(ui: &Ui, app: &mut App) {
    let Some(mut open) = app.chrome.dialogs.open.take() else {
        return;
    };
    let ctx = ui.ctx().clone();
    let t = app.chrome.theme;
    let fresh = open.fresh;
    let screen = ctx.content_rect().size();
    let wanted = match &open.dialog {
        Dialog::Bulk(_) => 720.0,
        Dialog::Shortcuts => 640.0,
        Dialog::Settings => 520.0,
        Dialog::Errors { .. } => 560.0,
        Dialog::Conflicts(_) => 780.0,
        Dialog::Properties(_) => 460.0,
        _ => 440.0,
    };
    let width = f32::min(wanted, screen.x - 60.0).max(180.0);
    let frame = egui::Frame::popup(ui.style())
        .fill(t.raised)
        .corner_radius(super::theme::DIALOG_RADIUS)
        .inner_margin(22);
    let response = Modal::new(open.id)
        .backdrop_color(t.veil())
        .frame(frame)
        .show(&ctx, |ui| {
            ui.set_width(width);
            ui.set_max_height((screen.y - 60.0).max(100.0));
            match &mut open.dialog {
                Dialog::Delete { paths, permanent } => {
                    delete(ui, app, &t, fresh, paths, *permanent)
                }
                Dialog::Partial { verb, count, then } => {
                    partial(ui, app, &t, fresh, verb, *count, then)
                }
                Dialog::UndoChanged {
                    label,
                    redo,
                    changed,
                } => undo_changed(ui, app, &t, fresh, label, *redo, changed),
                Dialog::EmptyBin => empty_bin(ui, app, &t, fresh),
                Dialog::Bulk(bulk) => close_if(bulk.show(ui, app, &t, fresh)),
                Dialog::Settings => settings(ui, app, &t, fresh),
                Dialog::Shortcuts => shortcuts(ui, &t, fresh),
                Dialog::About => about(ui, app, &t, fresh),
                Dialog::Errors { title, errors } => show_errors(ui, &t, fresh, title, errors),
                Dialog::Busy { cancelling } => busy(ui, app, &t, fresh, cancelling),
                Dialog::Conflicts(c) => close_if(c.show(ui, &t, fresh)),
                Dialog::Properties(p) => close_if(p.show(ui, app, &t, fresh)),
            }
        });
    let escape = response.is_top_modal
        && !response.any_popup_open
        && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    open.fresh = false;
    if response.inner == After::Close || escape {
        if let (true, Dialog::Conflicts(c)) = (escape, &open.dialog) {
            c.cancel();
        }
        if let Some(mut below) = app.chrome.dialogs.below.take()
            && !app.chrome.dialogs.is_open()
        {
            // Its default button gets the focus again.
            below.fresh = true;
            app.chrome.dialogs.open = Some(below);
            ctx.request_repaint();
            return;
        }
        // Give the keyboard back to the file list.
        app.push(Action::FocusPane);
    } else if !app.chrome.dialogs.is_open() {
        app.chrome.dialogs.open = Some(open);
    }
}

pub fn title(ui: &mut Ui, t: &Theme, icon: Icon, color: egui::Color32, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(24.0), egui::Sense::hover());
        icons::paint(ui.painter(), rect.center(), icon, 19.0, color);
        ui.add(egui::Label::new(egui::RichText::new(text).font(medium(17.0)).color(t.text)).wrap());
    });
    ui.add_space(8.0);
}

fn close_if(done: bool) -> After {
    if done { After::Close } else { After::Keep }
}

/// Buttons on the right, in the given visual order from right to left.
pub fn buttons<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.add_space(14.0);
    // An id of its own: the focus must not jump when the number of widgets above changes.
    let id = ui.scope_id().with("dialog-buttons");
    let rect = egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 34.0));
    ui.scope_builder(
        egui::UiBuilder::new()
            .scope_id(id)
            .max_rect(rect)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
        add,
    )
    .inner
}

fn focus_if(fresh: bool, resp: &Response) {
    if fresh {
        resp.request_focus();
    }
}

fn close_row(ui: &mut Ui, fresh: bool) -> After {
    let close = buttons(ui, |ui| plain_button(ui, "Close", true));
    focus_if(fresh, &close);
    if close.clicked() {
        After::Close
    } else {
        After::Keep
    }
}

fn delete(
    ui: &mut Ui,
    app: &mut App,
    t: &Theme,
    fresh: bool,
    paths: &mut Vec<PathBuf>,
    permanent: bool,
) -> After {
    let n = paths.len();
    let what = match paths.as_slice() {
        [one] => format!("\"{}\"", display_name(app, one)),
        _ => format!("these {} items", format::count(n as u64)),
    };
    let (heading, verb) = if permanent {
        (format!("Permanently delete {what}?"), "Delete permanently")
    } else {
        (
            format!("Move {what} to the Recycle Bin?"),
            "Move to Recycle Bin",
        )
    };
    let color = if permanent { t.danger } else { t.accent_text };
    title(
        ui,
        t,
        if permanent {
            Icon::Warning
        } else {
            Icon::Delete
        },
        color,
        &heading,
    );
    if n > 1 {
        egui::ScrollArea::vertical()
            .max_height(180.0)
            .min_scrolled_height(180.0)
            .show_rows(ui, 20.0, n.min(1000), |ui, range| {
                for p in &paths[range] {
                    ui.add(egui::Label::new(display_name(app, p)).truncate());
                }
            });
    } else if let Some(dir) = paths.first().and_then(|p| p.parent())
        && app.pane().location() != &fx_core::Location::RecycleBin
    {
        widgets::dim(ui, t, format!("From {}", dir.display()));
    }
    if permanent {
        ui.add_space(6.0);
        ui.label(egui::RichText::new("This cannot be undone.").color(t.danger));
    }
    let (confirm, cancel) = buttons(ui, |ui| {
        let cancel = plain_button(ui, "Cancel", true);
        let confirm = if permanent {
            danger_button(ui, t, verb, true)
        } else {
            primary_button(ui, t, verb, true)
        };
        (confirm, cancel)
    });
    // Recycling can be undone, so Enter confirms it; nothing irreversible ever happens on a stray Enter.
    focus_if(fresh, if permanent { &cancel } else { &confirm });
    if confirm.clicked() {
        app.push(Action::DeleteConfirmed {
            paths: std::mem::take(paths),
            permanent,
        });
        return After::Close;
    }
    if cancel.clicked() {
        After::Close
    } else {
        After::Keep
    }
}

fn partial(
    ui: &mut Ui,
    app: &mut App,
    t: &Theme,
    fresh: bool,
    verb: &str,
    count: usize,
    then: &Action,
) -> After {
    let items = super::statusbar::plural(count, "item", "items");
    let heading = format!("{verb} the {items} found so far?");
    title(ui, t, Icon::Warning, t.danger, &heading);
    ui.label("The list is still growing. Items that turn up later are not included.");
    let (confirm, cancel) = buttons(ui, |ui| {
        let cancel = plain_button(ui, "Cancel", true);
        (
            danger_button(ui, t, &format!("{verb} {items}"), true),
            cancel,
        )
    });
    focus_if(fresh, &cancel);
    if confirm.clicked() {
        app.push(then.clone());
    }
    close_if(confirm.clicked() || cancel.clicked())
}

fn undo_changed(
    ui: &mut Ui,
    app: &mut App,
    t: &Theme,
    fresh: bool,
    label: &str,
    redo: bool,
    changed: &[PathBuf],
) -> After {
    let verb = if redo { "Redo" } else { "Undo" };
    let what = match changed {
        [one] => format!("\"{}\" has", display_name(app, one)),
        _ => format!("{} items have", format::count(changed.len() as u64)),
    };
    title(
        ui,
        t,
        Icon::Warning,
        t.danger,
        &format!("{what} changed since \"{label}\""),
    );
    if changed.len() > 1 {
        egui::ScrollArea::vertical()
            .max_height(150.0)
            .min_scrolled_height(150.0)
            .show_rows(ui, 20.0, changed.len().min(1000), |ui, range| {
                for p in &changed[range] {
                    ui.add(egui::Label::new(display_name(app, p)).truncate());
                }
            });
    } else if let Some(dir) = changed.first().and_then(|p| p.parent()) {
        widgets::dim(ui, t, format!("In {}", dir.display()));
    }
    ui.add_space(6.0);
    ui.label(format!(
        "{verb} would move this newer content to the Recycle Bin or to another folder."
    ));
    let (confirm, cancel) = buttons(ui, |ui| {
        let cancel = plain_button(ui, "Cancel", true);
        (
            danger_button(ui, t, &format!("{verb} anyway"), true),
            cancel,
        )
    });
    focus_if(fresh, &cancel);
    if confirm.clicked() {
        app.push(Action::UndoConfirmed(true));
        return After::Close;
    }
    if cancel.clicked() {
        app.push(Action::UndoConfirmed(false));
        return After::Close;
    }
    After::Keep
}

/// Items in the Recycle Bin are known by their original name, not by the physical `$R...` one.
fn display_name(app: &App, path: &std::path::Path) -> String {
    let entries = &app.pane().entries;
    entries
        .iter()
        .find(|e| e.recycle.as_ref().is_some_and(|r| r.physical == path))
        .map_or_else(
            || super::sidebar::folder_label(path),
            |e| e.name.to_string(),
        )
}

fn empty_bin(ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> After {
    title(ui, t, Icon::Warning, t.danger, "Empty the Recycle Bin?");
    let (n, bytes) = app.chrome.places.bin;
    let size = format::size(bytes);
    // The number may still be on its way.
    ui.label(match n {
        0 => "All items in the Recycle Bin will be deleted permanently.".to_owned(),
        1 => format!("One item ({size}) will be deleted permanently."),
        _ => format!(
            "{} items ({size}) will be deleted permanently.",
            format::count(n)
        ),
    });
    ui.label(egui::RichText::new("This cannot be undone.").color(t.danger));
    let (confirm, cancel) = buttons(ui, |ui| {
        let cancel = plain_button(ui, "Cancel", true);
        (danger_button(ui, t, "Empty Recycle Bin", true), cancel)
    });
    focus_if(fresh, &cancel);
    if confirm.clicked() {
        app.push(Action::EmptyRecycleBinConfirmed);
        return After::Close;
    }
    if cancel.clicked() {
        After::Close
    } else {
        After::Keep
    }
}

fn busy(ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool, cancelling: &mut bool) -> After {
    let close = |app: &mut App, ui: &Ui| {
        app.chrome.dialogs.close_confirmed = true;
        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        After::Close
    };
    let (operations, command) = (crate::panes::working(app), super::menu::busy(app));
    if operations == 0 && !command {
        // Everything has ended: do what the user asked for.
        return close(app, ui);
    }
    let heading = if operations > 0 {
        let n = super::statusbar::plural(operations, "file operation is", "file operations are");
        format!("{n} still running")
    } else {
        "A command from Windows' menu is still running".to_owned()
    };
    title(ui, t, Icon::Warning, t.accent_text, &heading);
    if *cancelling {
        // Leaving in the middle of a file would leave a damaged copy behind.
        ui.horizontal(|ui| {
            widgets::spinner(ui, t);
            ui.label(if operations > 0 {
                "Cancelling, the window closes in a moment..."
            } else {
                "Waiting, the window closes when the command has ended..."
            });
        });
    } else if operations > 0 {
        ui.label(
            "Closing the window cancels them. Files that are already processed stay as they are.",
        );
    }
    if command {
        // Nobody tells us when it ends.
        ui.ctx().request_repaint_after(Duration::from_millis(200));
        ui.label("A command from Windows' menu can't be cancelled here. Closing right now cuts it off and may leave files incomplete.");
    }
    let (stop, keep) = buttons(ui, |ui| {
        let keep = plain_button(ui, "Keep window open", true);
        let text = match (*cancelling, operations) {
            (true, _) => "Close right now",
            (false, 0) => "Close when done",
            (false, _) => "Cancel and close",
        };
        (danger_button(ui, t, text, true), keep)
    });
    focus_if(fresh, &keep);
    if stop.clicked() {
        if *cancelling {
            return close(app, ui);
        }
        *cancelling = true;
        crate::panes::cancel_all(app);
    }
    if keep.clicked() {
        After::Close
    } else {
        After::Keep
    }
}

fn show_errors(ui: &mut Ui, t: &Theme, fresh: bool, heading: &str, errors: &[OpError]) -> After {
    title(ui, t, Icon::Error, t.danger, heading);
    let height = (ui.ctx().content_rect().height() * 0.5).max(60.0);
    egui::ScrollArea::vertical()
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .show_rows(ui, 40.0, errors.len(), |ui, range| {
            for e in &errors[range] {
                ui.allocate_ui(vec2(ui.available_width(), 38.0), |ui| {
                    ui.set_min_height(36.0);
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(egui::Label::new(e.path.display().to_string()).truncate());
                    ui.add(
                        egui::Label::new(egui::RichText::new(e.message.as_str()).color(t.danger))
                            .truncate(),
                    )
                    .on_hover_text(e.message.as_str());
                });
            }
        });
    let (copy, close) = buttons(ui, |ui| {
        let close = plain_button(ui, "Close", true);
        (plain_button(ui, "Copy list", true), close)
    });
    focus_if(fresh, &close);
    if copy.clicked() {
        let text: Vec<String> = errors
            .iter()
            .map(|e| format!("{}\t{}", e.path.display(), e.message))
            .collect();
        ui.ctx().copy_text(text.join("\r\n"));
    }
    if close.clicked() {
        After::Close
    } else {
        After::Keep
    }
}

const HOME_PAGE: &str = "https://github.com/VelinPoznakov/FasterFileExplorer";

fn about(ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> After {
    title(ui, t, Icon::Folder, t.accent_text, crate::NAME);
    ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
    widgets::dim(ui, t, "A fast file manager for Windows, written in Rust.");
    ui.add_space(6.0);
    ui.label("Open source under the MIT license.");
    // The browser is opened by a click only; the program itself never uses the network.
    if ui.link(HOME_PAGE).clicked() {
        app.push(Action::OpenInExplorer(HOME_PAGE.into()));
    }
    close_row(ui, fresh)
}

fn settings(ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> After {
    title(ui, t, Icon::Settings, t.accent_text, "Settings");
    let before = app.settings.clone();
    let height = (ui.ctx().content_rect().height() - 190.0).clamp(80.0, 560.0);
    egui::ScrollArea::vertical()
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let s = &mut app.settings;
            widgets::section(ui, t, "Appearance");
            ui.horizontal(|ui| {
                ui.label("Theme");
                for (text, v) in [
                    ("System", ThemeChoice::System),
                    ("Light", ThemeChoice::Light),
                    ("Dark", ThemeChoice::Dark),
                ] {
                    widgets::radio(ui, t, &mut s.theme, v, text);
                }
            });
            widgets::check(
                ui,
                t,
                &mut s.use_system_accent,
                "Use the Windows accent colour",
            );
            widgets::check(ui, t, &mut s.compact, "Compact view");
            widgets::check(ui, t, &mut s.sidebar_visible, "Sidebar");
            widgets::section(ui, t, "Start with");
            ui.horizontal_wrapped(|ui| {
                for (text, v) in [
                    ("Home", StartWith::Home),
                    ("This PC", StartWith::ThisPc),
                    ("Tabs of the last session", StartWith::LastSession),
                ] {
                    widgets::radio(ui, t, &mut s.start_with, v, text);
                }
            });
            widgets::section(ui, t, "Files and folders");
            widgets::check(ui, t, &mut s.show_extensions, "Show file name extensions");
            widgets::check(ui, t, &mut s.show_hidden, "Show hidden items");
            widgets::check(
                ui,
                t,
                &mut s.show_system,
                "Show protected operating system files",
            );
            widgets::check(ui, t, &mut s.folders_first, "List folders before files");
            widgets::check(
                ui,
                t,
                &mut s.folder_sizes,
                "Calculate folder sizes in the background",
            );
            widgets::check(ui, t, &mut s.show_checkboxes, "Item check boxes");
            widgets::section(ui, t, "Behaviour");
            widgets::check(
                ui,
                t,
                &mut s.single_click_open,
                "Open items with a single click",
            );
            widgets::check(
                ui,
                t,
                &mut s.confirm_recycle,
                "Ask before moving items to the Recycle Bin",
            );
            widgets::section(ui, t, "Views");
            ui.horizontal_wrapped(|ui| {
                ui.label("Views remembered for single folders:");
                ui.label(format::count(s.folder_views.len() as u64));
                if plain_button(ui, "Forget them", !s.folder_views.is_empty()).clicked() {
                    s.folder_views.clear();
                    s.folder_view_order.clear();
                }
            });
            if plain_button(ui, "Use the current view for all folders", true).clicked() {
                app.settings.default_view = app.pane().folder_view.clone();
                app.settings.folder_views.clear();
                app.settings.folder_view_order.clear();
            }
        });
    if app.settings != before {
        settings_changed(app, &before);
    }
    let (about, close) = buttons(ui, |ui| {
        let close = plain_button(ui, "Close", true);
        (plain_button(ui, "About", true), close)
    });
    focus_if(fresh, &close);
    if about.clicked() {
        app.chrome.dialogs.open(Dialog::About);
        return After::Close;
    }
    if close.clicked() {
        After::Close
    } else {
        After::Keep
    }
}

/// Bring everything in line with changed settings and save them.
pub fn settings_changed(app: &mut App, before: &fx_core::settings::Settings) {
    let s = &app.settings;
    let look = s.theme != before.theme
        || s.compact != before.compact
        || s.use_system_accent != before.use_system_accent;
    let tree = s.show_hidden != before.show_hidden || s.show_system != before.show_system;
    let lists = tree
        || s.folders_first != before.folders_first
        || s.show_extensions != before.show_extensions
        || s.folder_sizes != before.folder_sizes
        || s.show_checkboxes != before.show_checkboxes;
    if look {
        app.chrome
            .apply_look(&app.ctx.clone(), &app.settings.clone());
    }
    if lists {
        panes::rebuild_all(app);
    }
    if tree {
        super::sidebar::reload(app);
    }
    app.chrome.save_soon();
}

pub const SHORTCUTS: &[(&str, &[(&str, &str)])] = &[
    (
        "Tabs and windows",
        &[
            ("Ctrl+T", "New tab"),
            ("Ctrl+W", "Close tab"),
            ("Ctrl+Shift+T", "Reopen closed tab"),
            ("Ctrl+Tab / Ctrl+Shift+Tab", "Next / previous tab"),
            ("Ctrl+1 ... Ctrl+9", "Go to tab"),
            ("Ctrl+N", "New window"),
            ("F11", "Full screen"),
        ],
    ),
    (
        "Navigation",
        &[
            ("Alt+Left / Alt+Right", "Back / forward"),
            ("Alt+Up / Backspace", "Parent folder"),
            ("Ctrl+L, Alt+D, F4", "Edit the address"),
            ("Ctrl+F, Ctrl+E, F3", "Search"),
            ("Ctrl+P", "Go to folder"),
            ("Ctrl+Shift+P", "Command palette"),
            ("F5, Ctrl+R", "Refresh"),
            ("F6", "Switch between the two panes"),
        ],
    ),
    (
        "Files",
        &[
            ("Enter", "Open"),
            ("F2", "Rename"),
            ("Ctrl+X / Ctrl+C / Ctrl+V", "Cut / copy / paste"),
            ("Ctrl+Shift+C", "Copy as path"),
            ("Delete", "Move to the Recycle Bin"),
            ("Shift+Delete", "Delete permanently"),
            ("Ctrl+Z / Ctrl+Y", "Undo / redo"),
            ("Ctrl+Shift+N", "New folder"),
            ("Ctrl+A", "Select all"),
            ("Alt+Enter", "Properties"),
        ],
    ),
    (
        "View",
        &[
            (
                "Ctrl+Shift+1 ... Ctrl+Shift+8",
                "Icons, list, details, tiles, content",
            ),
            ("Alt+P", "Side pane"),
            ("Ctrl+H", "Hidden items"),
            ("Ctrl+,", "Settings"),
            ("F1", "This list"),
        ],
    ),
];

fn shortcuts(ui: &mut Ui, t: &Theme, fresh: bool) -> After {
    title(ui, t, Icon::Keyboard, t.accent_text, "Keyboard shortcuts");
    let height = (ui.ctx().content_rect().height() - 180.0).clamp(80.0, 620.0);
    let two = ui.available_width() > 520.0;
    egui::ScrollArea::vertical()
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = 20.0;
            let column = |ui: &mut Ui, groups: &[(&str, &[(&str, &str)])]| {
                for (name, keys) in groups {
                    widgets::section(ui, t, name);
                    for (key, what) in *keys {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(egui::RichText::new(*key).color(t.accent_text));
                            widgets::dim(ui, t, *what);
                        });
                    }
                }
            };
            if two {
                ui.columns(2, |c| {
                    column(&mut c[0], &SHORTCUTS[..2]);
                    column(&mut c[1], &SHORTCUTS[2..]);
                });
            } else {
                column(ui, SHORTCUTS);
            }
        });
    close_row(ui, fresh)
}
