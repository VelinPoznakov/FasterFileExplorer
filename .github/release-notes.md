Faster File Explorer is a native desktop file manager for Windows 11 and macOS, written in Rust.

**Windows:** versions 0.2 and 0.3 update themselves to this one. New here? Download `FasterFileExplorer.exe` and run it. There is nothing to install. It is not code-signed, so Windows may show a warning first. Version 0.1 cannot update itself: please replace the old .exe by hand, your settings stay.

**Mac:** download `FasterFileExplorer-macos.zip`, open it and move the app to your Applications folder. Please read "On a Mac" below before you start it.

## Faster
- **Searching a whole drive takes less than a second on Windows.** On our test PC, a search through a drive with a million visible files and folders took about 0.1 seconds instead of 5 to 7
- **Folder sizes are there at once.** Adding up a folder with 1.5 million files took about 0.1 seconds instead of 6 to 8
- For this the app keeps a list of the names, sizes and dates of all files on the drives inside your PC. It is made in the background after the first start, which takes a minute or two, needs about 100 MB for a million files, stays on your PC and is checked against Windows' own list of changes at every search. If very much has changed while the app was closed, it is made anew. Until it is ready, searches are as fast as before. You can switch it off and delete it in the settings
- Very large files copy faster while Windows is still busy with an earlier copy
- Small previews of photos from cameras and phones need only the beginning of each file, which helps most on USB sticks and network drives

## Safer
- If another program changes a file while it is being put into a zip file, the app now says so on Windows too, instead of storing a mixture
- If the app crashes while it unzips, no incomplete small files are left behind (Windows, on NTFS drives)
- Files that you cut while an earlier cut is still being pasted are no longer forgotten

## New
- Searches say how many folders could not be read because you have no permission
- A complete list of the libraries and fonts in the app, with their licenses

## On a Mac
The app copies, moves, renames and deletes files, puts them into the Trash, undoes that, searches, opens and creates zip files, and works with the Finder through the clipboard and by dragging. It runs on macOS 14 or newer, with Apple and Intel processors.

- **It has been tested by programs on GitHub's Macs only, not yet by people in everyday use.** Please try it with files of which you have a backup
- **macOS blocks it at the first start,** because it is not registered with Apple. If you want to run it anyway: try to open it once, then go to System Settings > Privacy & Security, scroll down and click "Open Anyway"
- It does not update itself. New versions have to be downloaded by hand
- The list of all files for fast searches is not available there yet
- Zip files made by the app leave out links between files and say so. Do not use them to pack Mac apps, which often contain such links
- Not tried on a real Mac yet: files that are only in iCloud, network drives, and pulling out a USB stick during a move
- If the app or the Mac crashes during a move to another drive, a file named `~remove-….tmp` can be left. It is an original whose complete copy has already arrived
- Not possible yet: emptying the Trash, ejecting drives, "Open with" and connecting to servers. Please use the Finder for these

## Please note
This is a beta. Keep backups of important files.
- Not tested yet: a second hard disk, network drives, files kept online only, administrator prompts, and a real power failure
- If the computer itself crashes while copying or unzipping, a new file under 1 MB can be left incomplete. The original and existing files are not affected
- Fast searches work on built-in drives with NTFS, the usual format of Windows. USB sticks and network drives are read as before
- Deleting many files to the Recycle Bin is not faster than in File Explorer, as that still works through Windows

No account, no tracking. MIT licensed.
