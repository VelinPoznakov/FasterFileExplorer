//! What the functions of this crate take and return, the same on every system.
use fx_core::ops::{TrashItem, TrashTimes};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileClip {
    pub paths: Vec<PathBuf>,
    /// Cut (move on paste) rather than copied: the state of the clipboard (`sequence`) that `finish_cut` has to be told
    /// afterwards.
    pub cut: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuTarget {
    /// All in the same folder.
    Items(Vec<PathBuf>),
    /// Folder background (New, Paste, third-party background entries).
    Background(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuResult {
    Dismissed,
    /// The user chose "Rename": the UI starts its own inline rename.
    Rename,
    /// Canonical verb if known ("cut", "copy", "delete", "properties", ...). Already executed by the shell.
    Invoked(Option<String>),
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropAction {
    None,
    Copy,
    Move,
    Link,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragResult {
    /// The target performed (or accepted) this action. Never delete the sources afterwards: the target did what was needed.
    Dropped(DropAction),
    Cancelled,
    /// The pointer came back over our own window with the button still down: OLE drag was ended, continue the internal drag.
    ReturnedToWindow,
    /// macOS: the system goes on with the drag, and `DropEvent::Ended` tells how it ended.
    HandedOver,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DropEvent {
    /// Files from another program entered. Positions are physical client pixels.
    Enter {
        paths: Vec<PathBuf>,
        x: i32,
        y: i32,
    },
    Over {
        x: i32,
        y: i32,
    },
    Leave,
    /// `action` is the action that was displayed when released.
    Drop {
        paths: Vec<PathBuf>,
        x: i32,
        y: i32,
        action: DropAction,
    },
    /// macOS: a drag that was handed over ended in another program, which did this.
    Ended {
        paths: Vec<PathBuf>,
        action: DropAction,
    },
}

/// Gets the state of Ctrl, Shift and Alt.
pub type Decide = Arc<dyn Fn(bool, bool, bool) -> DropAction + Send + Sync>;

/// What to draw. Doubles as the cache key on the UI side.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ImageKey {
    /// Generic icon of a file type; `ext` lower-case, "" = unknown file. No file access.
    Ext {
        ext: String,
        px: u32,
    },
    /// Generic folder.
    Folder {
        px: u32,
    },
    /// Icon specific to this item (exe, lnk, ico, url, drives, special/customised folders).
    Item {
        path: PathBuf,
        px: u32,
    },
    /// Content thumbnail, for the types of `thumbnail::is_supported`; `None` for all others, for files that are only in
    /// the cloud, and with `cached_only`. `stamp` = modified time, only to invalidate caches.
    Thumb {
        path: PathBuf,
        px: u32,
        stamp: u64,
        cached_only: bool,
    },
    ThisPc {
        px: u32,
    },
    RecycleBin {
        px: u32,
        full: bool,
    },
    Network {
        px: u32,
    },
}

/// Premultiplied RGBA, tightly packed, top-down.
#[derive(Clone, Debug)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// Localised display name.
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    RamDisk,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// "C:\\" or "/Volumes/Backup"
    pub root: PathBuf,
    /// "Windows (C:)" or "Backup"
    pub name: String,
    pub kind: DriveKind,
    pub file_system: String,
    /// 0 when no medium / unreachable.
    pub total: u64,
    pub free: u64,
    /// The user can take it off, or disconnect it, after telling the system.
    pub ejectable: bool,
}

/// A program that can open an item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// As the Finder shows it.
    pub name: String,
    pub path: PathBuf,
    /// The one that a double click starts.
    pub is_default: bool,
}

/// What is in the Trash of macOS.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trash {
    pub items: Vec<TrashItem>,
    /// Of everything in it.
    pub bytes: u64,
    /// Also of what is inside of the items.
    pub seen: Arc<TrashTimes>,
}

/// The entry "Open in Faster File Explorer" in the menu of Windows Explorer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Off,
    /// Starts this program.
    On,
    /// Starts another copy of the program, or one that is gone.
    Other(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
    #[default]
    None,
    /// Something is going on, but nobody knows for how long.
    Unknown,
    Percent(u8),
    /// Nothing goes on until the user does something.
    Waiting(u8),
}
