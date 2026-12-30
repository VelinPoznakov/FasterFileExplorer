//! What takes up the space on a drive or in a folder.
use super::tools::Tool;
use crate::state::App;

pub fn open(_app: &App) -> Option<Box<dyn Tool>> {
    None
}
