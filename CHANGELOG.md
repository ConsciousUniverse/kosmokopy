# Changelog

## 0.2.2 (2026-12-14)

- **Resume interrupted transfers**: a new option for rsync ("Resume interrupted transfers" in the window, `--resume` on the command line) keeps a partly copied file so that the next run sends only the rest. Before the first file, Kosmokopy tests that rsync can do this on every machine in the run; if it cannot, the window says why, turns the option off and asks whether to continue without it, and the command line stops with an error. The log records the setting, and a `resume_unavailable` line when the test fails. `test_resume.py` covers it on the four rsync routes
- **Files already at the destination are compared on every route**: a file with the same content as the one already at the destination is skipped whatever the setting, and in a move only its source is deleted, so the file then exists only at the destination; a file with the same name but different content gets the action chosen under "If file already exists" (skip, overwrite or rename). Local copies already worked this way; remote sources and destinations now do too, and Skip says whether the file there is identical or a different version
- **Note after a move**: when Skip is selected and a different file with the same name is already at the destination, the source file is kept; the completion dialog now says how many files this applies to and how to move them
- **README corrections**: the descriptions of rsync's checks, the remote browser's destination mode and the runtime requirements now match what the program does

## 0.2.1 (2026-12-14)

- **The version is shown in the app**: "About Kosmokopy" opens a window with the version, licence and website; on macOS it is in the Kosmokopy menu in the menu bar, and on Linux in a new menu button at the top right of the window. `kosmokopy --version` prints the version, and `test_version.py` checks that it and the transfer log both report the version in `Cargo.toml`
- **Version numbers**: the changelog is listed by version, and the build scripts take the version from `Cargo.toml`, so it is set in one place
- **No prebuilt downloads**: the README no longer points to builds on the GitHub releases page; build Kosmokopy from source as described under Building

## 0.2.0 (2026-12-14)

- **Added a transfer log**: every run, from the window or the command line, writes a log file recording its settings, each excluded file and folder, each source file (what happened to it, where it went, its size and SHA-256), and the totals; see [Transfer Log](README.md#transfer-log). The completion dialog and the `--cli` output give the log's path
- **Fixed same-name files overwriting each other on remote destinations**: in "Files only" mode, when two source files with the same name went to a remote host in one run, the second silently replaced the first, whatever "If file already exists" was set to. It is now skipped, renamed, or (only with Overwrite) overwritten, as on local destinations
- **Fixed downloading a single remote file**: a single file (`host:/path/file`) downloaded to this machine was written to the same path as on the remote host instead of into the destination folder
- **Fixed "Strip spaces" with remote destinations**: spaces were also removed from the destination folder typed in, so files went to a different folder (`/media/My Photos` became `/media/MyPhotos`). Now only the names of the files and folders copied lose their spaces
- **Excluded folders on remote sources are counted one by one**: each excluded folder now counts once, as for local sources; before, folders with the same name in different places counted once between them
- **Local moves between disks**: when a file is copied and verified but its source cannot be deleted, it now counts as copied and as an error, as on every other route
- **Remote to local rsync now checks that rsync is installed** before starting, as the other rsync routes do
- **Simplified the transfer code**: the seven transfer routines are now four (one for each mix of local or remote source and destination), each handling both Standard and rsync, and every file's outcome is counted and logged in one place
- **Added `test_routes.py` and `test_logging.py`, and Rust unit tests**: each behaviour is now tested on all eight routes, and the log is checked against what actually reached the destination
- **Test runs start the program once before testing**: on macOS the first launch of a new build is slow, which made a cancellation test fail on the first run after a build
- **Fixed the remote browser on hosts where `ls` is an alias**: the browser now runs `command ls` on the remote host, so an alias or shell function named `ls` there no longer changes the listing (2026-03-01)
- **Fixed copying a single file from one remote host to another**: the file's full source path was used where only its name belonged, both for the temporary copy on this machine and for the destination; it is now copied into the destination folder like any other file (2026-03-04)
- **Moved the changelog** out of the README into `CHANGELOG.md`

## 0.1.0 (2026-02-20)

- **Added remote file browser**: "Browse Remote" buttons on both source and destination rows open an interactive SSH directory browser; navigate folders on any SSH host, select files or directories, and the chosen `host:/path` fills the entry field automatically; starts at the user's home directory for immediate usability
- **Added Cancel button**: a "Cancel" button appears during transfers in the GUI; clicking it gracefully stops the transfer at the next file boundary, keeps already-copied files, and shows a summary dialog; in CLI mode, pressing Ctrl+C sends a cancellation signal with the same graceful behaviour
- **Fixed remote single-file copy**: copying a single file from a remote source now works correctly (previously returned 0 files because `collect_remote_files` skipped the sole entry)
- **Unified source entry field**: replaced the separate read-only source label and "Remote source" text field with a single editable entry; type a local path, `host:/path`, or use the Browse buttons to fill it; the source type (local directory, local file, or remote) is auto-detected
- **Added cancel test suite** (`test_cancel.py`): 10 tests covering graceful SIGINT cancellation: partial copy counts, file integrity after cancel, move-cancel source preservation, rsync cancel, cancel with exclusions, and immediate cancel
- **Added single-file tests**: 4 local single-file tests (standard/rsync/move/directory-with-one-file) and 3 remote single-file tests (download SCP, download rsync, upload)
- **Added `--cli` headless mode**: run all transfer operations from the command line without opening a GTK window; accepts `--src`, `--dst`, `--move`, `--conflict`, `--strip-spaces`, `--mode`, `--method`, `--exclude` and prints a JSON result
- **Rewrote test suite to use the real binary**: all tests now invoke `kosmokopy --cli` via subprocess; Python only verifies results (file existence, SHA-256 hashes, source deletion)
- **Added 30 negative/corruption tests**: deliberately tamper with copied files (single-byte flip, append, truncate, replace, delete, empty to nonempty and back) and verify that SHA-256 and byte-comparison checks catch every corruption; covers local standard, rsync, move, flat mode, strip-spaces, remote upload, and remote download scenarios; includes hash-helper self-tests
- **Automatic test report generation**: a timestamped report is saved to `tests/reports/` after every pytest run, including platform info, remote host config, duration, and full pass/fail/skip breakdown with failure details
- **Added conflict mode selection**: new `ConflictMode` enum (Skip / Overwrite / Rename) replaces the boolean overwrite toggle; radio buttons in the UI let users choose how filename collisions are handled
- **Auto-rename on conflict**: when Rename mode is selected, conflicting files are saved as `file_1.ext`, `file_2.ext`, etc.; works for both local and remote destinations
- **Added external Python test suite**: tests across 6 files (`test_local`, `test_conflicts`, `test_exclusions`, `test_integrity`, `test_remote`, `test_cancel`) covering local/remote copy and move, all conflict modes, wildcard exclusions, SHA-256 verification, corruption detection, cancellation, and remote-to-remote relay; remote tests auto-skip when environment variables are unset
- **Added remote source support**: new "Remote source" text entry field accepts `host:/path` to pull files from a remote machine; overrides local source selection when filled in
- **Added remote-to-local transfers**: download files from a remote host to a local destination with SHA-256 hash verification; supports both SCP and rsync methods
- **Added remote-to-remote transfers**: transfer files between two remote hosts using the local machine as a secure relay; files are downloaded, verified, uploaded, and verified again before source deletion (move mode)
- **Added wildcard exclusion patterns**: new "+ File Pattern" and "+ Dir Pattern" buttons allow manual entry of `*` and `?` wildcard patterns for flexible exclusion matching
- **Added rsync transfer method**: available for both local and remote transfers via a new "Transfer method" radio button group (Standard / rsync)
- **Added SHA-256 hash verification for remote transfers**: both SCP and rsync remote transfers now verify integrity by comparing local and remote SHA-256 hashes after each file transfer
- **Hardened SCP remote move safety**: source files are no longer deleted after SCP transfer without cryptographic hash verification; previously relied solely on SCP exit status
- **Local rsync worker**: uses `rsync -a --checksum` with a follow-up byte-by-byte comparison for defense in depth; same-filesystem moves still use atomic `rename()`
- **Remote rsync worker**: uses `rsync -az --checksum` over SSH with connection multiplexing, plus post-transfer SHA-256 verification before any source deletion
- **Added `sha2` crate dependency** for local SHA-256 hash computation
- **Updated runtime requirements**: documented `rsync` and `sha256sum`/`shasum` as optional runtime dependencies
