//! Fast file-system engine. Every function here is blocking and meant for worker threads.
pub mod archive;
mod checksum;
pub mod compare;
pub mod content_index;
pub mod duplicates;
#[cfg_attr(not(windows), path = "index/none.rs")]
pub mod index;
pub mod list;
pub mod map;
pub mod preview;
pub mod search;
pub mod size;
mod text;
pub mod usage;
pub mod watch;

mod content;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod overlapped;
mod read;
mod walk;
#[cfg(windows)]
mod win;

#[cfg(test)]
mod bench;
#[cfg(test)]
mod testing;
