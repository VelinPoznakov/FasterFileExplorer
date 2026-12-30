//! What the window is told about updates.
use crate::manifest::Version;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing known yet.
    Idle,
    Checking,
    Downloading {
        version: Version,
        percent: u8,
    },
    Done(Outcome),
}

/// The one message that is worth interrupting the user for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByHand {
    pub version: Version,
    pub obstacle: Obstacle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    UpToDate,
    /// Downloaded and checked; installed at the next start.
    Ready(Version),
    /// Not downloaded, because the connection is metered or automatic updates are off.
    Available {
        version: Version,
        size: u64,
    },
    /// There is one, but it did not start here.
    Refused(Version),
    /// There is one, but it has to be fetched by hand.
    ByHand(Version, Obstacle),
    /// Another window is at it.
    Busy,
    Cancelled,
    Unavailable(Inactive),
    /// For the settings; nobody is interrupted because of it.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Obstacle {
    /// The program is too old to change over by itself.
    TooOld,
    /// The user may not change files where the program is.
    NotWritable,
    /// A file that is not ours has a name we need.
    InTheWay(PathBuf),
}

/// Why this program does not update itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inactive {
    /// No key was embedded when it was built.
    NotSetUp,
    /// Built for development.
    Development,
    /// Runs with administrator rights: files that any program of the user can change must not decide what runs with them.
    Elevated,
    /// On a network drive.
    Network,
    /// Reached through a symbolic link, or a leftover of an update that was started by hand.
    Place,
    /// Windows does not tell where the program or the user's folder is.
    Unknown,
}

/// What the window should tell the user after the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Updated {
        version: String,
        notes: Vec<String>,
    },
    /// The new version did not work; this one is running again.
    RolledBack {
        failed: String,
    },
}

/// What to do with this start of the program.
#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    Continue(Option<Notice>),
    /// Another version has taken over.
    Exit,
}
