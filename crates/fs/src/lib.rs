//! Fast file-system engine. Every function here is blocking and meant for worker threads.
pub mod archive;
pub mod list;
pub mod map;
pub mod preview;
pub mod search;
pub mod size;
mod text;
pub mod watch;

mod content;
mod overlapped;
mod walk;
mod win;

#[cfg(test)]
mod bench;
#[cfg(test)]
mod testing;
