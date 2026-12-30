# Plan for version 0.3

Order: errors first, then slow spots, then macOS. Nothing with a known way to lose data is released.

## 1. Known errors and gaps

- Done, with tests: a file changed and given its old date back while it is moved to another drive; folders where files may be created but not
  deleted; servers whose clock or time steps differ from this PC; originals kept unless the names of the copies are on the disk.
- To be tried on real hardware: second internal drive, network folder, OneDrive, drives with 4096-byte sectors, power loss.

## 2. Slow spots (measure first, keep only what is measurably faster)

- Start: done with Direct3D 11 instead of OpenGL (visible after 119 ms instead of 237, 52 MB instead of 105), and
  with the first pictures drawn by the processor until the driver is ready (67 ms, and 60 since the drag helper of the shell is loaded when it is needed). Of the rest most is
  Windows: 14 ms until our first line (6 for the smallest program; loading libraries later gains nothing), 16 for showing the window. To be tried: other graphics
  cards, remote desktop, several monitors with different scaling, input methods, touch. The event loop in `crates/app/src/window` follows eframe
  and has to be compared with it at every update of eframe.
- Frames: 1 ms with 100,000 files in every view, nothing to gain. Renaming many items at once: done.
- Very large files: done. Short stutters of the drive no longer end the fast way (5 GB: 1.17 s instead of 1.64, Windows Explorer 1.68; 2 GB: 0.50
  instead of 0.75 right after other large copies), and it is also taken when a part of the file is not in the file cache. A file of which nothing is
  in the cache has to be read from the same drive meanwhile: there the way of the system is the fastest that was found.
- Other kinds of drives.
- Shortening long names while scrolling: measured, not worth a change (100,000 files with 150 characters each: 1 to 3 ms per frame, 16.7 ms are
  available at 60 Hz).
- Moving many single items within a drive: measured, nothing to gain (a plain rename takes about 0.8 ms with the virus scanner of Windows, with
  four or eight threads several times as long; ours take 0.6 ms).
- Everything in the comparison with Windows Explorer where the lead is small.

## 3. macOS

- Done: the app for Apple and Intel processors (macOS 14 or newer), copying, moving, renaming, deleting, Trash, undo, zip files, files on the
  clipboard, dragging, icons, pictures and shortcuts. Two reviews by others looked for ways to lose files; what they found is fixed and tested.
  All of it runs on GitHub's Macs before every release.
- Before anybody should rely on it: a round by hand on a real Mac, with iCloud Drive, a stick pulled out during a move, a network folder, the
  questions of macOS about private folders, and drags to and from the Finder, Photos and Mail.
- Missing: emptying the Trash, ejecting drives, "Open with", connecting to servers, the menu of the system for files, links in zip files,
  updates by itself, and a start without being blocked (Apple's paid membership).

## 4. Found in the reviews, for the next version

- A search says nothing about folders that it may not read (`SearchStats::inaccessible_dirs` is counted, not shown). On a Mac this can be Documents.
- Windows: a file that changes while it is being compressed is stored without a warning, as only macOS notices it.
- Windows: cutting files while an earlier cut is still being pasted can be forgotten when that one ends. Nothing is lost.
- Extracting: files under 1 MB get their final name at once, so a crash can leave one incomplete.

## Later

Code signing (Microsoft Store, SignPath Foundation): set aside by the owner on 2026-12-29.

## Before 1.0

Two weeks as the main file manager without a lost or damaged file, 5 to 10 other people on different PCs, one real automatic update, drag and
drop, clipboard and menus tried by hand.
