Faster File Explorer is a native desktop file manager for Windows 11 and macOS, written in Rust.

**Windows:** versions 0.2 to 0.4 update themselves to this one. New here? Download `FasterFileExplorer.exe` and run it. There is nothing to install. It is not code-signed, so Windows may show a warning first. Version 0.1 cannot update itself: please replace the old .exe by hand, your settings stay.

**Mac:** download `FasterFileExplorer-macos.zip`, open it and move the app to your Applications folder. Please read "On a Mac" below before you start it.

## New
- **What takes up the space:** a map of a folder or a whole drive that shows the largest folders and files. 200,000 files took 0.4 seconds
- **Find duplicate files:** files with the same content, wherever they are and whatever they are called. One copy always stays, and right before the others go to the Recycle Bin they are compared with it once more
- **Compare two folders** and bring one up to date with the other. You see everything that would happen before it does, and you can undo it
- **7z archives** open like folders, and you can take out what you need. Archives with a password and those that use the rare "Deflate64" method cannot be read, and the app cannot create .7z files
- **Coloured tags** for files and folders, and **saved searches** in the sidebar
- **Faster search inside files**, if you want it: choose folders in the settings under "Search inside files", and the app remembers which files cannot contain a text. Rare words were found 4.5 times as fast in our test, very common ones hardly faster. Off by default
- If you want to be extra careful, the app can compare every copy with its original (Windows, in the settings)

## Faster (Windows, compared with version 0.4 on our test PC)
- Copying or permanently deleting a single small file takes less than half the time
- Copying 200 photos (1 GB) takes about a quarter less time
- Permanently deleting 6,000 small files: 0.43 seconds instead of 0.58
- Zipping one file of 500 MB: 0.9 seconds instead of 8.5. Zipping 20,000 small files: 1.3 seconds instead of 1.8

## On a Mac
New: emptying the Trash, ejecting drives, "Open with" and connecting to servers. The app runs on macOS 14 or newer, with Apple and Intel processors.

- **It has been tested by programs on GitHub's Macs only, not yet by people in everyday use.** Please try it with files of which you have a backup
- **macOS blocks it at the first start,** because it is not registered with Apple. If you want to run it anyway: try to open it once, then go to System Settings > Privacy & Security, scroll down and click "Open Anyway"
- It does not update itself. New versions have to be downloaded by hand
- The list of all files for fast searches is not available there yet
- Zip files made by the app leave out links between files and say so. Do not use them to pack Mac apps, which often contain such links
- Not tried on a real Mac yet: files that are only in iCloud, servers, and pulling out a USB stick during a move
- If the app or the Mac crashes during a move to another drive, a file named `~remove-….tmp` can be left. It is an original whose complete copy has already arrived

## Please note
This is a beta. Keep backups of important files.
- Tested over a network share of the test PC itself, but not with a real server or NAS. Files moved within a network share keep the permissions of their old folder
- Not tested yet: comparing folders with a USB stick, a second hard disk, files kept online only, administrator prompts, and a real power failure
- If the computer itself crashes while copying or unzipping, or right after it, a new file can be left incomplete or damaged. The original and existing files are not affected
- Fast searches of a whole drive work on built-in drives with NTFS, the usual format of Windows. USB sticks and network drives are read as before
- Deleting many files to the Recycle Bin is not faster than in File Explorer, as that still works through Windows

No account, no tracking. MIT licensed.
