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
#[cfg_attr(target_os = "macos", path = "native/macos.rs")]
mod native;
pub mod panes;
pub mod pictures;
pub mod state;
#[cfg(windows)]
mod window;

pub use action::Action;
pub use state::App;

use eframe::egui;
use fx_core::i18n::trf;
use fx_core::settings::Settings;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ffi::OsString;
use std::path::PathBuf;

/// Name of the product.
pub const NAME: &str = "Faster File Explorer";

/// `%APPDATA%\FasterFileExplorer\settings.json`; on macOS in `~/Library/Application Support`.
pub fn settings_file() -> Option<PathBuf> {
    #[cfg(windows)]
    let folder = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let folder = std::env::home_dir().map(|h| h.join("Library/Application Support"));
    folder.map(|d| d.join("FasterFileExplorer").join("settings.json"))
}

/// Hidden switches, to compare the ways of drawing and to get around a broken driver.
const OPENGL: &str = "--opengl";
const SOFTWARE: &str = "--software";

/// Everything the program needs for its state once there is a window.
struct Opening {
    settings: Settings,
    file: Option<PathBuf>,
    args: Vec<OsString>,
    startup: Option<state::Startup>,
    notice: Option<fx_update::Notice>,
}

impl Opening {
    /// Called again only if the first window could not be used.
    fn app(&mut self, ctx: &egui::Context, hwnd: isize) -> App {
        #[cfg(target_os = "macos")]
        self.opened_by_system(ctx);
        let startup = self
            .startup
            .take()
            .unwrap_or_else(|| state::Startup::begin(&self.settings, &self.args));
        let (settings, file) = (self.settings.clone(), self.file.clone());
        let mut app = App::start(ctx, settings, file, hwnd, startup);
        app.update_notice = self.notice.clone();
        app
    }

    /// Folders that were opened with the program take the place of those on the command line. macOS names them only now.
    #[cfg(target_os = "macos")]
    fn opened_by_system(&mut self, ctx: &egui::Context) {
        native::begin(ctx);
        let opened = native::take_opened();
        if !opened.is_empty() {
            self.args = opened.into_iter().map(Into::into).collect();
            self.startup = None;
        }
    }

    /// The same for eframe; `started` tells whether it got so far.
    fn creator<'a>(&'a mut self, started: &'a mut bool) -> eframe::AppCreator<'a> {
        Box::new(move |cc| {
            *started = true;
            let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
                Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
                Ok(RawWindowHandle::AppKit(h)) => h.ns_view.as_ptr() as isize,
                _ => 0,
            };
            Ok(Box::new(self.app(&cc.egui_ctx, hwnd)))
        })
    }
}

pub fn run(mut args: Vec<OsString>) {
    if let Some(code) = fx_shell::helper::run_if_requested(&args) {
        std::process::exit(code);
    }
    // Before settings, COM or a window: another version may take over.
    let notice = match fx_update::at_start(&args) {
        fx_update::Start::Continue(notice) => notice,
        fx_update::Start::Exit => return,
    };
    let mut switch = |name: &str| {
        let before = args.len();
        args.retain(|a| a != name);
        args.len() < before
    };
    let (opengl, software) = (switch(OPENGL), switch(SOFTWARE));
    #[cfg(windows)]
    let painter = (!opengl).then(|| window::Pending::begin(software));
    #[cfg(not(windows))]
    let _ = (opengl, software);
    if let Err(e) = fx_shell::init_ui_thread() {
        eprintln!("OLE initialisation failed: {e}");
    }
    let file = settings_file();
    let settings = file.as_deref().map(Settings::load).unwrap_or_default();
    chrome::set_language(&settings);
    chrome::indexing::begin(&settings);
    let mut opening = Opening {
        startup: Some(state::Startup::begin(&settings, &args)),
        settings,
        file,
        args,
        notice,
    };
    let viewport = viewport(&opening.settings);
    #[cfg(windows)]
    let result = match painter {
        Some(painter) => window::run(viewport, opening, painter),
        None => run_opengl(viewport, &mut opening),
    };
    #[cfg(not(windows))]
    let result = run_opengl(viewport, &mut opening);
    if let Err(e) = result {
        fx_shell::system::fatal_message(&trf(
            "{name} could not start:\n{error}",
            &[("name", &NAME), ("error", &e)],
        ));
    }
}

/// Size and place of the window.
fn viewport(settings: &Settings) -> egui::ViewportBuilder {
    let viewport = egui::ViewportBuilder::default()
        .with_title(NAME)
        .with_min_inner_size([560.0, 360.0])
        .with_inner_size([1180.0, 740.0])
        .with_drag_and_drop(false);
    let Some((x, y, w, h, max)) = settings.window else {
        return viewport;
    };
    // The monitor it was on may be gone.
    match fx_shell::system::visible_window_rect(x, y, w, h) {
        Some((x, y, w, h)) => viewport.with_position([x, y]).with_inner_size([w, h]),
        None => viewport,
    }
    .with_maximized(max)
}

fn opengl_options(mut viewport: egui::ViewportBuilder) -> eframe::NativeOptions {
    // On macOS the icon belongs to the app bundle, and an empty one here means to leave it alone.
    let icon = if cfg!(target_os = "macos") {
        Ok(egui::IconData::default())
    } else {
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
    };
    if let Ok(icon) = icon {
        viewport = viewport.with_icon(icon);
    }
    eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        // egui-winit swallows Ctrl+V when the clipboard holds only files; `chrome::shortcuts` handles these keys itself.
        clipboard_shortcuts: false,
        ..Default::default()
    }
}

/// The window of eframe: on other systems, and on Windows where Direct3D cannot be used.
fn run_opengl(
    viewport: egui::ViewportBuilder,
    opening: &mut Opening,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut started = false;
    let creator = opening.creator(&mut started);
    let options = opengl_options(viewport);
    #[cfg(not(target_os = "macos"))]
    let result = eframe::run_native(NAME, options, creator);
    #[cfg(target_os = "macos")]
    let result = native::run(NAME, options, creator);
    Ok(result?)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frame(ui);
    }
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // `ui` is not called then, and on macOS neither while other windows cover this one or the program is hidden.
        if ctx.input(|i| i.viewport().visible()) == Some(false) {
            self.frame_unseen(ctx);
        }
        // Without an answer, eframe closes the window.
        #[cfg(target_os = "macos")]
        chrome::close_request(ctx, self);
    }
    #[cfg(target_os = "macos")]
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        native::control_clicks(&mut input.events);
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
        #[cfg(target_os = "macos")]
        native::set_busy(chrome::is_working(self));
    }

    /// What goes on while the window cannot be seen: operations are completed, and those that wait for them begin. Messages are
    /// shown when it is back.
    pub fn frame_unseen(&mut self, ctx: &egui::Context) {
        panes::pump_operations(ctx, self);
        chrome::pump_tags(ctx, self);
        chrome::taskbar::pump(self);
        #[cfg(target_os = "macos")]
        native::set_busy(chrome::is_working(self));
    }

    /// Collect results of background work.
    fn pump(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        for path in native::take_opened() {
            chrome::open_in_new_tab(self, &path);
        }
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
