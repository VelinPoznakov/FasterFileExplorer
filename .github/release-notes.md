The first public beta of Faster File Explorer: a native desktop file manager for Windows 11, written in Rust.

**To start:** download `FasterFileExplorer.exe` and run it. There is nothing to install. It is not code-signed yet, so Windows may show a warning first.

## Highlights
- Tabs, two panes, folder tree, command palette and eight views, in light and dark, with an icon set of its own
- Search by name, kind, size, date and file content; instant filtering while you type
- Its own parallel copy, move and delete engine, which asks about all name clashes at once
- Undo that checks first whether the files have changed
- Zip files open like folders, picture thumbnails, preview pane, bulk rename

## Please note
This is a beta. Keep backups of important files.
- **No automatic updates yet.** Look at the website or this page now and then, and replace the old .exe with the new one. Automatic updates are planned for the next version.
- Not tested yet: USB sticks and other FAT/exFAT drives, a second hard disk, network drives, files kept online only, and administrator prompts.
- Dragging files to and from other programs and the shortcuts for copy and paste were only tested automatically, not by hand.
- Video, PDF and Office files show an icon instead of a preview.
- If the PC crashes while copying, a new file under 1 MB can be left incomplete. The original and existing files are not affected.
- The Recycle Bin still works through Windows, so deleting many files to it is not faster than in File Explorer.
- Runs on 64-bit Windows 11 only.

No account, no tracking, no network connections of its own. MIT licensed.
