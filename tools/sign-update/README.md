# Publishing an update

Programs of users only accept a version that `site/update.json` describes and that is signed with one of the two keys in
`KEYS` (`crates/update/src/config.rs`). A stolen GitHub account is therefore not enough to send anybody a program, **as long as
nobody signs what the thief has built**. The section "What is trusted" says where that matters. The private keys never leave this
PC except as an encrypted backup, and never get to GitHub.

All commands from the project folder. `sign-update` stands for
`cargo run --release --locked --manifest-path tools/sign-update/Cargo.toml --`.

## Once: the keys

1. `sign-update keygen 2026a` and `sign-update keygen 2026b`. The first one is for every day, the second one is the spare. With
   `--passphrase` the key can only be used by typing one; without it, every program that runs as this Windows user can sign.
2. `sign-update export 2026a <file on a USB stick>`, the same for `2026b`, with a long passphrase that is kept somewhere else.
   Without the backups a broken PC means that no installed program can ever be updated again.
3. Put the two printed lines into `KEYS`. `sign-update public 2026a` prints them again.

Delete the spare key from `%APPDATA%\FasterFileExplorer signing keys` after its backup has been tried out with
`sign-update --store <empty folder> import <file>`. Then a thief of this PC cannot use it.

## Once: the GitHub account

- Two-factor authentication with a passkey or an app, and the recovery codes on paper.
- Settings > Rules: only you may create tags `v*`, and nobody may move or delete them.
- Settings > Releases: immutable releases, unless you use `--build` (see below).
- **Never rename the account or the repository, never delete them, and never give the website an own domain.** Installed programs
  know only `velinpoznakov.github.io/FasterFileExplorer` and `github.com/VelinPoznakov/FasterFileExplorer` and follow no
  redirects between them. They could never be updated again, and a stranger could register the old name.

## Every version

1. Raise `version` in `Cargo.toml`, write `.github/release-notes.md`, merge and push the tag `v<version>` (or `v<version>-beta`).
2. When the release is there, download the program from it and try it out:
   `curl.exe -L -o <empty folder>\FasterFileExplorer.exe https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/v0.2.1/FasterFileExplorer.exe`
   Compare its SHA-256 (`Get-FileHash`) with the one in the log of the build on GitHub, not only with the release page.
3. Check out the tag, so that the source here is what was built. Read what has changed since the last version
   (`git log -p v0.2.0..v0.2.1`), above all what you have not written yourself. Then sign exactly the downloaded file:
   `sign-update sign --key 2026a --version 0.2.1 --exe <folder>\FasterFileExplorer.exe --out site/update.json --note "What is new"`
   With a beta tag also `--tag v0.2.1-beta`. It refuses when something is not committed, when the tag here or on GitHub is another
   commit, and when files that decide how the program is built have changed. Look at those, then add `--reviewed <commit>`.
4. `sign-update check site/update.json --before` downloads the program as users will and compares it.
5. Commit `site/update.json` and publish the website. Never before the release can be downloaded.
6. Some minutes later: `sign-update check site/update.json`.

Users get it within a day and at the start after that. If nothing new comes for a while, repeat step 3 with the same program at
least every 80 days: after 90 days the settings of the program say that its information is old. The source is not checked again
then.

## What is trusted

The signature says "this file is good". What `sign` can check: the source here is committed, it is the commit of the tag on
GitHub, and the build files are the ones you know. What it cannot check: **that GitHub's machine has really built the program from
that commit.** Whoever controls GitHub itself could deceive you there, and somebody with your account may find a way, for example
with a build machine of their own. This PC, the Rust compiler and the libraries in `Cargo.lock` are trusted in any case.

The stronger way does without GitHub's machine: `sign` with `--build` checks the source, builds the program here and writes it to
`--exe`. This file then has to be in the release instead of GitHub's. Uploading needs you: edit the release on the website, delete
the `.exe` and the `.sha256` there and add your file. With immutable releases that is not possible afterwards; then make the release
by hand instead of by the workflow. `sign-update check site/update.json --before` shows whether the right file is there.

## When a version is bad

Programs that crash right after an update go back by themselves, and look for a repaired version two seconds after their next start.
Publish one with a higher number; that is the only way back for those who already have the bad one. To stop it for everybody else,
sign the version before it again, from its own source:
`git worktree add ..\old v0.2.0`, then
`sign-update sign --withdraw --source ..\old --version 0.2.0 --exe <old program> --key 2026a --out site/update.json`.
Programs that have downloaded the bad version but not installed it then delete it at their next check.

## When a key is lost or stolen

Sign the next version with the other key. That version has to contain a new second key and no longer the bad one.

## Trying it out

`tools\sign-update\rehearse.ps1` builds two versions with a test key, serves the newer one on this PC and starts the older one. It
uses folders of its own and touches neither the installed program nor its settings.
