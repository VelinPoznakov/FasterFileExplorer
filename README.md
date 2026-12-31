# Faster File Explorer

A fast, native desktop file explorer for Windows 11 and macOS, written in Rust. One executable, no browser engine.

> Status: public beta, on macOS not yet tried by people in everyday use. Keep backups of important files, as with any new file manager.

![Faster File Explorer in dark and light mode](site/showcase.webp)

**[Download and screenshots](https://velinpoznakov.github.io/FasterFileExplorer/)**

## Highlights

- Folder listing that shows the first files immediately and stays smooth with 100,000+ items
- Tabs, dual pane, breadcrumbs with completion, folder tree, pinned folders, command palette
- Details, list, tiles, content and four icon sizes, with sorting, grouping and instant filtering
- Parallel search by name, type, size, date and file content
- Own copy, move and delete engine with pause, cancel, conflict handling and undo
- Browse and extract zip and 7z archives; create zip archives; preview pane; bulk rename; live refresh
- Drive map, duplicate finder, folder comparison, tags and saved searches

## Layout

| Crate | Purpose |
|---|---|
| `crates/core` | Data model and pure logic: sorting, queries, selection, undo, rename planning, settings |
| `crates/fs` | File-system engine: listing, watching, search, folder sizes, archives, previews |
| `crates/shell` | Integration with Windows and macOS: file operations, icons, clipboard, drag and drop, places |
| `crates/update` | Signed automatic updates: check, download, replacing the program and going back |
| `crates/app` | The user interface (egui) |
| `design` | Design specification and the sources of the icon set |
| `tools/sign-update` | Creates the keys and signs updates; [how to publish one](tools/sign-update/README.md) |

## Build

Needs stable Rust (1.95 or newer), on Windows also the Visual Studio C++ build tools and the Windows SDK.

```powershell
cargo build --release
```

The program is then at `target\release\FasterFileExplorer.exe`. On a Mac `bash tools/macos/bundle.sh <folder>` makes the app.

## Test

```powershell
cargo test --workspace
```

The tests only touch temporary folders and use no internet. Benchmarks are marked `#[ignore]`; run them with
`cargo test --release -- --ignored --nocapture`.

## Policies

[MIT license](LICENSE) · [Licenses of the libraries and fonts inside](THIRD-PARTY-LICENSES.md) · [Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md)

The app has no telemetry. Its only network connection of its own is the search for updates, on Windows only: about once a day it asks GitHub for the
newest version, without any identifier, and it can be switched off in the settings ([details](site/privacy.html)). Not affiliated
with Microsoft.
