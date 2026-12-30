//! User interface. Ownership of modules:
//! * `panes` - everything inside a file pane: loading, watching, searching, views, selection, inline rename, drag & drop,
//!   and execution of file/navigation actions.
//! * `chrome` - everything around it: tabs, toolbar, address bar, sidebar, side pane, status bar, menus, dialogs, palette,
//!   settings, operation panel, toasts, theme and global shortcuts.
//! * `state` / `action` / this file - the contract between them.
pub mod action;
pub mod chrome;
pub mod kinds;
mod links;
#[cfg(test)]
mod monkey;
mod native;
pub mod panes;
pub mod pictures;
pub mod state;

pub use action::Action;
pub use state::App;

use eframe::egui;
use fx_core::i18n::trf;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::path::PathBuf;

/// Name of the product.
pub const NAME: &str = "Faster File Explorer";

/// %APPDATA%\FasterFileExplorer\settings.json
pub fn settings_file() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| {
        PathBuf::from(d)
            .join("FasterFileExplorer")
            .join("settings.json")
    })
}

pub fn run(args: Vec<std::ffi::OsString>) {
    if let Some(code) = fx_shell::helper::run_if_requested(&args) {
        std::process::exit(code);
    }
    // Before settings, COM or a window: another version may take over.
    let notice = match fx_update::at_start(&args) {
        fx_update::Start::Continue(notice) => notice,
        fx_update::Start::Exit => return,
    };
    if let Err(e) = fx_shell::init_ui_thread() {
        eprintln!("OLE initialisation failed: {e}");
    }
    let file = settings_file();
    let settings = file
        .as_deref()
        .map(fx_core::settings::Settings::load)
        .unwrap_or_default();
    chrome::set_language(&settings);
    let startup = state::Startup::begin(&settings, &args);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(NAME)
        .with_min_inner_size([560.0, 360.0])
        .with_inner_size([1180.0, 740.0])
        .with_drag_and_drop(false);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }
    if let Some((x, y, w, h, max)) = settings.window {
        // The monitor it was on may be gone.
        viewport = match fx_shell::system::visible_window_rect(x, y, w, h) {
            Some((x, y, w, h)) => viewport.with_position([x, y]).with_inner_size([w, h]),
            None => viewport,
        }
        .with_maximized(max);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        // egui-winit swallows Ctrl+V when the clipboard holds only files; `chrome::shortcuts` handles these keys itself.
        clipboard_shortcuts: false,
        ..Default::default()
    };
    let result = eframe::run_native(
        NAME,
        options,
        Box::new(move |cc| {
            let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
                Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
                _ => 0,
            };
            let mut app = App::start(&cc.egui_ctx, settings, file, hwnd, startup);
            app.update_notice = notice;
            Ok(Box::new(app))
        }),
    );
    if let Err(e) = result {
        fx_shell::system::fatal_message(&trf(
            "{name} could not start:\n{error}",
            &[("name", &NAME), ("error", &e)],
        ));
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frame(ui);
    }
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown();
    }
}

impl App {
    /// One complete UI pass. Also the entry point for headless tests (egui_kittest).
    pub fn frame(&mut self, ui: &mut egui::Ui) {
        self.pump(ui.ctx());
        chrome::shortcuts(ui, self);
        chrome::sidebar(ui, self);
        chrome::top(ui, self);
        chrome::status_bar(ui, self);
        chrome::side_pane(ui, self);
        egui::CentralPanel::no_frame().show(ui, |ui| {
            if chrome::is_start_page(self) {
                chrome::start_page(ui, self)
            } else {
                panes::show(ui, self)
            }
        });
        panes::drag_overlay(ui, self);
        chrome::overlays(ui, self);
        self.dispatch(ui.ctx());
    }

    /// Collect results of background work.
    fn pump(&mut self, ctx: &egui::Context) {
        self.images.pump(ctx);
        panes::pump(ctx, self);
        chrome::pump(ctx, self);
    }

    fn dispatch(&mut self, ctx: &egui::Context) {
        // Actions may enqueue follow-ups; bounded so that a cycle can never hang the UI.
        for _ in 0..16 {
            if self.actions.is_empty() {
                return;
            }
            for action in std::mem::take(&mut self.actions) {
                #[cfg(test)]
                if !monkey::allows(self, &action) {
                    continue;
                }
                if let Some(action) = panes::handle(ctx, self, action) {
                    chrome::handle(ctx, self, action);
                }
            }
        }
        if !self.actions.is_empty() {
            ctx.request_repaint();
        }
    }
}
