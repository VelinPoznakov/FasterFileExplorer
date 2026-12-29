//! Status bar: counts, sizes, search progress, free space and quick view switches.
use super::icons::Icon;
use super::toolbar::{self, VIEW_MODES};
use super::widgets::{self, IconButton};
use crate::Action;
use crate::state::{App, LoadState, Pane};
use eframe::egui::{self, Ui, vec2};
use fx_core::format;
use fx_core::view::ViewMode;

pub fn plural(n: usize, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        format::count(n as u64),
        if n == 1 { one } else { many }
    )
}

fn items_text(pane: &Pane) -> String {
    match &pane.load {
        LoadState::Loading if pane.entries.is_empty() => return "Loading...".into(),
        LoadState::Failed(_) => return "Not available".into(),
        _ => {}
    }
    let shown = pane.view.order.len();
    let text = plural(shown, "item", "items");
    if pane.filter.is_empty() {
        text
    } else {
        format!("{text} found")
    }
}

fn selection_text(pane: &Pane) -> Option<String> {
    let n = pane.selection.len();
    if n == 0 {
        return None;
    }
    let text = plural(n, "item selected", "items selected");
    Some(if pane.selected_bytes > 0 {
        format!("{text}, {}", format::size(pane.selected_bytes))
    } else {
        text
    })
}

const ICON_SIZES: [ViewMode; 4] = [
    ViewMode::Small,
    ViewMode::Medium,
    ViewMode::Large,
    ViewMode::ExtraLarge,
];

pub fn show(ui: &mut Ui, app: &mut App) {
    let t = app.chrome.theme;
    let frame = egui::Frame::new()
        .fill(t.bg)
        .inner_margin(egui::Margin::symmetric(12, 0));
    egui::Panel::bottom("chrome-status")
        .exact_size(26.0)
        .resizable(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let list = toolbar::can(app).list;
                let mut texts = Vec::new();
                if list {
                    let pane = app.pane();
                    texts.push(items_text(pane));
                    texts.extend(selection_text(pane));
                    if pane.searching {
                        texts.push(format!(
                            "Searching, {} scanned",
                            format::count(pane.scanned)
                        ));
                    }
                }
                let wide = ui.available_width() > 520.0;
                if let Some(d) = app
                    .pane()
                    .location()
                    .folder()
                    .and_then(|p| app.chrome.places.drive_of(p))
                    .filter(|d| wide && d.total > 0)
                {
                    texts.push(format!("{} free", format::size(d.free)));
                }
                let controls = if list { 190.0 } else { 0.0 };
                for (n, text) in texts.iter().enumerate() {
                    let room = ui.available_width() - controls;
                    if room < 40.0 {
                        break;
                    }
                    if n > 0 {
                        ui.label(egui::RichText::new("|").small().color(t.border));
                    }
                    let label =
                        egui::Label::new(egui::RichText::new(text).small().color(t.text_dim))
                            .truncate();
                    let width = widgets::text_width(ui, text, widgets::small(ui)).min(room) + 2.0;
                    ui.allocate_ui(vec2(width, 20.0), |ui| ui.add(label));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let running = app.ops.len();
                    if running > 0 && !app.chrome.ops_panel.is_open() {
                        let text = plural(running, "operation running", "operations running");
                        if widgets::chip(ui, &t, &text, "Show progress").clicked() {
                            app.chrome.ops_panel.set_open(true);
                        }
                    }
                    if list {
                        view_switches(ui, app);
                    }
                });
            });
        });
}

fn view_switches(ui: &mut Ui, app: &mut App) {
    let t = app.chrome.theme;
    let now = app.pane().folder_view.mode;
    for (mode, icon) in [
        (ViewMode::Large, Icon::View),
        (ViewMode::Tiles, Icon::Tiles),
        (ViewMode::Details, Icon::Details),
    ] {
        let label = VIEW_MODES
            .iter()
            .find(|(m, ..)| *m == mode)
            .map_or("", |(_, l, _)| *l);
        if IconButton::new(icon, label)
            .selected(now == mode)
            .size(22.0)
            .show(ui, &t)
            .clicked()
        {
            app.push(Action::SetViewMode(mode));
        }
    }
    if let Some(at) = ICON_SIZES.iter().position(|m| *m == now)
        && ui.available_width() > 110.0
    {
        let mut size = at;
        ui.spacing_mut().slider_width = 80.0;
        let slider = egui::Slider::new(&mut size, 0..=ICON_SIZES.len() - 1).show_value(false);
        let resp = ui.add(slider).on_hover_text("Icon size");
        resp.widget_info(|| egui::WidgetInfo::slider(true, size as f64, "Icon size"));
        widgets::note_focus(&resp);
        if size != at {
            app.push(Action::SetViewMode(ICON_SIZES[size]));
        }
    }
}
