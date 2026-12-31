use fx_core::Location;
use fx_core::ops::{OpOutcome, OpRequest};
use fx_core::settings::{SavedSearch, SidePane, ThemeChoice};
use fx_core::tags::Tag;
use fx_core::view::{Column, GroupBy, ViewMode};
use fx_shell::drag::DropAction;
use std::path::PathBuf;

/// Everything the user can do. UI code only pushes actions (`app.push(..)`); they run after the frame is built.
/// Unless stated otherwise an action applies to the active pane and its selection.
#[derive(Clone, Debug)]
pub enum Action {
    // ---- handled by `panes` ----
    Navigate(Location),
    /// Open in a new tab (`activate`: switch to it).
    NavigateNewTab(Location, bool),
    /// Navigate, then select this item name.
    Reveal(PathBuf),
    Back,
    Forward,
    HistoryJump(isize),
    Up,
    Refresh,
    /// Enter / double click: folders navigate, files open, archives browse.
    OpenSelection,
    OpenPath(PathBuf),
    OpenSelectionNewTab,
    OpenWith,
    RunAsAdmin,
    /// In the current folder (or the selected one).
    OpenTerminal,
    Properties,
    Cut,
    /// After `ConfirmPartial`.
    CutConfirmed(Vec<PathBuf>),
    Copy,
    /// Paste into the current folder.
    Paste,
    PasteShortcut,
    /// Full paths, one per line, on Windows in quotes.
    CopyPath,
    CopyTo(PathBuf),
    MoveTo(PathBuf),
    /// Items dropped on a folder.
    Drop {
        paths: Vec<PathBuf>,
        dest: PathBuf,
        action: DropAction,
    },
    Duplicate,
    /// Recycle; asks first if settings say so.
    Delete,
    /// Always asks.
    DeletePermanently,
    /// After confirmation.
    DeleteConfirmed {
        paths: Vec<PathBuf>,
        permanent: bool,
    },
    NewFolder,
    /// (default name) e.g. "New Text Document.txt"
    NewFile(String),
    CreateShortcut,
    /// Inline rename for one item, bulk rename dialog for several.
    Rename,
    /// Default .zip name derived from the selection.
    CompressToZip,
    /// Extract the selected archives into a sub-folder each / the items selected inside an archive.
    ExtractAll,
    RestoreSelection,
    RestoreAll,
    /// After confirmation.
    EmptyRecycleBinConfirmed,
    Undo,
    /// Undo this operation (`UndoEntry::id`), but only if it is still the newest one.
    UndoOperation(u64),
    /// Answer to `ConfirmUndo`.
    UndoConfirmed(bool),
    /// Show a temporary folder in which the user has left files.
    ShowKept(PathBuf),
    Redo,
    /// Start a raw request with an undo label.
    RunOp {
        label: String,
        request: OpRequest,
    },
    SelectAll,
    SelectNone,
    InvertSelection,
    SetViewMode(ViewMode),
    /// Same column again flips the direction; dates and sizes start with the newest and largest.
    SortBy(Column),
    SetSortDescending(bool),
    SetGroup(GroupBy),
    ToggleColumn(Column),
    AutoSizeColumns,
    /// Instant filter of the current folder; "" clears.
    SetFilter(String),
    /// Recursive search from the current folder; "" returns to the folder.
    Search(String),
    ToggleHiddenAttribute,
    /// Focus the file list so the arrow keys work.
    FocusPane,
    ToggleDualPane,
    SwitchPane,
    /// Fired by `panes` when an operation finished (toast etc. shown by `chrome`).
    OpFinished {
        label: String,
        outcome: OpOutcome,
        was_undo: bool,
        /// Id for `UndoOperation`, if this can be undone.
        undo: Option<u64>,
    },

    // ---- handled by `chrome` ----
    NewTab,
    CloseTab(usize),
    CloseOtherTabs(usize),
    ReopenClosedTab,
    ActivateTab(usize),
    NextTab,
    PrevTab,
    MoveTab {
        from: usize,
        to: usize,
    },
    DuplicateTab(usize),
    NewWindow,
    CloseWindow,
    FocusAddress,
    FocusSearch,
    ShowPalette,
    ShowSettings,
    ShowShortcuts,
    ShowBulkRename,
    ShowTool(ToolKind),
    ConfirmDelete {
        paths: Vec<PathBuf>,
        permanent: bool,
    },
    ConfirmEmptyRecycleBin,
    /// Everything was selected while the list was still growing: may `then` be done with the `count` items found so far?
    ConfirmPartial {
        verb: String,
        count: usize,
        then: Box<Action>,
    },
    /// A message with a button.
    Offer {
        text: String,
        button: String,
        action: Box<Action>,
    },
    /// Items have changed since the operation that is to be undone (or redone). Answer with `UndoConfirmed`.
    ConfirmUndo {
        label: String,
        redo: bool,
        changed: Vec<PathBuf>,
    },
    /// Our instant context menu at the pointer, for the current selection or the folder background.
    ContextMenu {
        pos: eframe::egui::Pos2,
        background: bool,
    },
    /// The native Windows menu with third-party entries.
    NativeMenu {
        pos: eframe::egui::Pos2,
        background: bool,
        extended: bool,
    },
    TogglePin(PathBuf),
    /// Asks for a name and keeps the search on display in the sidebar.
    SaveSearch,
    /// Asks for the new name.
    RenameSavedSearch(SavedSearch),
    RemoveSavedSearch(SavedSearch),
    /// Give the selected items this tag, or take it away if all have it.
    ToggleTag(Tag),
    /// Asks for the new name.
    RenameTag(Tag),
    /// There is nothing at these places any more.
    ForgetTags(Vec<PathBuf>),
    SetSidePane(SidePane),
    ToggleSidebar,
    SetTheme(ThemeChoice),
    ToggleShowHidden,
    ToggleShowExtensions,
    ToggleCheckboxes,
    ToggleFolderSizes,
    ToggleCompact,
    MapNetworkDrive,
    Eject(PathBuf),
    OpenInExplorer(String),
    Zoom(f32),
    Toast {
        text: String,
        error: bool,
    },
}

/// Dialogs that work on whole folders (`chrome::tools`). They start with the folder of the active pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    /// What takes up the space, as a picture.
    DriveMap,
    /// Files with the same content.
    Duplicates,
    /// Differences between two folders, and making them equal.
    Compare,
}
