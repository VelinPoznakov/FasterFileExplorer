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
