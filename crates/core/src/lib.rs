//! Platform-neutral model of the file explorer: data types and pure logic only.
//! Nothing in this crate touches the shell or blocks on slow I/O (settings load/save excepted).
pub mod cancel;
pub mod compare;
pub mod date;
pub mod entry;
pub mod format;
pub mod history;
pub mod i18n;
pub mod kind;
pub mod location;
mod natural;
pub mod ops;
pub mod query;
pub mod rename;
pub mod selection;
pub mod server;
pub mod settings;
pub mod tags;
pub mod text;
pub mod undo;
pub mod view;
mod wildcard;

#[cfg(test)]
mod testutil;

pub use cancel::CancelToken;
pub use entry::{Entry, RecycleInfo};
pub use kind::FileKind;
pub use location::Location;
