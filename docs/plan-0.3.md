# Plan for version 0.3

Order: errors first, then slow spots, then macOS. Nothing with a known way to lose data is released.

## 1. Known errors and gaps

- Move to another drive while another program writes to the file and puts its date back: the change can be lost. Compare the change time as
  well, without false alarms from virus scanners and the search index.
- Folders where files may be created but not deleted: a killed copy leaves an incomplete file under its final name.
- Servers whose clock or time steps differ from this PC: changes within one step.
- To be tried on real hardware: second internal drive, network folder, OneDrive, drives with 4096-byte sectors, power loss.

## 2. Slow spots (measure first, keep only what is measurably faster)

- Start: done with Direct3D 11 instead of OpenGL (visible after 119 ms instead of 237, 52 MB instead of 105), and
  with the first pictures drawn by the processor until the driver is ready (67 ms, and 60 since the drag helper of the shell is loaded when it is needed). Of the rest most is
  Windows: 14 ms until our first line (6 for the smallest program; loading libraries later gains nothing), 16 for showing the window. To be tried: other graphics
  cards, remote desktop, several monitors with different scaling, input methods, touch. The event loop in `crates/app/src/window` follows eframe
  and has to be compared with it at every update of eframe.
- Frames: 1 ms with 100,000 files in every view, nothing to gain. Renaming many items at once: done.
- Large files that are not in the file cache; other kinds of drives.
- Shortening long names while scrolling: measured, not worth a change (100,000 files with 150 characters each: 1 to 3 ms per frame, 16.7 ms are
  available at 60 Hz).
- Moving many single items within a drive: measured, nothing to gain (a plain rename takes about 0.8 ms with the virus scanner of Windows, with
  four or eight threads several times as long; ours take 0.6 ms).
- Everything in the comparison with Windows Explorer where the lead is small.

## 3. macOS

- Needs a Mac for real use, GitHub's macOS machines for tests, and Apple's paid membership for a start without being blocked.
- Done: `core` and the reading half of `fs` (listing, watching, searching, text and .zip previews) build and pass their tests on GitHub's Macs.
- Next: the seams in `shell`, `update` and `app`, then opening files, volumes, icons and pictures, menus and shortcuts, and only then copying and
  moving (`clonefile` on APFS), trash and updates.
- First goal: a test version that browses, searches and previews but cannot change files. Writing only after the same safety tests and an
  independent review as on Windows.

## Later

Code signing (Microsoft Store, SignPath Foundation): set aside by the owner on 2026-12-29.

## Before 1.0

Two weeks as the main file manager without a lost or damaged file, 5 to 10 other people on different PCs, one real automatic update, drag and
drop, clipboard and menus tried by hand.
