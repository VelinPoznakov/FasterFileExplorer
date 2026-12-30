# Plan for version 0.4

Order: the errors found while 0.3 was reviewed, then speed. Nothing with a known way to lose data is released.

## 1. Errors and gaps

- Searches say how many folders they could not read: done.
- Windows notices when a file changes while it is compressed: done.
- Small files that are being extracted disappear by themselves when the app is killed (Windows; not on FAT and exFAT): done. A temporary name for
  each would take one and a half times as long.
- A cut that is made while an earlier one is still being pasted is not forgotten: done.
- The list of licences is complete and checked on GitHub: done.

## 2. Speed

- Searching a whole drive and adding up folder sizes: done on Windows with an index of our own (`crates/fs/src/index.rs`). It needs no
  administrator rights and no Windows Search, and is checked against the list of changes that NTFS keeps, so it does not show anything outdated.
  Only NTFS on built-in drives; everything else is read as before. While the app copies, moves or renames, no folder is read for it.
- Large copies while the drive is still busy with earlier ones: tried and taken out again. Leaving them to Windows as long as it has
  more than 240 MB to write gained 15 % on battery, but on mains power our way was the faster one (2 GB right after a copy by File
  Explorer: 0.48 s against 0.70 s), and Windows keeps 400 MB unwritten long after the drive has become quiet.
- Pictures in the preview: done. Half of the processor cores decode instead of a quarter, together within 400 MB of memory (4 threads: 62 pictures
  of 12 megapixels a second, 8 threads: 112). For small previews only the first 128 KB of a photo are read, if the camera has put one there.

## Later

macOS: emptying the Trash, ejecting drives, "Open with", connecting to servers, the menu of the system for files, links in zip files, updates by
itself. An index there would need another source of changes (FSEvents).

Code signing (Microsoft Store, SignPath Foundation): set aside by the owner on 2026-12-29 and again on 2026-12-30.
