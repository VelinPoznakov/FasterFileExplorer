//! Command bar, and the New / Sort / Group / View menus it shares with the context menu.
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{IconButton, Mark, MenuItem, TextButton, menu_separator};
use crate::Action;
use crate::state::App;
use eframe::egui::{self, Popup, Ui};
use fx_core::Location;
use fx_core::settings::{SidePane, ThemeChoice};
use fx_core::view::{Column, GroupBy, ViewMode};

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
    /// Selected zips, or items inside an archive.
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
    let zips = any
        && on_disk
        && pane.selection.iter().all(|i| {
            pane.entries
                .get(i as usize)
                .is_some_and(|e| !e.is_dir() && e.ext().eq_ignore_ascii_case("zip"))
        });
    let folder = matches!(loc, Location::Folder(_));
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
        extract: zips || archive,
        eject: loc.folder().is_some_and(|p| ejectable(app, p)),
    }
}

pub fn ejectable(app: &App, path: &std::path::Path) -> bool {
    use fx_shell::places::DriveKind::{Optical, Removable};
    app.chrome
        .places
        .drive_of(path)
        .is_some_and(|d| matches!(d.kind, Removable | Optical))
}

/// One entry of the command bar.
struct Item {
    icon: Icon,
    label: &'static str,
    shortcut: &'static str,
    enabled: bool,
    /// Show the caption next to the glyph while there is room.
    caption: bool,
    selected: bool,
    separator_before: bool,
    what: What,
}

enum What {
    Do(Action),
    New,
    Sort,
    View,
}

impl Item {
    fn new(
        icon: Icon,
        label: &'static str,
        shortcut: &'static str,
        enabled: bool,
        action: Action,
    ) -> Self {
        let what = What::Do(action);
        Self {
            icon,
            label,
            shortcut,
            enabled,
            caption: false,
            selected: false,
            separator_before: false,
            what,
        }
    }
    fn menu(icon: Icon, label: &'static str, enabled: bool, what: What) -> Self {
        Self {
            icon,
            label,
            shortcut: "",
            enabled,
            caption: true,
            selected: false,
            separator_before: false,
            what,
        }
    }
    fn caption(mut self) -> Self {
        self.caption = true;
        self
    }
    fn separated(mut self) -> Self {
        self.separator_before = true;
        self
    }
    fn button(&self) -> TextButton<'static> {
        TextButton {
            icon: Some(self.icon),
            text: self.label,
            tip: "",
            shortcut: self.shortcut,
            enabled: self.enabled,
            arrow: !matches!(self.what, What::Do(_)),
        }
    }
    fn width(&self, ui: &Ui, size: f32) -> f32 {
        (if self.caption {
            self.button().width(ui)
        } else {
            size
        }) + if self.separator_before { 12.0 } else { 0.0 }
            + 2.0
    }
}

fn items(app: &App, c: Can) -> Vec<Item> {
    let mut v = Vec::with_capacity(16);
    if c.bin {
        let full = c.items > 0 || !app.pane().entries.is_empty();
        v.push(
            Item::new(
                Icon::Delete,
                "Empty Recycle Bin",
                "",
                full,
                Action::ConfirmEmptyRecycleBin,
            )
            .caption(),
        );
        v.push(
            Item::new(
                Icon::Restore,
                "Restore all items",
                "",
                full,
                Action::RestoreAll,
            )
            .caption(),
        );
        v.push(
            Item::new(
                Icon::Restore,
                "Restore selected",
                "",
                c.items > 0,
                Action::RestoreSelection,
            )
            .caption(),
        );
        v.push(Item::new(Icon::Delete, "Delete", "Delete", c.delete, Action::Delete).separated());
    } else {
        v.push(Item::menu(Icon::Add, "New", c.create, What::New));
        v.push(Item::new(Icon::Cut, "Cut", "Ctrl+X", c.cut, Action::Cut).separated());
        v.push(Item::new(
            Icon::Copy,
            "Copy",
            "Ctrl+C",
            c.copy,
            Action::Copy,
        ));
        v.push(Item::new(
            Icon::Paste,
            "Paste",
            "Ctrl+V",
            c.paste,
            Action::Paste,
        ));
        v.push(Item::new(
            Icon::Rename,
            "Rename",
            "F2",
            c.rename,
            Action::Rename,
        ));
        v.push(Item::new(
            Icon::Delete,
            "Delete",
            "Delete",
            c.delete,
            Action::Delete,
        ));
    }
    v.push(
        Item::new(
            Icon::Undo,
            "Undo",
            "Ctrl+Z",
            app.undo.undo_label().is_some(),
            Action::Undo,
        )
        .separated(),
    );
    v.push(Item::new(
        Icon::Redo,
        "Redo",
        "Ctrl+Y",
        app.undo.redo_label().is_some(),
        Action::Redo,
    ));
    let mut sort = Item::menu(Icon::Sort, "Sort", c.list, What::Sort);
    sort.separator_before = true;
    v.push(sort);
    v.push(Item::menu(Icon::View, "View", true, What::View));
    if c.extract {
        let label = if c.archive && c.items > 0 {
            "Extract selected"
        } else {
            "Extract all"
        };
        v.push(
            Item::new(Icon::Zip, label, "", true, Action::ExtractAll)
                .caption()
                .separated(),
        );
    }
    if c.eject
        && let Some(root) = app
            .pane()
            .location()
            .folder()
            .and_then(|p| app.chrome.places.drive_of(p))
            .map(|d| d.root.clone())
    {
        v.push(
            Item::new(Icon::Eject, "Eject", "", true, Action::Eject(root))
                .caption()
                .separated(),
        );
    }
    v
}

pub fn show(ui: &mut Ui, app: &mut App) {
    let t = app.chrome.theme;
    let size = if app.settings.compact { 28.0 } else { 34.0 };
    let frame = egui::Frame::new()
        .fill(t.panel)
        .inner_margin(egui::Margin::symmetric(8, 0));
    egui::Panel::top("chrome-commands")
        .exact_size(size + 6.0)
        .resizable(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let c = can(app);
                let all = items(app, c);
                // Fixed on the right: dual pane, side pane, more.
                let fixed = size * 3.0 + 16.0;
                let room = ui.available_width() - fixed;
                let mut used = 0.0;
                let fits = all.iter().take_while(|i| {
                    used += i.width(ui, size);
                    used <= room
                });
                let split = fits.count();
                let mut all = all.into_iter();
                for item in all.by_ref().take(split) {
                    button(ui, app, &t, c, item, size);
                }
                let rest: Vec<Item> = all.collect();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    more(ui, app, &t, c, rest, size);
                    let side = app.settings.side_pane;
                    let resp = IconButton::new(Icon::SidePane, "Side pane")
                        .shortcut("Alt+P")
                        .selected(side != SidePane::None)
                        .size(size);
                    if resp.show(ui, &t).clicked() {
                        app.push(Action::SetSidePane(next_side_pane(side)));
                    }
                    let dual = app.tab().panes.len() > 1;
                    if IconButton::new(Icon::DualPane, "Dual pane")
                        .selected(dual)
                        .size(size)
                        .show(ui, &t)
                        .clicked()
                    {
                        app.push(Action::ToggleDualPane);
                    }
                });
            });
        });
}

/// None -> preview -> details -> none.
pub fn next_side_pane(now: SidePane) -> SidePane {
    match now {
        SidePane::None => SidePane::Preview,
        SidePane::Preview => SidePane::Details,
        SidePane::Details => SidePane::None,
    }
}

fn button(ui: &mut Ui, app: &mut App, t: &Theme, c: Can, item: Item, size: f32) {
    if item.separator_before {
        ui.add_space(4.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(1.0, size - 12.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 0.0, t.border);
        ui.add_space(3.0);
    }
    let tip = match (&item.what, app.undo.undo_label(), app.undo.redo_label()) {
        (What::Do(Action::Undo), Some(l), _) => Some(format!("Undo {l}")),
        (What::Do(Action::Redo), _, Some(l)) => Some(format!("Redo {l}")),
        _ => None,
    };
    let mut resp = if item.caption {
        item.button().show(ui, t, size)
    } else {
        let b = IconButton::new(item.icon, item.label)
            .enabled(item.enabled)
            .selected(item.selected)
            .size(size);
        // Undo and redo say what they would do instead of the generic tooltip.
        if tip.is_some() {
            b.show(ui, t)
        } else {
            b.shortcut(item.shortcut).show(ui, t)
        }
    };
    if let Some(tip) = tip {
        resp = resp.on_hover_text(tip);
    }
    match item.what {
        What::Do(action) => {
            if resp.clicked() {
                app.push(action);
            }
        }
        What::New => {
            Popup::menu(&resp).show(|ui| new_menu(ui, app, t));
        }
        What::Sort => {
            Popup::menu(&resp).show(|ui| {
                sort_menu(ui, app, t);
                menu_separator(ui, t);
                MenuItem::new(Icon::Group, "Group by")
                    .enabled(c.list)
                    .submenu(ui, t, |ui| group_menu(ui, app, t));
            });
        }
        What::View => {
            Popup::menu(&resp).show(|ui| view_menu(ui, app, t));
        }
    }
}

fn more(ui: &mut Ui, app: &mut App, t: &Theme, c: Can, rest: Vec<Item>, size: f32) {
    let resp = IconButton::new(Icon::More, "More options")
        .size(size)
        .show(ui, t);
    Popup::menu(&resp).show(|ui| {
        let any = !rest.is_empty();
        for item in rest {
            let entry = MenuItem::new(item.icon, item.label)
                .shortcut(item.shortcut)
                .enabled(item.enabled);
            match item.what {
                What::Do(action) => {
                    if entry.show(ui, t).clicked() {
                        app.push(action);
                    }
                }
                What::New => entry.submenu(ui, t, |ui| new_menu(ui, app, t)),
                What::Sort => entry.submenu(ui, t, |ui| {
                    sort_menu(ui, app, t);
                    menu_separator(ui, t);
                    group_menu(ui, app, t);
                }),
                What::View => entry.submenu(ui, t, |ui| view_menu(ui, app, t)),
            }
        }
        if any {
            menu_separator(ui, t);
        }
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
            "Select all",
            "Ctrl+A",
            c.list,
            Action::SelectAll,
        );
        item(
            ui,
            Icon::SelectAll,
            "Invert selection",
            "",
            c.list,
            Action::InvertSelection,
        );
        item(
            ui,
            Icon::Link,
            "Copy as path",
            "Ctrl+Shift+C",
            c.copy,
            Action::CopyPath,
        );
        item(
            ui,
            Icon::Zip,
            "Compress to ZIP file",
            "",
            c.disk,
            Action::CompressToZip,
        );
        item(
            ui,
            Icon::Info,
            "Properties",
            "Alt+Enter",
            c.create || c.copy,
            Action::Properties,
        );
        item(
            ui,
            Icon::Terminal,
            "Open terminal here",
            "",
            c.create,
            Action::OpenTerminal,
        );
        menu_separator(ui, t);
        item(
            ui,
            Icon::NewWindow,
            "New window",
            "Ctrl+N",
            true,
            Action::NewWindow,
        );
        item(
            ui,
            Icon::MapDrive,
            "Map network drive",
            "",
            true,
            Action::MapNetworkDrive,
        );
        item(
            ui,
            Icon::Search,
            "Command palette",
            "Ctrl+Shift+P",
            true,
            Action::ShowPalette,
        );
        item(
            ui,
            Icon::Keyboard,
            "Keyboard shortcuts",
            "F1",
            true,
            Action::ShowShortcuts,
        );
        item(
            ui,
            Icon::Settings,
            "Settings",
            "Ctrl+,",
            true,
            Action::ShowSettings,
        );
    });
}

pub fn new_menu(ui: &mut Ui, app: &mut App, t: &Theme) {
    if MenuItem::new(Icon::NewFolder, "Folder")
        .shortcut("Ctrl+Shift+N")
        .show(ui, t)
        .clicked()
    {
        app.push(Action::NewFolder);
    }
    if MenuItem::new(Icon::Link, "Shortcut to selection")
        .enabled(can(app).disk)
        .show(ui, t)
        .clicked()
    {
        app.push(Action::CreateShortcut);
    }
    menu_separator(ui, t);
    for (label, name) in [
        ("Text document", "New Text Document.txt"),
        ("Markdown document", "New Document.md"),
        ("CSV table", "New Table.csv"),
        ("JSON file", "New File.json"),
        ("Empty file", "New File"),
    ] {
        if MenuItem::new(Icon::Document, label).show(ui, t).clicked() {
            app.push(Action::NewFile(name.into()));
        }
    }
}

/// Columns that make sense for the location.
pub fn columns_for(loc: &Location) -> Vec<(Column, &'static str)> {
    let mut v = vec![
        (Column::Name, "Name"),
        (Column::Modified, "Date modified"),
        (Column::Type, "Type"),
        (Column::Size, "Size"),
        (Column::Created, "Date created"),
    ];
    match loc {
        Location::RecycleBin => v.extend([
            (Column::Folder, "Original location"),
            (Column::Deleted, "Date deleted"),
        ]),
        Location::Search { .. } => v.push((Column::Folder, "Folder")),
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
    for (label, descending) in [("Ascending", false), ("Descending", true)] {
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
        ("(None)", GroupBy::None),
        ("Name", GroupBy::Name),
        ("Date modified", GroupBy::Modified),
        ("Type", GroupBy::Type),
        ("Size", GroupBy::Size),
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
    (ViewMode::ExtraLarge, "Extra large icons", Icon::View),
    (ViewMode::Large, "Large icons", Icon::View),
    (ViewMode::Medium, "Medium icons", Icon::View),
    (ViewMode::Small, "Small icons", Icon::View),
    (ViewMode::List, "List", Icon::List),
    (ViewMode::Details, "Details", Icon::Details),
    (ViewMode::Tiles, "Tiles", Icon::Tiles),
    (ViewMode::Content, "Content", Icon::Document),
];

pub fn view_modes(ui: &mut Ui, app: &mut App, t: &Theme) {
    let now = app.pane().folder_view.mode;
    let list = can(app).list;
    for (n, (mode, label, icon)) in VIEW_MODES.into_iter().enumerate() {
        let keys = format!("Ctrl+Shift+{}", n + 1);
        let item = MenuItem::new(icon, label)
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
    MenuItem::new(Icon::SidePane, "Panes").submenu(ui, t, |ui| {
        let (sidebar, side) = (app.settings.sidebar_visible, app.settings.side_pane);
        toggle(
            ui,
            app,
            t,
            "Navigation pane",
            "",
            sidebar,
            Action::ToggleSidebar,
        );
        for (text, pane) in [
            ("Preview pane", SidePane::Preview),
            ("Details pane", SidePane::Details),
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
            "Second file pane",
            "",
            dual,
            Action::ToggleDualPane,
        );
    });
    MenuItem::new(Icon::Hidden, "Show").submenu(ui, t, |ui| {
        let s = app.settings.clone();
        toggle(
            ui,
            app,
            t,
            "Compact view",
            "",
            s.compact,
            Action::ToggleCompact,
        );
        toggle(
            ui,
            app,
            t,
            "Item check boxes",
            "",
            s.show_checkboxes,
            Action::ToggleCheckboxes,
        );
        toggle(
            ui,
            app,
            t,
            "File name extensions",
            "",
            s.show_extensions,
            Action::ToggleShowExtensions,
        );
        toggle(
            ui,
            app,
            t,
            "Hidden items",
            "Ctrl+H",
            s.show_hidden,
            Action::ToggleShowHidden,
        );
        toggle(
            ui,
            app,
            t,
            "Folder sizes",
            "",
            s.folder_sizes,
            Action::ToggleFolderSizes,
        );
    });
    MenuItem::new(Icon::Color, "Theme").submenu(ui, t, |ui| {
        let now = app.settings.theme;
        for (text, theme) in [
            ("System", ThemeChoice::System),
            ("Light", ThemeChoice::Light),
            ("Dark", ThemeChoice::Dark),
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
        MenuItem::new(Icon::Details, "Columns").submenu(ui, t, |ui| columns_menu(ui, app, t));
    }
}

fn columns_menu(ui: &mut Ui, app: &mut App, t: &Theme) {
    for (column, label) in columns_for(app.pane().location()).into_iter().skip(1) {
        let on = app.settings.columns.iter().any(|(c, _)| *c == column);
        toggle(ui, app, t, label, "", on, Action::ToggleColumn(column));
    }
    menu_separator(ui, t);
    if MenuItem::new(None, "Size all columns to fit")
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
