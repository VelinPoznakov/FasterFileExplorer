# Publishing an update

Programs of users only accept a version that `site/update.json` describes and that is signed with one of the two keys in
`KEYS` (`crates/update/src/config.rs`). A stolen GitHub account is therefore not enough to send anybody a program. The private
keys never leave this PC except as an encrypted backup, and never get to GitHub.

All commands from the project folder. `sign-update` stands for
`cargo run --release --manifest-path tools/sign-update/Cargo.toml --`.

## Once: the keys

1. `sign-update keygen 2026a` and `sign-update keygen 2026b`. The first one is for every day, the second one is the spare.
2. `sign-update export 2026a <file on a USB stick>`, the same for `2026b`, with a long passphrase that is kept somewhere else.
   Without the backups a broken PC means that no installed program can ever be updated again.
3. Put the two printed lines into `KEYS`. `sign-update public 2026a` prints them again.

Delete the spare key from `%APPDATA%\FasterFileExplorer signing keys` after its backup has been tried out with
`sign-update --store <empty folder> import <file>`. Then a thief of this PC cannot use it.

## Every version

1. Raise `version` in `Cargo.toml`, write `.github/release-notes.md`, merge and push the tag `v<version>` (or `v<version>-beta`).
2. When the release is there, download the program from it and try it out:
   `curl.exe -L -o <empty folder>\FasterFileExplorer.exe https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/v0.2.1/FasterFileExplorer.exe`
   Compare its SHA-256 (`Get-FileHash`) with the one in the log of the build on GitHub, not only with the release page.
3. Sign exactly this file:
   `sign-update sign --key 2026a --version 0.2.1 --exe <folder>\FasterFileExplorer.exe --out site/update.json --note "What is new"`
   With a beta tag also `--tag v0.2.1-beta`.
4. `sign-update verify site/update.json <folder>\FasterFileExplorer.exe`, then commit `site/update.json` and publish the website.
   Never before the release can be downloaded.
5. `curl.exe -s -o new.json https://velinpoznakov.github.io/FasterFileExplorer/update.json` and `sign-update verify new.json`.

Users get it within a day and at the start after that.

## When a version is bad

Publish a repaired version with a higher number; that is the only way back for those who have it. To stop it for everybody else,
sign the version before it again: `sign-update sign --withdraw --version <old> --exe <old program> ...`. Programs that have
downloaded the bad version but not installed it then delete it at their next check.

## When a key is lost or stolen

Sign the next version with the other key. That version has to contain a new second key and no longer the bad one.

## Trying it out

`tools\sign-update\rehearse.ps1` builds two versions with a test key, serves the newer one on this PC and starts the older one. It
uses folders of its own and touches neither the installed program nor its settings.
