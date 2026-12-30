Faster File Explorer is a native desktop file manager for Windows 11 and, new in this version, for macOS. It is written in Rust.

**Windows:** version 0.2 updates itself to this one. New here? Download `FasterFileExplorer.exe` and run it. There is nothing to install. It is not code-signed, so Windows may show a warning first. Version 0.1 cannot update itself: please replace the old .exe by hand, your settings stay.

**Mac:** download `FasterFileExplorer-macos.zip`, open it and move the app to your Applications folder. Please read "First version for Macs" below before you start it.

## Faster
- **The window appears four times as fast**, after about 0.06 instead of 0.23 seconds, and the app needs half the memory (about 50 MB)
- **Very large files copy faster.** On our test PC a 5 GB file took 1.3 seconds (version 0.2: 2.7, File Explorer: 1.7) and a 2 GB file 0.55 (0.91 and 0.75). These are middle values. Single runs vary, as the drive sets the pace
- **Copying to USB sticks is faster:** 381 MB took 28 seconds instead of 38
- Folders open in half the time: 100,000 files in 0.25 instead of 0.49 seconds, including the start of the app
- Renaming many items at once no longer lags while you type (20,000 files)

## Safer
- Moving to another drive keeps an original if another program has changed the file or its copy in the meantime, even if size and date stayed the same
- On USB sticks and other drives without NTFS, every larger file is safely on the drive under its final name before its original is deleted
- Files that a virus scanner uses for a moment are waited for, instead of "Access was denied"
- Video previews are stricter: the process that reads the video has no access to your files or the network

## Fixed
- Text and paths copied in the app now reach other programs, and text from other programs can be pasted into the address bar, the search and names. Copying files always worked
- Previews of recordings from cameras (.m2ts and others) were missing at times
- A folder that was gone (stick pulled out, network down) is shown as soon as it is back
- File operations went no further while the window was minimised
- An interrupted download of an update goes on where it stopped
- Several windows no longer lose each other's settings

## New
- The button in the taskbar shows the progress of file operations, and blinks when there is a question or an error
- Both panes come back with the last session
- Text in the preview can be selected and copied
- Drives are shown with their names in the address bar and in tabs

## First version for Macs
It copies, moves, renames and deletes files, puts them into the Trash, undoes that, searches, opens and creates zip files, and works with the Finder through the clipboard and by dragging. It runs on macOS 14 or newer, with Apple and Intel processors.

- **It has been tested by programs on GitHub's Macs only, not yet by people in everyday use.** Please try it with files of which you have a backup
- **macOS blocks it at the first start,** because it is not registered with Apple. If you want to run it anyway: try to open it once, then go to System Settings > Privacy & Security, scroll down and click "Open Anyway"
- It does not update itself. New versions have to be downloaded by hand
- Zip files made by the app leave out links between files and say so. Do not use them to pack Mac apps, which often contain such links
- Folders that macOS does not let the app read are left out of searches without a message. You can allow them in System Settings > Privacy & Security > Files and Folders
- Not tried on a real Mac yet: files that are only in iCloud, network drives, and pulling out a USB stick during a move
- If the app or the Mac crashes during a move to another drive, a file named `~remove-….tmp` can be left. It is an original whose complete copy has already arrived
- Not possible yet: emptying the Trash, ejecting drives, "Open with" and connecting to servers. Please use the Finder for these

## Please note
This is a beta. Keep backups of important files.
- Not tested yet: a second hard disk, network drives, files kept online only, administrator prompts, and a real power failure
- If the computer crashes while copying, a new file under 1 MB can be left incomplete. The original and existing files are not affected
- Deleting many files to the Recycle Bin is not faster than in File Explorer, as that still works through Windows

No account, no tracking. MIT licensed.
