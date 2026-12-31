//! Command bar, and the New / Sort / Group / View menus it shares with the context menu.
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{
    GROUP_PAD, IconButton, Mark, MenuItem, TextButton, drop_down, group, menu_separator, segments,
    segments_width,
};
use crate::Action;
use crate::action::ToolKind;
use crate::state::{App, LoadState};
use eframe::egui::{self, Ui};
use fx_core::Location;
use fx_core::i18n::{msg, tr, trf};
use fx_core::location::is_archive;
use fx_core::settings::{SidePane, ThemeChoice};
use fx_core::view::{Column, GroupBy, ViewMode};
use std::path::Path;

/// What can be done right now with the active pane and its selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Can {
    pub items: usize,
    /// The pane shows a file list rather than a start page.
    pub list: bool,
    /// New items can be created in / pasted into the current place.
    pub create: bool,
    pub paste: bool,
    pub copy: bool,
    /// The selection consists of items on disk.
    pub disk: bool,
    pub cut: bool,
    pub rename: bool,
    pub delete: bool,
    /// Recycle Bin.
    pub bin: bool,
    pub archive: bool,
    /// Selected archives, or items inside an archive.
    pub extract: bool,
    /// Letter of the removable drive the pane is on.
    pub eject: bool,
}

pub fn can(app: &App) -> Can {
    let pane = app.pane();
    let loc = pane.location();
    let items = pane.selection.len();
    let any = items > 0;
    let on_disk = matches!(loc, Location::Folder(_) | Location::Search { .. });
    let archive = matches!(loc, Location::Archive { .. });
    let archives = any
        && on_disk
        && pane.selection.iter().all(|i| {
            pane.entries
                .get(i as usize)
                .is_some_and(|e| !e.is_dir() && is_archive(Path::new(&*e.name)))
        });
    // Nothing can be put into a folder that could not be opened.
    let folder = matches!(loc, Location::Folder(_)) && !matches!(pane.load, LoadState::Failed(_));
    let bin = matches!(loc, Location::RecycleBin);
    Can {
        items,
        list: on_disk || archive || bin,
        create: folder,
        paste: folder && app.chrome.can_paste,
        // Items of an archive are extracted when pasted.
        copy: any && (on_disk || archive),
        disk: any && on_disk,
        cut: any && on_disk,
        rename: any && on_disk,
        delete: any && (on_disk || bin),
        bin,
        archive,
        extract: archives || archive,
        eject: loc.folder().is_some_and(|p| ejectable(app, p)),
    }
}

/// Not possible on macOS yet.
pub fn ejectable(app: &App, path: &std::path::Path) -> bool {
    use fx_shell::places::DriveKind::{Optical, Removable};
    app.chrome
        .places
        .drive_of(path)
        .is_some_and(|d| cfg!(windows) && matches!(d.kind, Removable | Optical))
}

/// One button of the command row; appears in the More menu when there is no room for it.
struct Item {
    icon: Icon,
    label: &'static str,
    shortcut: &'static str,
    enabled: bool,
    action: Action,
}

fn item(
    icon: Icon,
    label: &'static str,
    shortcut: &'static str,
    enabled: bool,
    action: Action,
) -> Item {
    Item {
        icon,
        label,
        shortcut,
        enabled,
        action,
    }
}

/// What stands together: it is shown or folded away as a whole.
enum Block {
    /// The blue button with the menu for new items.
    New,
    /// Glyphs on a common round background.
    Group(Vec<Item>),
    /// A button with a caption.
    Text(Item),
}

const SPACE: f32 = 8.0;

impl Block {
    fn button(item: &Item) -> TextButton<'static> {
        TextButton {
            icon: Some(item.icon),
            text: item.label,
            tip: "",
            shortcut: item.shortcut,
            enabled: item.enabled,
            arrow: false,
            primary: false,
        }
    }
    fn width(&self, ui: &Ui, size: f32) -> f32 {
        match self {
            Self::New => new_button(true).width(ui),
            Self::Group(items) => group_width(items.len(), size),
            Self::Text(item) => Self::button(item).width(ui),
        }
    }
}

fn new_button(enabled: bool) -> TextButton<'static> {
    TextButton {
        icon: Some(Icon::Add),
        text: tr("New"),
        tip: tr("New folder or file"),
        shortcut: "",
        enabled,
        arrow: false,
        primary: true,
    }
}

fn group_width(n: usize, size: f32) -> f32 {
    n as f32 * size + 2.0 * GROUP_PAD
}

fn blocks(app: &App, c: Can) -> Vec<Block> {
    let mut v = Vec::with_capacity(6);
    let delete = item(
        Icon::Delete,
        tr("Delete"),
        "Delete",
        c.delete,
        Action::Delete,
    );
    if c.bin {
        let full = c.items > 0 || !app.pane().entries.is_empty();
        v.push(Block::Text(item(
            Icon::Restore,
            tr("Restore selected"),
            "",
            c.items > 0,
            Action::RestoreSelection,
        )));
        v.push(Block::Text(item(
            Icon::Restore,
            tr("Restore all items"),
            "",
            full,
            Action::RestoreAll,
        )));
        v.push(Block::Group(vec![delete]));
        v.push(Block::Text(item(
            Icon::Delete,
            tr("Empty Recycle Bin"),
            "",
            full,
            Action::ConfirmEmptyRecycleBin,
        )));
    } else {
        v.push(Block::New);
        v.push(Block::Group(vec![
            item(Icon::Cut, tr("Cut"), "Ctrl+X", c.cut, Action::Cut),
            item(Icon::Copy, tr("Copy"), "Ctrl+C", c.copy, Action::Copy),
            item(Icon::Paste, tr("Paste"), "Ctrl+V", c.paste, Action::Paste),
            item(Icon::Rename, tr("Rename"), "F2", c.rename, Action::Rename),
            delete,
        ]));
    }
    let undo = app.undo.undo_label().is_some();
    let redo = app.undo.redo_label().is_some();
    v.push(Block::Group(vec![
        item(Icon::Undo, tr("Undo"), "Ctrl+Z", undo, Action::Undo),
        item(Icon::Redo, tr("Redo"), "Ctrl+Y", redo, Action::Redo),
    ]));
    if matches!(app.pane().location(), Location::Search { .. }) {
        v.push(Block::Text(item(
            Icon::Search,
            tr("Save this search"),
            "",
            true,
            Action::SaveSearch,
        )));
    }
    if c.extract {
        let label = if c.archive && c.items > 0 {
            tr("Extract selected")
        } else {
            tr("Extract all")
        };
        v.push(Block::Text(item(
            Icon::Zip,
            label,
            "",
            true,
            Action::ExtractAll,
        )));
    }
    if c.eject
        && let Some(root) = app
            .pane()
            .location()
            .folder()
            .and_then(|p| app.chrome.places.drive_of(p))
            .map(|d| d.root.clone())
    {
        v.push(Block::Text(item(
            Icon::Eject,
            tr("Eject"),
            "",
            true,
            Action::Eject(root),
        )));
    }
    v
}

/// The three most used views; all others are in the View menu.
const SEGMENTS: [(Icon, &str, &str); 3] = [
    (Icon::Details, msg("Details"), "Ctrl+Shift+6"),
    (Icon::List, msg("List"), "Ctrl+Shift+5"),
    (Icon::View, msg("Icons"), "Ctrl+Shift+2"),
];

pub fn show(ui: &mut Ui, app: &mut App) {
    let t = app.chrome.theme;
    let (height, size) = if app.settings.compact {
        (38.0, 28.0)
    } else {
        (48.0, 34.0)
    };
    let frame = egui::Frame::new().fill(t.bg).inner_margin(egui::Margin {
        left: 14,
        right: 14,
        top: 0,
        bottom: if app.settings.compact { 8 } else { 12 },
    });
    egui::Panel::top("chrome-commands")
        .exact_size(height)
        .resizable(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = SPACE;
                let c = can(app);
                let mut shown = blocks(app, c);
                let room = ui.available_width() - group_width(3, size) - SPACE;
                let mut width: Vec<f32> = shown.iter().map(|b| b.width(ui, size) + SPACE).collect();
                let segments = segments_width(SEGMENTS.len()) + SPACE;
                let used = |widths: &[f32]| widths.iter().sum::<f32>();
                // Undo and what follows gives way first, then the view, then the rest.
                while used(&width) + segments > room && shown.len() > 2 {
                    width.pop();
                    shown.pop();
                }
                let with_view = used(&width) + segments <= room;
                while used(&width) > room && shown.len() > 1 {
                    width.pop();
                    shown.pop();
                }
                let rest = blocks(app, c).into_iter().skip(shown.len()).collect();
                for block in shown {
                    show_block(ui, app, &t, block, size);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    group(ui, &t, group_width(3, size), |ui| {
                        sort_button(ui, app, &t, c, size);
                        side_button(ui, app, &t, size);
                        more(ui, app, &t, c, rest, size);
                    });
                    if with_view {
                        view_buttons(ui, app, &t, c);
                    }
                });
            });
        });
}

fn view_buttons(ui: &mut Ui, app: &mut App, t: &Theme, c: Can) {
    let now = match app.pane().folder_view.mode {
        ViewMode::Details => Some(0),
        ViewMode::List => Some(1),
        ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium => Some(2),
        _ => None,
    };
    let modes = [ViewMode::Details, ViewMode::List, ViewMode::Large];
    let items = SEGMENTS.map(|(icon, label, keys)| (icon, tr(label), keys));
    if let Some(n) = segments(ui, t, &items, now, c.list)
        && now != Some(n)
    {
        app.push(Action::SetViewMode(modes[n]));
    }
}

fn sort_button(ui: &mut Ui, app: &mut App, t: &Theme, c: Can, size: f32) {
    let resp = IconButton::new(Icon::Sort, tr("Sort"))
        .enabled(c.list)
        .size(size)
        .show(ui, t);
    drop_down(&resp, |ui| {
        sort_menu(ui, app, t);
        menu_separator(ui, t);
        MenuItem::new(Icon::Group, tr("Group by")).submenu(ui, t, |ui| group_menu(ui, app, t));
    });
}

fn side_button(ui: &mut Ui, app: &mut App, t: &Theme, size: f32) {
    let side = app.settings.side_pane;
    // Start pages have none.
    let possible = !super::is_start_page(app);
    let resp = IconButton::new(Icon::SidePane, tr("Side pane"))
        .shortcut("Alt+P")
        .enabled(possible)
        .selected(possible && side != SidePane::None)
        .size(size)
        .show(ui, t);
    if resp.clicked() {
        app.push(Action::SetSidePane(next_side_pane(side)));
    }
}

/// None -> preview -> details -> none.
pub fn next_side_pane(now: SidePane) -> SidePane {
    match now {
        SidePane::None => SidePane::Preview,
        SidePane::Preview => SidePane::Details,
        SidePane::Details => SidePane::None,
    }
}

fn show_block(ui: &mut Ui, app: &mut App, t: &Theme, block: Block, size: f32) {
    match block {
        Block::New => {
            let enabled = can(app).create;
            let resp = new_button(enabled).show(ui, t, size);
            drop_down(&resp, |ui| new_menu(ui, app, t));
        }
        Block::Text(item) => {
            if Block::button(&item).show(ui, t, size).clicked() {
                app.push(item.action);
            }
        }
        Block::Group(items) => {
            group(ui, t, group_width(items.len(), size), |ui| {
                for item in items {
                    icon_button(ui, app, t, item, size);
                }
            });
        }
    }
}

fn icon_button(ui: &mut Ui, app: &mut App, t: &Theme, item: Item, size: f32) {
    // Undo and redo say what they would do.
    let what = match item.action {
        Action::Undo => app
            .undo
            .undo_label()
            .map(|l| trf("Undo {action}", &[("action", &l)])),
        Action::Redo => app
            .undo
            .redo_label()
            .map(|l| trf("Redo {action}", &[("action", &l)])),
        _ => None,
    };
    let button = IconButton::new(item.icon, item.label)
        .shortcut(item.shortcut)
        .enabled(item.enabled)
        .size(size);
    if button.tip(what.as_deref()).show(ui, t).clicked() {
        app.push(item.action);
    }
}

fn more(ui: &mut Ui, app: &mut App, t: &Theme, c: Can, rest: Vec<Block>, size: f32) {
    let resp = IconButton::new(Icon::More, tr("More options"))
        .size(size)
        .show(ui, t);
    drop_down(&resp, |ui| {
        let any = !rest.is_empty();
        let entry = |ui: &mut Ui, app: &mut App, item: Item| {
            let entry = MenuItem::new(item.icon, item.label)
                .shortcut(item.shortcut)
                .enabled(item.enabled);
            if entry.show(ui, t).clicked() {
                app.push(item.action);
            }
        };
        for block in rest {
            match block {
                Block::New => MenuItem::new(Icon::Add, tr("New"))
                    .enabled(c.create)
                    .submenu(ui, t, |ui| new_menu(ui, app, t)),
                Block::Text(item) => entry(ui, app, item),
                Block::Group(items) => items.into_iter().for_each(|i| entry(ui, app, i)),
            }
        }
        if any {
            menu_separator(ui, t);
        }
        MenuItem::new(Icon::View, tr("View")).submenu(ui, t, |ui| view_menu(ui, app, t));
        let dual = app.tab().panes.len() > 1;
        if MenuItem::new(Icon::DualPane, tr("Dual pane"))
            .mark(Mark::Check(dual))
            .show(ui, t)
            .clicked()
        {
            app.push(Action::ToggleDualPane);
        }
        menu_separator(ui, t);
        let mut item =
            |ui: &mut Ui, icon: Icon, text: &str, keys: &str, on: bool, action: Action| {
                if MenuItem::new(icon, text)
                    .shortcut(keys)
                    .enabled(on)
                    .show(ui, t)
                    .clicked()
                {
                    app.push(action);
                }
            };
        item(
            ui,
            Icon::SelectAll,
            tr("Select all"),
            "Ctrl+A",
            c.list,
            Action::SelectAll,
        );
        item(
            ui,
            Icon::SelectAll,
            tr("Invert selection"),
            "",
            c.list,
            Action::InvertSelection,
        );
        item(
            ui,
            Icon::Link,
            tr("Copy as path"),
            "Ctrl+Shift+C",
            c.copy,
            Action::CopyPath,
        );
        item(
            ui,
            Icon::Zip,
            tr("Compress to ZIP file"),
            "",
            c.disk,
            Action::CompressToZip,
        );
        item(
            ui,
            Icon::Info,
            tr("Properties"),
            "Alt+Enter",
            c.create || c.copy,
            Action::Properties,
        );
        item(
            ui,
            Icon::Terminal,
            tr("Open terminal here"),
            "",
            c.create,
            Action::OpenTerminal,
        );
        menu_separator(ui, t);
        for (icon, text, kind) in [
            (
                Icon::Drive,
                tr("What takes up the space"),
                ToolKind::DriveMap,
            ),
            (Icon::Copy, tr("Find duplicate files"), ToolKind::Duplicates),
            (Icon::DualPane, tr("Compare folders"), ToolKind::Compare),
        ] {
            item(ui, icon, text, "", true, Action::ShowTool(kind));
        }
        menu_separator(ui, t);
        item(
            ui,
            Icon::NewWindow,
            tr("New window"),
            "Ctrl+N",
            true,
            Action::NewWindow,
        );
        if cfg!(windows) {
            item(
                ui,
                Icon::MapDrive,
                tr("Map network drive"),
                "",
                true,
                Action::MapNetworkDrive,
            );
        }
        item(
            ui,
            Icon::Search,
            tr("Command palette"),
            "Ctrl+Shift+P",
            true,
            Action::ShowPalette,
        );
        item(
            ui,
            Icon::Keyboard,
            tr("Keyboard shortcuts"),
            "F1",
            true,
            Action::ShowShortcuts,
        );
        item(
            ui,
            Icon::Settings,
            tr("Settings"),
            "Ctrl+,",
            true,
            Action::ShowSettings,
        );
    });
}

pub fn new_menu(ui: &mut Ui, app: &mut App, t: &Theme) {
    if MenuItem::new(Icon::NewFolder, tr("Folder"))
        .shortcut("Ctrl+Shift+N")
        .show(ui, t)
        .clicked()
    {
        app.push(Action::NewFolder);
    }
    if MenuItem::new(Icon::Link, tr("Shortcut to selection"))
        .enabled(can(app).disk)
        .show(ui, t)
        .clicked()
    {
        app.push(Action::CreateShortcut);
    }
    menu_separator(ui, t);
    for (label, name) in [
        (tr("Text document"), tr("New Text Document.txt")),
        (tr("Markdown document"), tr("New Document.md")),
        (tr("CSV table"), tr("New Table.csv")),
        (tr("JSON file"), tr("New File.json")),
        (tr("Empty file"), tr("New File")),
    ] {
        if MenuItem::new(Icon::Document, label).show(ui, t).clicked() {
            app.push(Action::NewFile(name.into()));
        }
    }
}

/// Columns that make sense for the location.
pub fn columns_for(loc: &Location) -> Vec<(Column, &'static str)> {
    let mut v = vec![
        (Column::Name, tr("Name")),
        (Column::Modified, tr("Date modified")),
        (Column::Type, tr("Kind")),
        (Column::Size, tr("Size")),
        (Column::Created, tr("Date created")),
    ];
    match loc {
        Location::RecycleBin => v.extend([
            (Column::Folder, tr("Original location")),
            (Column::Deleted, tr("Date deleted")),
        ]),
        Location::Search { .. } => v.push((Column::Folder, tr("Folder"))),
        _ => {}
    }
    v
}

pub fn sort_menu(ui: &mut Ui, app: &mut App, t: &Theme) {
    let sort = app.pane().folder_view.sort;
    for (column, label) in columns_for(app.pane().location()) {
        let on = sort.column == column;
        // Choosing the current column again would flip the direction, which the two entries below do explicitly.
        if MenuItem::new(None, label)
            .mark(Mark::Radio(on))
            .show(ui, t)
            .clicked()
            && !on
        {
            app.push(Action::SortBy(column));
        }
    }
    menu_separator(ui, t);
    for (label, descending) in [(tr("Ascending"), false), (tr("Descending"), true)] {
        if MenuItem::new(None, label)
            .mark(Mark::Radio(sort.descending == descending))
            .show(ui, t)
            .clicked()
        {
            app.push(Action::SetSortDescending(descending));
        }
    }
}

pub fn group_menu(ui: &mut Ui, app: &mut App, t: &Theme) {
    let now = app.pane().folder_view.group;
    for (label, group) in [
        (tr("(None)"), GroupBy::None),
        (tr("Name"), GroupBy::Name),
        (tr("Date modified"), GroupBy::Modified),
        (tr("Kind"), GroupBy::Type),
        (tr("Size"), GroupBy::Size),
    ] {
        if MenuItem::new(None, label)
            .mark(Mark::Radio(now == group))
            .show(ui, t)
            .clicked()
        {
            app.push(Action::SetGroup(group));
        }
    }
}

/// In the order of the shortcuts Ctrl+Shift+1..8.
pub const VIEW_MODES: [(ViewMode, &str, Icon); 8] = [
    (ViewMode::ExtraLarge, msg("Extra large icons"), Icon::View),
    (ViewMode::Large, msg("Large icons"), Icon::View),
    (ViewMode::Medium, msg("Medium icons"), Icon::View),
    (ViewMode::Small, msg("Small icons"), Icon::View),
    (ViewMode::List, msg("List"), Icon::List),
    (ViewMode::Details, msg("Details"), Icon::Details),
    (ViewMode::Tiles, msg("Tiles"), Icon::Tiles),
    (ViewMode::Content, msg("Content"), Icon::Document),
];

pub fn view_modes(ui: &mut Ui, app: &mut App, t: &Theme) {
    let now = app.pane().folder_view.mode;
    let list = can(app).list;
    for (n, (mode, label, icon)) in VIEW_MODES.into_iter().enumerate() {
        let keys = format!("Ctrl+Shift+{}", n + 1);
        let item = MenuItem::new(icon, tr(label))
            .shortcut(&keys)
            .enabled(list)
            .mark(Mark::Radio(mode == now && list));
        if item.show(ui, t).clicked() {
            app.push(Action::SetViewMode(mode));
        }
    }
}

fn toggle(ui: &mut Ui, app: &mut App, t: &Theme, text: &str, keys: &str, on: bool, action: Action) {
    if MenuItem::new(None, text)
        .shortcut(keys)
        .mark(Mark::Check(on))
        .show(ui, t)
        .clicked()
    {
        app.push(action);
    }
}

pub fn view_menu(ui: &mut Ui, app: &mut App, t: &Theme) {
    view_modes(ui, app, t);
    menu_separator(ui, t);
    MenuItem::new(Icon::SidePane, tr("Panes")).submenu(ui, t, |ui| {
        let (sidebar, side) = (app.settings.sidebar_visible, app.settings.side_pane);
        toggle(
            ui,
            app,
            t,
            tr("Sidebar"),
            "",
            sidebar,
            Action::ToggleSidebar,
        );
        for (text, pane) in [
            (tr("Preview pane"), SidePane::Preview),
            (tr("Details pane"), SidePane::Details),
        ] {
            let target = if side == pane { SidePane::None } else { pane };
            toggle(
                ui,
                app,
                t,
                text,
                "",
                side == pane,
                Action::SetSidePane(target),
            );
        }
        let dual = app.tab().panes.len() > 1;
        toggle(
            ui,
            app,
            t,
            tr("Dual pane"),
            "",
            dual,
            Action::ToggleDualPane,
        );
    });
    MenuItem::new(Icon::Hidden, tr("Show")).submenu(ui, t, |ui| {
        let s = app.settings.clone();
        toggle(
            ui,
            app,
            t,
            tr("Compact view"),
            "",
            s.compact,
            Action::ToggleCompact,
        );
        toggle(
            ui,
            app,
            t,
            tr("Item check boxes"),
            "",
            s.show_checkboxes,
            Action::ToggleCheckboxes,
        );
        toggle(
            ui,
            app,
            t,
            tr("File name extensions"),
            "",
            s.show_extensions,
            Action::ToggleShowExtensions,
        );
        toggle(
            ui,
            app,
            t,
            tr("Hidden items"),
            "Ctrl+H",
            s.show_hidden,
            Action::ToggleShowHidden,
        );
        toggle(
            ui,
            app,
            t,
            tr("Folder sizes"),
            "",
            s.folder_sizes,
            Action::ToggleFolderSizes,
        );
    });
    MenuItem::new(Icon::Color, tr("Theme")).submenu(ui, t, |ui| {
        let now = app.settings.theme;
        for (text, theme) in [
            (tr("System"), ThemeChoice::System),
            (tr("Light"), ThemeChoice::Light),
            (tr("Dark"), ThemeChoice::Dark),
        ] {
            if MenuItem::new(None, text)
                .mark(Mark::Radio(now == theme))
                .show(ui, t)
                .clicked()
            {
                app.push(Action::SetTheme(theme));
            }
        }
    });
    if can(app).list && app.pane().folder_view.mode == ViewMode::Details {
        MenuItem::new(Icon::Details, tr("Columns")).submenu(ui, t, |ui| columns_menu(ui, app, t));
    }
}

fn columns_menu(ui: &mut Ui, app: &mut App, t: &Theme) {
    for (column, label) in columns_for(app.pane().location()).into_iter().skip(1) {
        let on = app.settings.columns.iter().any(|(c, _)| *c == column);
        toggle(ui, app, t, label, "", on, Action::ToggleColumn(column));
    }
    menu_separator(ui, t);
    if MenuItem::new(None, tr("Size all columns to fit"))
        .show(ui, t)
        .clicked()
    {
        app.push(Action::AutoSizeColumns);
    }
}

/// Can be started with administrator rights.
pub fn runs_elevated(ext: &str) -> bool {
    [
        "exe", "bat", "cmd", "msc", "msi", "com", "ps1", "cpl", "lnk",
    ]
    .iter()
    .any(|e| ext.eq_ignore_ascii_case(e))
}
