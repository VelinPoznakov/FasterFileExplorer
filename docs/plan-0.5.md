# Plan for version 0.5

Goal: take over what other file managers do better, where a measurement shows a gain. Nothing with a known way to lose data goes in. State of
2026-12-31, released as 0.5.1 beta in the first days of 2027. (0.5.0 has a tag but was never published: a test on macOS had failed, as the
system's list of disk images was behind.)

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

Later the same day, measured against the state above and in other conditions, so only comparable with each other:

| | above | now | Robocopy |
|---|---|---|---|
| Copy 200 photos, 1 GB | 0.225 s | 0.206 s | 0.161 s |
| Copy 30 videos of 20 MB | 0.123 s | 0.114 s | 0.099 s |
| Copy one file of 5 MB, app already open (0.4: 11.7 ms) | 18.8 ms | 7.4 ms | |
| Copy one file of 10 KB, app already open (0.4: 9.0 ms) | 15.0 ms | 4.0 ms | |
| Delete one small file for good, app already open (0.4: 2.6 ms) | 4.6 ms | 1.7 ms | |

The first two include starting the program: with a single tiny file that is 42 ms above, 32 ms now, and 23 ms for Robocopy. A copy now gets
its final name while the system still has it open, and what kind of drive a folder is on is asked only once. If the app is killed in the moment between
the new name and the end of the copy, the file is complete, but has the current date. As before, the contents are not forced onto the drive
after a copy (only after a move), so a power failure right afterwards can still damage it.

Tried and left out, because it was not faster or not safe: reading and writing ourselves instead of `CopyFile`; closing files on other
threads; 24 threads; writing without a temporary name; reserving space as FastCopy does and asking for Dev Drives (both need
administrator rights); unpacking each block of a zip file again as a check (8 % slower); more than 8 threads for extracting;
short temporary names, and one thread that does all the renaming.

## 2. New functions

- Drive map: what takes up the space on a drive. 200,000 files in 0.36 s.
- Duplicate finder: what goes to the Recycle Bin is compared byte by byte with the file that stays, right before.
- Compare two folders and bring one up to date with the other, one direction at a time. Replaced and superfluous files go to the Recycle Bin.
- 7z archives: look inside and extract. Not those with a password, and none can be created.
- Tags and saved searches.
- Index of the contents of files, for folders that the user chooses. Off by default. Among 23,571 files, rare words are found 4.5 times as
  fast, "fn main" 3 times, "the" hardly faster. It takes 16 MB for them, and at most 512 MB for everything.
- macOS: emptying the Trash, connecting to servers, ejecting drives.

## 3. Tried with the real thing on 2026-12-31

- The real Recycle Bin of Windows, with test files only: duplicates, folder comparison, deleting and restoring, each with undo.
- A network share of the same PC (`FX_TEST_DIR=\\localhost\C$\...`): 146 tests of the engine passed. The other 25 need something that shares do
  not have, above all links between folders, but for the rights named below.
- Archives made by the real 7-Zip 26 in 17 ways: 14 came out byte for byte. Deflate64 and archives with a password are refused with a message.

Still not tried: folder comparison with a FAT stick, a real server or NAS, and everything on a Mac that a person has to see (servers, ejecting,
emptying the Trash).

## 4. Known limits

- Folder comparison: after a change of the time zone, FAT drives make files look changed.
- macOS has no index of names yet; it needs another source of changes (FSEvents).
- `https://anna:123/secret@server` is accepted: a password that begins with a number and a slash looks like a port and a folder.
- Index of contents: a file that a program changes through its memory is only noticed once Windows has written it to the drive. While a
  folder does not answer, an index cannot be switched off in the same window. Building it took 3 to 4.2 s for the files above, but 24 s
  while other programs kept all processor cores busy, as it lets them go first. Once it was 40 s, probably for the same reason. On a hard disk it has not been tried.
- A file that is moved within a network share keeps the rights it had from its old folder instead of getting those of the new one.
- The picture on the website does not show the new functions.
