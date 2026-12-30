//! Status bar: counts, sizes, search progress, free space and the size of icons.
use super::toolbar;
use super::widgets;
use crate::Action;
use crate::state::{App, LoadState, Pane};
use eframe::egui::{self, Ui};
use fx_core::format;
use fx_core::i18n::{tr, trf, trn};
use fx_core::view::ViewMode;

fn items_text(pane: &Pane) -> String {
    match &pane.load {
        LoadState::Loading if pane.entries.is_empty() => return tr("Loading...").into(),
        LoadState::Failed(_) => return tr("Not available").into(),
        _ => {}
    }
    let shown = pane.view.order.len() as u64;
    if pane.filter.is_empty() {
        trn(shown, "{n} item", "{n} items", &[])
    } else {
        trn(shown, "{n} item found", "{n} items found", &[])
    }
}

fn selection_text(pane: &Pane) -> Option<String> {
    let n = pane.selection.len() as u64;
    if n == 0 {
        return None;
    }
    Some(if pane.selected_bytes > 0 {
        trn(
            n,
            "{n} selected, {size}",
            "{n} selected, {size}",
            &[("size", &format::size(pane.selected_bytes))],
        )
    } else {
        trn(n, "{n} selected", "{n} selected", &[])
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
        .inner_margin(egui::Margin::symmetric(18, 0));
    egui::Panel::bottom("chrome-status")
        .exact_size(if app.settings.compact { 26.0 } else { 32.0 })
        .resizable(false)
        .frame(frame)
        .show(ui, |ui| {
            // The right side first: it knows how much it needs, the left side takes what is left.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let faint = |text: &str| egui::RichText::new(text).small().color(t.text_faint);
                let list = toolbar::can(app).list;
                let free = app
                    .pane()
                    .location()
                    .folder()
                    .and_then(|p| app.chrome.places.drive_of(p))
                    .filter(|d| d.total > 0)
                    .map(|d| trf("{size} free", &[("size", &format::size(d.free))]));
                if let Some(free) = free.filter(|_| ui.available_width() > 300.0) {
                    ui.label(faint(&free));
                }
                if list {
                    size_slider(ui, app);
                }
                let running = app.ops.len();
                if running > 0 && !app.chrome.ops_panel.is_open() {
                    let text = trn(
                        running as u64,
                        "{n} operation running",
                        "{n} operations running",
                        &[],
                    );
                    if widgets::chip(ui, &t, &text, tr("Show progress")).clicked() {
                        app.chrome.ops_panel.set_open(true);
                    }
                }
                if !list {
                    return;
                }
                let pane = app.pane();
                let mut text = items_text(pane);
                if let Some(selected) = selection_text(pane) {
                    text = format!("{text}  \u{b7}  {selected}");
                }
                if pane.searching {
                    let scanned = trf(
                        "Searching, {n} scanned",
                        &[("n", &format::count(pane.scanned))],
                    );
                    text = format!("{text}  \u{b7}  {scanned}");
                }
                let unread = (pane.unread > 0).then(|| {
                    trn(
                        pane.unread,
                        "{n} folder could not be read",
                        "{n} folders could not be read",
                        &[],
                    )
                });
                if let Some(unread) = &unread {
                    text = format!("{text}  \u{b7}  {unread}");
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let label = ui.add(egui::Label::new(faint(&text)).truncate());
                    if unread.is_some() {
                        label.on_hover_text(tr(
                            "You have no permission to look into them, so there may be more results.",
                        ));
                    }
                });
            });
        });
}

/// Size of the icons, while icons are shown.
fn size_slider(ui: &mut Ui, app: &mut App) {
    let now = app.pane().folder_view.mode;
    let Some(at) = ICON_SIZES.iter().position(|m| *m == now) else {
        return;
    };
    if ui.available_width() < 260.0 {
        return;
    }
    let mut size = at;
    ui.spacing_mut().slider_width = 90.0;
    ui.spacing_mut().interact_size.y = 14.0;
    let slider = egui::Slider::new(&mut size, 0..=ICON_SIZES.len() - 1)
        .show_value(false)
        .trailing_fill(true)
        .handle_shape(egui::style::HandleShape::Circle);
    let resp = ui.add(slider).on_hover_text(tr("Icon size"));
    resp.widget_info(|| egui::WidgetInfo::slider(true, size as f64, tr("Icon size")));
    widgets::note_focus(&resp);
    if size != at {
        app.push(Action::SetViewMode(ICON_SIZES[size]));
    }
}
