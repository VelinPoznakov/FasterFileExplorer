//! Search box: filters the current folder while typing, searches sub-folders on Enter, and explains the query syntax.
use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets;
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
use fx_core::i18n::{msg, tr, trf};
use fx_core::query::TAG_IN_BULGARIAN;
use fx_core::text::search_key;

pub fn field_id() -> Id {
    Id::unique("chrome-search-edit")
}

pub struct SearchBox {
    text: String,
    /// Pane and location `text` belongs to.
    of: Option<(u64, Location)>,
    pub sub_folders: bool,
    focus: bool,
    cursor_to_end: bool,
    popup: Option<Rect>,
}

impl Default for SearchBox {
    fn default() -> Self {
        Self {
            text: String::new(),
            of: None,
            sub_folders: true,
            focus: false,
            cursor_to_end: false,
            popup: None,
        }
    }
}

/// (text, explanation, complete: can be run right away)
const CHIPS: &[(&str, &str, bool)] = &[
    (
        "kind:image",
        msg("Pictures only; also video, audio, document, archive, code, folder"),
        true,
    ),
    ("kind:document", msg("Documents only"), true),
    (
        "size:>100mb",
        msg("Larger than 100 MB; also <1mb or 1mb..5mb"),
        true,
    ),
    ("date:today", msg("Modified today"), true),
    (
        "date:week",
        msg("Modified this week; also month, year, >2026-01-31"),
        true,
    ),
    ("is:folder", msg("Folders only; also file, hidden"), true),
    (
        "tag:red",
        msg("Everything with this tag, by its colour or name"),
        true,
    ),
    ("ext:", msg("By extension, for example ext:pdf,docx"), false),
    ("content:", msg("Files containing this text"), false),
    ("*.txt", msg("Wildcards match the whole name"), false),
    (
        "-",
        msg("A minus excludes, for example -kind:folder"),
        false,
    ),
];

/// Uses operators the instant filter does not know.
pub fn has_operators(text: &str) -> bool {
    text.split_whitespace().any(|word| {
        let word = word.trim_start_matches('-');
        let known = ["ext", "kind", "size", "date", "content", "is", "tag"];
        word.split_once(':').is_some_and(|(name, _)| {
            known.iter().any(|k| name.eq_ignore_ascii_case(k))
                || search_key(name) == TAG_IN_BULGARIAN
        })
    }) || text.contains('"')
        || text
            .split_whitespace()
            .any(|w| w.len() > 1 && w.starts_with('-'))
}

fn can_filter(loc: &Location) -> bool {
    matches!(
        loc,
        Location::Folder(_) | Location::RecycleBin | Location::Archive { .. }
    )
}

fn can_search(loc: &Location) -> bool {
    !matches!(loc, Location::RecycleBin | Location::Archive { .. })
}

pub fn focus(app: &mut App) {
    app.chrome.address.cancel();
    app.chrome.search.focus = true;
}

fn sync(app: &mut App) {
    let pane = app.pane();
    let now = (pane.id, pane.location().clone());
    if app.chrome.search.of.as_ref() != Some(&now) {
        let text = match &now.1 {
            Location::Search { query, .. } => query.clone(),
            _ => pane.filter.clone(),
        };
        app.chrome.search.text = text;
        app.chrome.search.of = Some(now);
    } else if pane.filter.is_empty() && !matches!(now.1, Location::Search { .. }) {
        // The filter was cleared elsewhere (Esc in the list, for example).
        let ctx = &app.ctx;
        let editing = ctx.memory(|m| m.has_focus(field_id()));
        if !editing && !has_operators(&app.chrome.search.text) && can_filter(&now.1) {
            app.chrome.search.text.clear();
        }
    }
}

fn typed(app: &mut App) {
    let loc = app.pane().location().clone();
    let text = app.chrome.search.text.clone();
    if can_filter(&loc) {
        let filter = if can_search(&loc) && has_operators(&text) {
            String::new()
        } else {
            text
        };
        if app.pane().filter != filter {
            app.push(Action::SetFilter(filter));
        }
    } else if text.is_empty() && matches!(loc, Location::Search { .. }) {
        app.push(Action::Search(String::new()));
    }
}

fn run(app: &mut App) {
    let loc = app.pane().location().clone();
    let text = app.chrome.search.text.trim().to_owned();
    let wanted = app.chrome.search.sub_folders || has_operators(&text) || !can_filter(&loc);
    if can_search(&loc) && wanted && !text.is_empty() {
        app.push(Action::Search(text));
    }
    app.push(Action::FocusPane);
}

fn clear(app: &mut App) {
    app.chrome.search.text.clear();
    typed(app);
}

pub fn show(ui: &mut Ui, app: &mut App, rect: Rect) {
    sync(app);
    let t = app.chrome.theme;
    let id = field_id();
    let loc = app.pane().location().clone();
    let focused = ui.memory(|m| m.has_focus(id));
    let key = |k: Key| focused && ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
    let (enter, down) = (key(Key::Enter), key(Key::ArrowDown));
    let escape =
        ui.memory(|m| m.had_focus_last_frame(id)) && ui.input(|i| i.key_pressed(Key::Escape));

    super::nav::paint_field(ui, &t, rect, focused);
    icons::paint(
        ui.painter(),
        pos2(rect.left() + 21.0, rect.center().y),
        Icon::Search,
        13.0,
        t.text_faint,
    );

    let mut search = std::mem::take(&mut app.chrome.search);
    let ctx = ui.ctx().clone();
    if search.cursor_to_end || search.focus {
        let mut state = TextEdit::load_state(&ctx, id).unwrap_or_default();
        let end = CCursor::new(search.text.chars().count());
        let start = if search.focus { CCursor::new(0) } else { end };
        state
            .cursor
            .set_char_range(Some(CCursorRange::two(start, end)));
        TextEdit::store_state(&ctx, id, state);
        ui.memory_mut(|m| m.request_focus(id));
        search.focus = false;
        search.cursor_to_end = false;
    }
    let has_text = !search.text.is_empty();
    let right = if has_text { 34.0 } else { 14.0 };
    let inner = Rect::from_min_max(
        pos2(rect.left() + 36.0, rect.top() + 2.0),
        pos2(rect.right() - right, rect.bottom() - 2.0),
    );
    let hint = match &loc {
        Location::Folder(_) | Location::Archive { .. } => {
            let name = app.chrome.places.name_of(&loc);
            trf("Search {folder}", &[("folder", &name)])
        }
        Location::Search { .. } => tr("Search").into(),
        Location::RecycleBin => tr("Filter Recycle Bin").into(),
        _ => tr("Search all drives").into(),
    };
    // Half a sentence helps nobody.
    let fits = widgets::text_width(ui, &hint, widgets::body(ui)) <= inner.width();
    let hint = if fits { hint } else { tr("Search").into() };
    let field = TextEdit::singleline(&mut search.text)
        .id(id)
        .frame(egui::Frame::NONE)
        .background_color(egui::Color32::TRANSPARENT)
        .margin(egui::Margin::ZERO)
        .align(egui::Align2::LEFT_CENTER)
        .desired_width(inner.width().max(1.0))
        .hint_text(egui::RichText::new(hint).color(t.text_faint));
    let resp = ui.place(inner, field);
    resp.widget_info(|| egui::WidgetInfo::labeled(Role::SearchInput, true, tr("Search")));
    app.chrome.search = search;

    if resp.changed() {
        typed(app);
    }
    if has_text {
        let r = Rect::from_center_size(
            pos2(rect.right() - 18.0, rect.center().y),
            egui::Vec2::splat(20.0),
        );
        let x = ui.interact(r, Id::unique("search-clear"), Sense::click());
        widgets::paint_round(ui, &t, r, &x, false);
        icons::paint(ui.painter(), r.center(), Icon::Close, 9.0, t.text_dim);
        widgets::describe(&x, Role::Button, tr("Clear search"));
        if x.clicked() {
            clear(app);
        }
    }

    if escape {
        if app.chrome.search.text.is_empty() || !can_filter(&loc) {
            app.push(Action::FocusPane);
        } else {
            clear(app);
            resp.request_focus();
        }
    } else if enter {
        run(app);
    } else if down {
        app.push(Action::FocusPane);
    }

    let popup = app.chrome.search.popup;
    let on_popup = popup
        .is_some_and(|r| ctx.input(|i| i.pointer.interact_pos().is_some_and(|p| r.contains(p))));
    if (resp.has_focus() || on_popup) && !enter && can_search(&loc) {
        help(ui, app, &t, rect, &loc);
    } else {
        app.chrome.search.popup = None;
    }
}

fn help(ui: &Ui, app: &mut App, t: &Theme, anchor: Rect, loc: &Location) {
    let shown = Popup::new(
        Id::unique("chrome-search-help"),
        ui.ctx().clone(),
        anchor,
        ui.layer_id(),
    )
    .close_behavior(PopupCloseBehavior::IgnoreClicks)
    .align(egui::RectAlign::BOTTOM_END)
    .gap(6.0)
    .width(320.0)
    .show(|ui| {
        ui.set_width(320.0);
        if can_filter(loc) {
            widgets::check(
                ui,
                t,
                &mut app.chrome.search.sub_folders,
                tr("Search subfolders with Enter"),
            );
        }
        widgets::dim(ui, t, tr("Narrow the search:"));
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        let mut picked = None;
        ui.horizontal_wrapped(|ui| {
            for (text, tip, complete) in CHIPS {
                if widgets::chip(ui, t, text, tip).clicked() {
                    picked = Some((*text, *complete));
                }
            }
        });
        picked
    });
    let Some(shown) = shown else { return };
    app.chrome.search.popup = Some(shown.response.rect);
    if let Some((text, complete)) = shown.inner {
        let s = &mut app.chrome.search;
        if !s.text.is_empty() && !s.text.ends_with([' ', '-']) {
            s.text.push(' ');
        }
        s.text.push_str(text);
        s.cursor_to_end = true;
        if complete {
            s.text.push(' ');
            app.push(Action::Search(app.chrome.search.text.trim().to_owned()));
        } else {
            typed(app);
        }
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operators_are_recognised() {
        for text in [
            "kind:image",
            "foo SIZE:>1mb",
            "-draft",
            "\"two words\"",
            "-ext:rs",
        ] {
            assert!(has_operators(text), "{text}");
        }
        for text in ["", "holiday photos", "*.txt", "a-b", "-", "это:тест", "c:"] {
            assert!(!has_operators(text), "{text}");
        }
    }

    #[test]
    fn chips_parse_as_advertised() {
        for (text, _, complete) in CHIPS {
            if *complete {
                assert!(has_operators(text), "{text}");
                let q = fx_core::query::Query::parse(text, fx_core::format::now_filetime(), 0);
                assert!(
                    q.terms
                        .iter()
                        .all(|t| !matches!(t.matcher, fx_core::query::Matcher::Contains(_))),
                    "{text}"
                );
            }
        }
    }
}
