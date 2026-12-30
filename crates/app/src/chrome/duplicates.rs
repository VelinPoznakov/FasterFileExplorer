//! Files with the same content.
use super::tools::Tool;
use crate::state::App;

pub fn open(_app: &App) -> Option<Box<dyn Tool>> {
    None
}
