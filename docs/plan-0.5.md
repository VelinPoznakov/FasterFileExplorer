# Plan for version 0.5

Goal: take over what other file managers do better, where a measurement shows a gain. Nothing with a known way to lose data goes in. State of
2026-12-31, on `feature/0.5-base`. Not released; the owner decides when.

## 1. Speed

Medians on a Ryzen 7 8845HS with a built-in SSD and warm cache; "Windows" is Robocopy with 16 threads, `rmdir` or `tar`.

| | 0.4 | now | Windows |
|---|---|---|---|
| Copy 6,000 small files | 1.63 s | 1.44 s | 2.13 s |
| Copy 6,000 folders | 3.99 s | 3.14 s | 4.02 s |
| Copy 200 photos, 1 GB | 0.34 s | 0.28 s | 0.17 s |
| Copy 20,000 files of one folder | 8.87 s | 8.84 s | 10.2 s |
| Delete 6,000 small files | 0.58 s | 0.43 s | 2.28 s |
| Delete 6,000 folders | 1.86 s | 1.08 s | 4.39 s |
| Zip 20,000 small files | 1.84 s | 1.34 s | 14.7 s |
| Zip one file of 500 MB | 8.5 s | 0.9 s | 11.0 s |

Tried and left out, because it was not faster or not safe: reading and writing ourselves instead of `CopyFile`; closing files on other
threads; 24 threads; writing without a temporary name; reserving space as FastCopy does and asking for Dev Drives (both need
administrator rights); unpacking each block of a zip file again as a check (8 % slower); more than 8 threads for extracting.

## 2. New functions

- Drive map: what takes up the space on a drive. 200,000 files in 0.36 s.
- Duplicate finder: what goes to the Recycle Bin is compared byte by byte with the file that stays, right before.
- Compare two folders and bring one up to date with the other, one direction at a time. Replaced and superfluous files go to the Recycle Bin.
- 7z archives: look inside and extract. Not those with a password, and none can be created.
- Tags and saved searches.
- macOS: emptying the Trash, connecting to servers, ejecting drives.

## 3. To be tried by hand before a release

The tests never touch the real Recycle Bin or Trash, real network drives or USB sticks. So by hand, with test files only:

- Duplicate finder and folder comparison with the real Recycle Bin, each with undo; on Windows and on a Mac.
- Folder comparison with a FAT stick and with a network drive.
- 7z archives made by the real 7-Zip.
- On a Mac: servers, ejecting, emptying the Trash.

## 4. Known limits

- Folder comparison: after a change of the time zone, FAT drives make files look changed. How full the Recycle Bin already is, is not considered.
- macOS has no index of names yet; it needs another source of changes (FSEvents).
- `https://anna:123/secret@server` is accepted: a password that begins with a number and a slash looks like a port and a folder.
- Website, privacy page and pictures do not know the new functions yet.
