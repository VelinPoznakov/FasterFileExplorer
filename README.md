# Faster File Explorer

A fast, native desktop file explorer for Windows 11, written in Rust. One executable, no browser engine.

> Status: in active development. The features below are being integrated and tested.

## Highlights

- Folder listing that shows the first files immediately and stays smooth with 100,000+ items
- Tabs, dual pane, breadcrumbs with completion, folder tree, pinned folders, command palette
- Details, list, tiles, content and four icon sizes, with sorting, grouping and instant filtering
- Parallel search by name, type, size, date and file content
- Own copy, move and delete engine with pause, cancel, conflict handling and undo
- Browse, extract and create zip archives; preview pane; bulk rename; live refresh

## Layout

| Crate | Purpose |
|---|---|
| `crates/core` | Data model and pure logic: sorting, queries, selection, undo, rename planning, settings |
| `crates/fs` | File-system engine: listing, watching, search, folder sizes, archives, previews |
| `crates/shell` | Windows integration: file operations, icons, clipboard, drag and drop, places |
| `crates/app` | The user interface (egui) |

## Build

Needs stable Rust (1.95 or newer), the Visual Studio C++ build tools and the Windows SDK.

```powershell
cargo build --release
```

The program is then at `target\release\NewFileExplorer.exe`.

## Test

```powershell
cargo test --workspace
```

The tests only touch temporary folders. Benchmarks are marked `#[ignore]`; run them with
`cargo test --release -- --ignored --nocapture`.

## Policies

[MIT license](LICENSE) · [Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md)

The app has no telemetry and makes no network connections of its own. Not affiliated with Microsoft.
