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

- Needs a Mac for real use, GitHub's macOS machines for tests, and Apple's paid membership for a start without being blocked.
- Done: the whole program builds there and browses, searches, previews and opens files, with the places, volumes, fonts, language and colours of the
  system. It cannot change files: everything that would says so, and a test on GitHub's Macs goes through all these actions.
- Next: an app bundle to start it from the Finder, icons and pictures, the menu bar and the shortcuts of the Mac, files on the clipboard and dragging,
  and only then copying and moving (`clonefile` on APFS), trash and updates. Writing only after the same safety tests and an independent review as on
  Windows.

## Later

Code signing (Microsoft Store, SignPath Foundation): set aside by the owner on 2026-12-29.

## Before 1.0

Two weeks as the main file manager without a lost or damaged file, 5 to 10 other people on different PCs, one real automatic update, drag and
drop, clipboard and menus tried by hand.
