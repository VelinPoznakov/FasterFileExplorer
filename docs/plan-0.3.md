# Plan for version 0.3

Order: errors first, then slow spots, then macOS. Nothing with a known way to lose data is released.

## 1. Known errors and gaps

- Move to another drive while another program writes to the file and puts its date back: the change can be lost. Compare the change time as
  well, without false alarms from virus scanners and the search index.
- Folders where files may be created but not deleted: a killed copy leaves an incomplete file under its final name.
- Servers whose clock or time steps differ from this PC: changes within one step.
- Quality list: column width in the list view, last session with two panes, copying text in the preview, `C:\` in the address bar, icons blank for
  a moment under load, focus after deleting, English names for new files in Bulgarian.
- Video previews: stricter lock-down of the helper process.
- To be tried on real hardware: second internal drive, network folder, OneDrive, drives with 4096-byte sectors, power loss.

## 2. Slow spots (measure first, keep only what is measurably faster)

- Start: a waiting background process, as a prototype first.
- Large files that are not in the file cache; other kinds of drives.
- Shortening long names while scrolling: measured, not worth a change (100,000 files with 150 characters each: 1 to 3 ms per frame, 16.7 ms are
  available at 60 Hz).
- Everything in the comparison with Windows Explorer where the lead is small.

## 3. macOS

- Needs a Mac for real use, GitHub's macOS machines for tests, and Apple's paid membership for a start without being blocked.
- First make the seams: everything that calls Windows behind small interfaces, with Windows unchanged and all tests green. About 40 % of the code is
  in files that call Windows (`shell`, much of `fs`, parts of `core`, `update` and `app`).
- Then for macOS: reading and watching folders, copying and moving (`clonefile` on APFS), trash, volumes, previews, open with, menus and
  shortcuts, updates.
- First goal: a test version that browses, searches and previews but cannot change files. Writing only after the same safety tests and an
  independent review as on Windows.

## Later

Code signing (Microsoft Store, SignPath Foundation): set aside by the owner on 2026-12-29.

## Before 1.0

Two weeks as the main file manager without a lost or damaged file, 5 to 10 other people on different PCs, one real automatic update, drag and
drop, clipboard and menus tried by hand.
