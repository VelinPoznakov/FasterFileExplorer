//! Dialogs that work on whole folders. Each is a module of its own; here they are only opened.
use super::theme::Theme;
use super::{compare, drive_map, duplicates};
use crate::action::ToolKind;
use crate::state::App;
use eframe::egui::Ui;
use fx_core::ops::OpOutcome;

pub trait Tool {
    /// As wide as it would like to be.
    fn width(&self) -> f32;
    /// One frame, everything between the edges of the dialog. `fresh`: the first one. Returns whether it is to be closed;
    /// the Escape key does that as well. Background work stops when the tool is dropped.
    fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> bool;
    /// An operation has ended while the tool is open, even if a question is covering it.
    fn op_finished(&mut self, _outcome: &OpOutcome) {}
}

/// `None` where the tool has nothing to work on.
pub fn open(app: &App, kind: ToolKind) -> Option<Box<dyn Tool>> {
    match kind {
        ToolKind::DriveMap => drive_map::open(app),
        ToolKind::Duplicates => duplicates::open(app),
        ToolKind::Compare => compare::open(app),
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use egui_kittest::Harness;

    /// A tool without the rest of the program, so that nothing it asks for is done: see `actions`.
    pub struct Bench {
        pub tool: Box<dyn Tool>,
        app: Option<App>,
        frames: u32,
        pub closed: bool,
    }

    impl Bench {
        pub fn actions(&self) -> &[crate::Action] {
            &self.app.as_ref().unwrap().actions
        }
    }

    pub fn show(tool: impl Tool + 'static) -> Harness<'static, Bench> {
        let bench = Bench {
            tool: Box::new(tool),
            app: None,
            frames: 0,
            closed: false,
        };
        let mut ui = Harness::builder().build_ui_state(
            |ui, bench: &mut Bench| {
                let app = bench.app.get_or_insert_with(|| {
                    App::new(ui.ctx(), Default::default(), None, 0, Vec::new())
                });
                if !bench.closed {
                    let theme = app.chrome.theme;
                    bench.closed = bench.tool.show(ui, app, &theme, bench.frames == 0);
                    bench.frames += 1;
                }
            },
            bench,
        );
        ui.run_steps(3);
        ui
    }
}
