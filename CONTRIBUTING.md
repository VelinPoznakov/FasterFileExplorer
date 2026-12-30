# Contributing

Thanks for helping. Bug reports, ideas and code are all welcome.

## Reporting a bug

Open an issue with the app version, your Windows version, what you did, what you expected and what happened. Remove personal
information and private file names from screenshots.

## Changing code

1. Branch from `dev` and name the branch after its purpose: `feature/...`, `fix/...`, `perf/...` or `docs/...`.
2. Keep one topic per branch.
3. Run these before opening a pull request:

   ```powershell
   cargo fmt --all --check
   cargo clippy --workspace --all-targets
   cargo test --workspace
   ```

4. If you have added, removed or updated a library, run `python tools/third-party.py`, which writes the list of their licenses
   again.
5. Open the pull request against `dev`. The `main` branch only holds versions that are ready to be released.

## Rules that protect people's files

- Never overwrite or permanently delete anything the user did not explicitly choose.
- Tests may only touch temporary folders, never the Recycle Bin or the user's own files.
- Never block the user interface on disk, network or shell calls.
- Back claims about speed with a measurement that others can repeat.

## License of contributions

By contributing you agree that your work is released under the project's [MIT license](LICENSE).
