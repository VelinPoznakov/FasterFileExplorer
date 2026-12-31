# Design of Faster File Explorer

Calm and roomy: the interface recedes, the files stand out. One accent (blue), flat surfaces, no decorative gradients, no
shadows except under menus, dialogs and dragged items. Reference picture: `new-design-mockup.jpg` (source `mock.html`).

## Colours

All colours live in one `Theme`; views never contain colour values.

| Token | Dark | Light | Use |
|---|---|---|---|
| `bg` | `#071b2a` | `#ffffff` | File list, window |
| `sidebar` | `#0c2a3f` | `#f2f7fb` | Sidebar, title bar |
| `field` | `#0f3047` | `#eaf2f8` | Path, search, button groups, text fields |
| `raised` | `#12364e` | `#ffffff` | Active tab, menus, dialogs, toasts |
| `hover` | `#0f2f46` | `#eef5fa` | Row and button hover |
| `line` | `#12344b` | `#dbe7f0` | Hairlines |
| `text` | `#eaf4fa` | `#0b2537` | Names, titles |
| `text_dim` | `#9dbccd` | `#4b6a7f` | Other columns, inactive tabs |
| `text_faint` | `#7fa6bf` | `#527087` | Section titles, status bar, hints |
| `accent` | `#1a76ca` | `#1a76ca` | Primary button, selection |
| `accent_text` | `#62cdff` | `#1769bd` | Icons on buttons, links, focus ring, progress |
| `on_accent` | `#ffffff` | `#ffffff` | Text on `accent` |
| `selected` | `#1769bd` | `#1a76ca` | Selected rows and sidebar item |
| `selected_inactive` | `#17405c` | `#d5e6f3` | Selection in the inactive pane or window |
| `danger` | `#ff7d7d` | `#c9303f` | Destructive actions, errors |
| `warning` | `#ffcb57` | `#9a6200` | Conflicts, nearly full drives |

Text needs a contrast of at least 4.5:1 on its background (a test checks this for every pair). The blue is fixed: the Windows
accent colour is only used if the user turns on "Use the Windows accent colour" in the settings (off by default).

## Shape and size

- Radius: rows, tabs, sidebar items 9; menus 12; dialogs 14; buttons, path, search, groups: fully round.
- Heights: rows 34 (compact 26), sidebar items 32, buttons 34, path and search 36, tabs 30, status bar 32, menu items 32.
- Spacing on a 4 pt grid. Rows are inset 10 from the list edges, so that the rounded selection floats.
- Type: Segoe UI Variable. 13.5 body, 12.5 columns heads and status, 11.5 semibold section titles, 20 semibold page titles.
  Weights only regular and semibold.

## Structure

- The sidebar runs the full height below the title bar, with the sections Favorites, Cloud and Locations. The tab strip, path row
  and command row sit to the right of it. The native title bar takes the sidebar colour (DWM caption colour).
- Command row: blue "New" button; group Cut/Copy/Paste/Rename/Delete; group Undo/Redo; free space; segmented control
  Details/List/Icons; group Sort/Side pane/More. Every icon button has a tooltip with its name and shortcut.
- Details columns: Name, Date modified, Kind, Size. Kinds are our own friendly names ("Spreadsheet", "Zip archive").
- Grid views: icon on a 12-radius tile that fills with `selected` when selected; name below, two lines at most.
- Home and This PC: cards with radius 14, `field` fill, no border.
- "What takes up the space": blocks in one colour for each kind of file (`Theme::block`, always with `text` on it), folders as
  frames of `field` and two shades of it. Radius 4, gaps of 1. The colours mean nothing that names and sizes do not say as well.
- Empty folder, no results, errors: large faint icon, one sentence, one button.

## Motion

120 ms ease-out for hover and selection fades, 160 ms for menus and dialogs (fade and 6 pt slide). Nothing moves while idle, and
everything is instant when Windows has animations turned off.

## Icons

Our own set in `icons/` (drawn by `make_icons.py`, rendered by `tools/render-icons` into `crates/app/assets/icons`). Each exists as
a detailed 256 px picture and as a simplified one (`-s`, 96 px) for 24 px and below. Icons of file types, folders, drives and places
always come from this set and never from Windows. Programs, shortcuts to programs and `.ico` files show their own icon; ours is the
fallback until it is loaded. Links get the `link` badge, items kept online only the `cloud` badge.
