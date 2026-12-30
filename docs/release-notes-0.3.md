# Faster File Explorer 0.3 (draft)

Not released yet. Measured on one laptop (Ryzen 7 8845HS, NVMe drive, Windows 11).

## Faster

- The window appears after about 0.06 seconds instead of 0.23, and the program needs half the memory (about 50 MB instead of 105 MB): it draws
  with Direct3D 11 now, and the processor draws the first pictures until the graphics card is ready. Without a usable graphics card it draws by itself; `--opengl` brings back the old way.
- Typing in the window for renaming many items no longer lags (20,000 files: 95 ms per key before).
- Large files to and from USB sticks and mechanical disks are copied one by one, after the small ones.

## Fixed

- Copied addresses, paths and texts reach other programs, and text from other programs can be pasted into the address bar, the search and names.
  Copying files always worked.
- Previews of recordings from cameras (.m2ts and others) are no longer missing at times.
- A folder that was missing (stick pulled out, network gone) is shown as soon as it is back.
- While the window is minimised, operations are completed and the next ones begin.
- Moving to another drive is safer: the originals stay unless the copies are complete under their final names, also after a power failure, and
  changes that other programs make meanwhile are noticed even if the date stays the same.
- Files that a virus scanner or another program uses for a moment are waited for, instead of "Access was denied".
- Safer previews: all videos are decoded in the strict container, without access to files or the network.
- After deleting, the next item has the focus. Columns of the List view are as wide as their own names.
- An interrupted download of an update goes on where it stopped.
- Several windows no longer lose each other's settings when saving takes long.

## New

- The button in the taskbar shows the progress of file operations and blinks when there is a question or an error.
- Both panes come back with the last session.
- Text in the preview can be selected and copied.
- Drives are shown with their names in the address bar and in tabs. New files and shortcuts have Bulgarian names when the app is in Bulgarian.

## macOS

There is no version for macOS yet. The program builds there and can browse, search, preview and open files; it cannot
change files yet. This is tested on GitHub's Macs only.
