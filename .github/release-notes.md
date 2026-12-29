Faster File Explorer is a native desktop file manager for Windows 11, written in Rust. This version updates itself from now on.

**To start:** download `FasterFileExplorer.exe` and run it. There is nothing to install. It is not code-signed yet, so Windows may show a warning first.

**Coming from version 0.1?** It cannot update itself, so please replace the old .exe with this one by hand. Your settings stay.

## New: automatic updates
- About once a day the app looks for a new version on GitHub, downloads it and installs it at the next start, when no other window is open
- Only versions with our digital signature are accepted
- If a new version does not start or crashes right away, the previous one comes back by itself
- Nothing is downloaded over a metered connection without asking
- GitHub sees your IP address, as with every website. Nothing else about you, your PC or your files is sent
- To switch it off: Settings (Ctrl+comma), "Download new versions and install them at the next start"

It does not update itself where you may not change files (for example in `Program Files`), on network drives and while it runs as administrator.

## Please note
This is a beta. Keep backups of important files.
- Not tested yet: a second hard disk, network drives, files kept online only, administrator prompts, and automatic updates of a program that stands on a USB stick.
- If the PC crashes while copying, a new file under 1 MB can be left incomplete. The original and existing files are not affected.
- The Recycle Bin still works through Windows, so deleting many files to it is not faster than in File Explorer.
- Runs on 64-bit Windows 11 only.

No account, no tracking. MIT licensed.
