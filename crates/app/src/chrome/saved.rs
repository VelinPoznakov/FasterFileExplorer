//! Searches that are kept under a name in the sidebar, and the small dialog that asks for a name, also that of a tag.
use super::dialogs::{Dialog, buttons, title};
use super::icons::Icon;
use super::theme::Theme;
use super::tools::Tool;
use super::widgets::{plain_button, primary_button};
use crate::Action;
use crate::state::App;
use eframe::egui::{self, Key, Modifiers, TextEdit, Ui};
use fx_core::Location;
use fx_core::i18n::{tr, trn};
use fx_core::settings::{MAX_SAVED_SEARCHES, SavedSearch};
use fx_core::tags::Tag;

/// What gets the name.
enum Named {
    New(SavedSearch),
    Search(SavedSearch),
    Tag(Tag),
}

struct AskName {
    what: Named,
    text: String,
}

/// The search on display, with the name it has or a proposal.
fn on_display(app: &App) -> Option<SavedSearch> {
    let Location::Search { root, query } = app.pane().location() else {
        return None;
    };
    let search = SavedSearch {
        name: query.clone(),
        root: root.clone(),
        query: query.clone(),
    };
    let known = app.settings.saved_searches.iter();
    Some(
        known
            .clone()
            .find(|s| s.is_same(&search))
            .cloned()
            .unwrap_or(search),
    )
}

/// Ask for the name of the search on display.
pub fn ask(app: &mut App) {
    if let Some(search) = on_display(app) {
        open(app, search.name.clone(), Named::New(search));
    }
}

pub fn ask_new_name(app: &mut App, search: SavedSearch) {
    open(app, search.name.clone(), Named::Search(search));
}

pub fn ask_tag_name(app: &mut App, tag: Tag) {
    open(app, app.tags.now().name(tag), Named::Tag(tag));
}

fn open(app: &mut App, text: String, what: Named) {
    let dialog = AskName { what, text };
    app.chrome.dialogs.open(Dialog::Tool(Box::new(dialog)));
}

pub fn remove(app: &mut App, search: &SavedSearch) {
    app.settings.saved_searches.retain(|s| !s.is_same(search));
    app.chrome.save_soon();
}

fn save(app: &mut App, search: SavedSearch) {
    if app.settings.save_search(search) {
        app.chrome.save_soon();
        return;
    }
    let text = trn(
        MAX_SAVED_SEARCHES as u64,
        "There is room for {n} saved search. Remove one that you no longer need.",
        "There is room for {n} saved searches. Remove one that you no longer need.",
        &[],
    );
    app.push(Action::Toast { text, error: true });
}

impl Tool for AskName {
    fn width(&self) -> f32 {
        400.0
    }

    fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> bool {
        let (icon, heading, button) = match &self.what {
            Named::New(_) => (Icon::Search, tr("Save this search"), tr("Save")),
            Named::Search(_) => (Icon::Rename, tr("Rename saved search"), tr("Rename")),
            Named::Tag(_) => (Icon::Rename, tr("Rename tag"), tr("Rename")),
        };
        title(ui, t, icon, t.accent_text, heading);
        let label = tr("Name");
        let field = ui.add(TextEdit::singleline(&mut self.text).desired_width(f32::INFINITY));
        field.widget_info(|| {
            egui::WidgetInfo::labeled(egui::accesskit::Role::TextInput, true, label)
        });
        if fresh {
            field.request_focus();
            let all = egui::text::CCursorRange::select_all_str(&self.text);
            let mut state = TextEdit::load_state(ui.ctx(), field.id).unwrap_or_default();
            state.cursor.set_char_range(Some(all));
            TextEdit::store_state(ui.ctx(), field.id, state);
        }
        let ready = !self.text.trim().is_empty();
        let (cancel, confirm) = buttons(ui, |ui| {
            let cancel = plain_button(ui, tr("Cancel"), true);
            (cancel, primary_button(ui, t, button, ready))
        });
        let enter = !cancel.has_focus()
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
            && ready;
        if enter || confirm.clicked() {
            let name = self.text.trim().to_owned();
            match &self.what {
                Named::New(s) | Named::Search(s) => {
                    let search = SavedSearch { name, ..s.clone() };
                    save(app, search);
                }
                Named::Tag(tag) => super::tags::rename(app, *tag, &name),
            }
            return true;
        }
        cancel.clicked()
    }
}
