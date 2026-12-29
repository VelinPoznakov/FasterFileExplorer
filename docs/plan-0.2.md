# Version 0.2

Goal: automatic updates, measurably faster, previews for video and PDF, Bulgarian. Built in one night by several agents.
**What is not solid stays out.** Nothing with a known way to lose data is released.

## Packages

| Package | Owns | Gate |
|---|---|---|
| Base | all `lib.rs`, `state.rs`, `settings.rs`, `Cargo.toml`, `Cargo.lock`, `dialogs.rs`, `settings_page.rs` (integrator) | compiles, all tests |
| A Updates | `crates/update/**`, `chrome/updates.rs`, `tools/sign-update/**`, `.github/**`, privacy and "no network" texts | security review, rehearsal with a test key |
| B Engine speed | `crates/shell/src/ops/**`, `ops.rs` | faster by measurement, all safety and model tests, review |
| C Previews and pictures | `shell/src/helper*`, `images.rs`, `thumbnail.rs`; `crates/fs/src/{archive/**,content.rs,walk.rs}` | crash, hang and memory tests; pictures never wait for videos |
| D Names, loading, Explorer entry | `panes/**`, `chrome/explorer_entry.rs`, `shell/src/register.rs`, `app/src/lib.rs` start-up order | 100,000-item scrolling not slower |
| E Languages | `core/src/i18n*`, `format.rs`, `kinds.rs`, `chrome/**` except A's and D's files; `panes/**` after D has finished | no unwrapped text, no clipped buttons, English tests unchanged |

Workflow: own copy of the tree, own target folder, publish finished states into the main folder, integrator commits. One optimisation
per commit, measured against the version before (alternating, at least five rounds, median). Slower anywhere by more than 3 %: out.

## A. Updates

- One signed file `site/update.json` (max 64 KiB) on GitHub Pages: `{"payload":"<JSON text>","signatures":[{"key":"2026a","sig":"<base64>"}]}`.
  Signed bytes: `"FasterFileExplorer update v1\n" + payload`; verified **before** parsing. Payload: `serial, version, min_version, url,
  size, sha256, notes (max 3)`.
- Ed25519 (`ed25519-dalek`, `verify_strict`) with two embedded public keys: active and spare. `sha2` for the download.
- WinHTTP through the `windows` crate: system TLS and proxy, no cookies, neutral User-Agent without version, no identifiers.
- Rules: offered version > own, serial >= highest seen, not refused before; URL only below this repository's `releases/download/`; size
  <= 64 MiB; own version < `min_version` -> link only. A wrong clock must not block anything.
- State in `%LOCALAPPDATA%\FasterFileExplorer\update\`: `state.json`, `envelope.json`, `staged.exe`, `*.part`, `check.lock`, `running.lock`.
- Check 30 s after start, then every 24 h, after a failure in 6 h; one window does the work. Metered connection: manifest only.
- Switch only at start and only if no other window is open: verify envelope and hash again, copy to `<name>.new.exe` next to the exe, flush,
  hash the copy; own exe -> `<name>.previous.exe`, new -> original name (second rename fails: back). Start it with
  `--update-trial=<nonce>`; it sets a named event after its first frame, then the old process exits. Child dies or 30 s pass: restore and open
  the old version. Two unconfirmed starts: restore. `.previous.exe` goes at a later start.
- The old process can linger for seconds after its window has closed, because Windows does not cancel a question to a slow USB drive. Locks must
  not depend on the process being gone.
- Off for: debug builds, network paths, reparse points, unreadable settings, elevated processes, folders without write access (toast with link).
- Failures are quiet except where the user can do something. After an update: toast "Updated to x" with the notes.

## B. Engine speed (measured: move 5,000 files 4.4 s, bare rename 2.9 s; copy 1.8 s)

1. Read `Facts` once per moved item and pass them on; cache resolved parents and destination facts per call; `Guard::refusal` only for folders.
   Target <= 3.4 s.
2. From 64 items of one parent: facts and destination names from the pinned listing; reread by handle before a conflict is shown. Target <= 3.1 s
   for moving, <= 1.5 s for copying.
3. Experiments, kept only if >= 5-10 %: open and rename relative to the pinned folder handle; rights through the handle.
4. Large single files must not be slower than Windows (0.8 against 0.6 s for 2 GB in one of three measurements): find out why.

## C. Previews and pictures

- Helper process (same exe, hidden argument) in a job object: kill on close, one process, 512 MB, 5 s per file; restarted after a hang or crash;
  off for the session after three failures; ends after 60 s idle. Pipes with a version handshake; every reply is checked.
- PDF page 1 with Windows.Data.Pdf, one video frame with a Media Foundation source reader (software decoding, loaded dynamically: Windows N has
  none). Never the shell's thumbnail services, never cloud-only files or network paths.
- JPEG decoding at reduced size directly with `zune-jpeg`; unzip interleaved across folders; content search experiments.

## D. Names, loading, Explorer entry

- Warning when a rename changes a known extension or removes it (in the existing bubble, second Enter confirms).
- Long names shortened in the middle so that the end and extension stay visible (details and list).
- First listing starts before the window exists; panes calm down while our own operation touches the folder.
- Optional entry "Open in Faster File Explorer" for folders and drives in `HKCU\Software\Classes`, off by default, never the default verb, removed
  without a trace, repaired when the exe moved.

## E. Languages

- `fx_core::i18n::tr("English text")`; whole sentences with named placeholders; plural forms one/other plus the Bulgarian counting form.
- Setting System / English / Bulgarian. Only `run()` sets the language. Search keywords stay English, the palette matches both.
- Wrong wording in delete, conflict and undo dialogs can cost files: checked by a second reader.

## Later

Fast start from a waiting background process (0.3, prototype first), 7z, dragging out of zip files, being the default file manager, more
languages, disk usage, shortcut editor. RAR only with a free library.
