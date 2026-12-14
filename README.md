# Kosmokopy

This is a file copier and mover app for **macOS** and **Linux**, with filtering, integrity verification, and SSH remote transfer support.

**IMPORTANT**: This is an **ALPHA VERSION**. It has been tested (manually; through the provided test suite; and in 'production' on my own systems), but I cannot guarantee that files will not be corrupted, and your data may be completely destroyed. **TEST AT YOUR OWN RISK!**

The code in this application is written and maintained using the Claude Opus LLM, managed and overseen by [Dan Bright](mailto:dan@danbright.uk). The app is written in Rust and built on GTK4.

![Rust](https://img.shields.io/badge/Rust-2021-orange) ![GTK](https://img.shields.io/badge/GTK-4.10%2B-blue)

## Screenshot

![Kosmokopy window](image/README/1771616159008.png)

## Features

### Source Selection

- **Source entry field**: type a local path or `host:/remote/path` directly into the source field
- **Browse Folder**: opens a folder picker; the selected path fills the source field
- **Browse Files**: opens a file picker for individual files; the selected file paths fill the source field
- **Browse Remote**: opens an SSH file browser for choosing remote source files or a remote destination directory (see below)
- Typed paths are detected automatically: `host:/path` is treated as remote, and plain paths as local directories or files

### Remote File Browser

The **Browse Remote** buttons (on both the source and destination rows) open a dialog for browsing directories on a remote SSH host:

- **Host field**: enter an SSH host (e.g. `user@hostname` or a `~/.ssh/config` alias) and click **Connect**
- **Directory listing**: the folders and files on the remote host are shown in a scrollable list; double-click a folder to open it
- **Path bar**: shows the current remote path; type a path and click **Go** to jump to it, or click **Up** to go to the parent directory
- **Home directory**: the browser starts at the SSH user's home directory (`~`) rather than the filesystem root, so you can browse straight away without root permissions
- **Selection**: click a file or folder, then click **Select** to fill the source or destination field with `host:/selected/path`
- When choosing a destination, files are listed and can be browsed as usual, but only a directory can be selected as the destination
- SSH connection multiplexing keeps navigation fast

### Transfer Modes

- **Copy**: duplicate files to the destination
- **Move**: transfer files to the destination and remove the original
- **Files Only**: flatten all files into the destination directory (no subdirectories)
- **Folders and Files**: preserve the original directory structure at the destination

### Transfer Method

- **Standard (cp/scp)**: uses Rust's built-in file copy for local transfers and `scp` for remote transfers (default)
- **rsync**: uses `rsync` for both local and remote transfers, providing:
  - **Resumable transfers** (optional): tick "Resume interrupted transfers" (or use `--resume` on the command line) and rsync keeps a partly copied file in a `.rsync-partial` folder beside its destination, so that the next run sends only the rest; rsync deletes the partial file once the file is complete. This saves the most time over the network
  - **Delta transfers**: when a file is overwritten across the network, rsync sends only the parts that have changed
  - **Checksums**: rsync checks every file it writes against the source, and `--checksum` makes it compare existing files by content rather than by size and date
  - For remote transfers, rsync uses SSH connection multiplexing for performance

Resuming needs an rsync that can keep and reuse partly copied files on every machine in the run. Before the first file, Kosmokopy tests this by giving rsync a partly copied test file to finish, on this machine and both ways with each remote host. If the test fails (for example, because one machine has an old rsync), the window says why, turns the "Resume interrupted transfers" box off, and asks whether to continue without resuming; the box can be used again once the source or destination is changed. On the command line, the run stops with an error before transferring anything.

In remote to remote transfers, each file passes through a temporary folder on this machine; with resuming on, a file partly copied into that folder is also kept for the next run.

### Exclusions

- **Exclude Directories**: pick directories to skip (all contents are excluded recursively)
- **Exclude Files**: pick individual filenames to skip wherever they appear
- **+ File Pattern**: manually enter a wildcard pattern to exclude matching filenames (e.g. `*.jpg`, `test_*`)
- **+ Dir Pattern**: manually enter a wildcard pattern to exclude matching directory names (e.g. `tmp*`, `.git*`)
- **Clear**: remove all exclusion rules
- Exclusions are displayed in a read-only scrollable list

**Wildcard patterns** support `*` (matches zero or more characters) and `?` (matches exactly one character). Matching is case-insensitive and applies to the file or directory **name** only (not the full path). For example, `te*` will match a file named `test.jpg` regardless of where it sits in the directory tree, but will not match a file inside a directory called `test/`.

### Conflict Handling

When a file already exists at the destination, Kosmokopy compares the two (byte by byte when both are on this machine, or by SHA-256 when either is on a remote host) and offers three choices, set under "If file already exists" in the window or with the `--conflict` flag on the command line. The rules are the same on every route:

| Destination file               | Skip                                              | Overwrite                      | Auto-rename                                          |
| ------------------------------ | ------------------------------------------------- | ------------------------------ | ---------------------------------------------------- |
| Does not exist                 | Copy or move                                      | Copy or move                   | Copy or move                                         |
| Exists, with the same content  | Skip ("identical at destination")                 | Skip (identical)               | Skip (identical)                                     |
| Exists, with different content | Skip ("different version exists at destination") | Overwrite with the source file | Keep the existing file; save the source as `file_1.ext` |

In **Move** mode, the source file is deleted after a successful transfer, or straight away if an identical file is already at the destination. In **Auto-rename** mode, the number goes up (`file_1.ext`, `file_2.ext`, and so on) until an unused name is found.

### Integrity Verification

**Local transfers:**

- Every file copy is verified byte-by-byte against the source
- If verification fails on copy, the bad copy is removed
- If verification fails on move, the original is retained
- Same-filesystem moves use `rename()` (instant pointer change, no data copied)
- When using rsync locally, a byte-by-byte comparison is still performed after rsync's own checks (defence in depth)

**Remote transfers (SCP and rsync):**

- After each file transfer, a SHA-256 hash of the local file is compared against a SHA-256 hash computed on the remote host via SSH
- If the hash comparison fails, the corrupt copy is removed and the original is retained
- Source files are **never** deleted during a move unless the hash verification passes
- For rsync, this SHA-256 check is performed in addition to rsync's own checks
- If the connection to the remote host fails, the reason, including any status codes, is shown to the user

### SSH Remote Transfers

Transfer files to or from remote machines, or between two remote machines, using SSH config hosts:

**Local to remote:**

- Type or browse a local source, then type `hostname:/remote/path` in the destination field (e.g. `ubuntu:/home/dan/backup`)

**Remote to local:**

- Type `hostname:/remote/path` in the source field
- Set a local destination folder

**Remote to remote:**

- Type `source_host:/path` in the source field
- Type `dest_host:/path` in the destination field
- Files are relayed through the local machine: downloaded from the source, verified, uploaded to the destination, and verified again
- The local machine acts as a secure intermediary; files are staged in a temporary directory that is deleted after the transfer

**Common remote features:**

- Hostnames must match entries in `~/.ssh/config`
- Uses SSH connection multiplexing for performance
- Creates remote directories automatically
- Remote conflict detection checks existing files before transfer and compares them by SHA-256 (see Conflict Handling), including files written earlier in the same run
- Post-transfer SHA-256 hash verification ensures data integrity
- Source files are deleted only after hash verification passes (move mode)
- Both Standard (scp) and rsync methods are supported for all remote transfer directions

### Progress and Reporting

- Real-time progress bar showing file count and current filename
- **Cancel button**: gracefully stop a running transfer at the next file boundary; already-copied files are kept, the remaining files are skipped, and a summary is shown
- In CLI mode, press **Ctrl+C** to cancel; the JSON output reports `"status":"cancelled"` with counts of files transferred before stopping
- Completion dialog with summary of copied, skipped, and excluded files
- Detailed skip reasons (identical, different version)
- Scrollable error list if any transfers fail
- The completion dialog shows where the run's transfer log was written
- After a move with Skip selected, the completion dialog notes how many files were not moved because a different file with the same name is already at the destination; their source files are kept

### Transfer Log

Every run, whether started from the window or with `--cli`, writes a log file, so there is a lasting record of what was transferred, from where, to where, and what was left out. Each run gets its own file, named after the time it started (UTC), for example `kosmokopy_2026-12-14_134502Z_12345_1.jsonl`. Log files are kept in:

- macOS: `~/Library/Logs/Kosmokopy/`
- Linux: `$XDG_STATE_HOME/kosmokopy/` (normally `~/.local/state/kosmokopy/`)
- or the folder named by the `KOSMOKOPY_LOG_DIR` environment variable, if it is set

The log has one JSON object per line, and each line is written as soon as its event happens, so the log is complete up to the moment a run stops, even if the program crashes or a remote host drops the connection. Every line carries the time (UTC, as `time`) and the run's identifier (`run`). The lines come in this order:

| `event`         | When                          | What it records                                                                                                                                                                                                 |
| --------------- | ----------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `run_started` | First line                    | Kosmokopy version, window or command line, machine and user, `source` (or `source_files` for individual files), `destination`, copy or move, method, mode, the "If file already exists" choice, space stripping, `resume`, and the exclusion patterns |
| `resume_unavailable` | Second line, only if resuming was chosen but rsync cannot do it | `reason`, and `continued` (whether the run went on without resuming) |
| `excluded`    | Each excluded file or folder | `kind` (`file` or `folder`) and `path`; the files inside an excluded folder are not listed one by one                                                                                                     |
| `file`        | Each source file              | `outcome` (`copied`, `moved`, `skipped` or `failed`), `source`, `destination` (the final path, after any `_1` renaming or space stripping), and where known `size`, `sha256`, `renamed_from`, `replaced_existing`, `note` and `reason` |
| `run_ended`   | Last line                     | `status` (`finished`, `cancelled`, `error` or `interrupted`) and the totals; an `error` line, or a run stopped because resuming was not available, also has a `message`                                                                                          |

For example:

```json
{"time":"2026-12-14T13:45:02.118Z","run":"2026-12-14_134502Z_12345_1","event":"file","outcome":"copied","source":"server:/photos/2013/IMG 0001.jpg","destination":"/Volumes/Backup/2013/IMG0001.jpg","size":3182779,"sha256":"50d858e0985ecc7f60418aaf0cc5ab587f42c2570a884095a9e8ccacd0f6545c"}
```

Remote paths are written as `host:/path`. The `sha256` is the verified hash of the file at its destination. In move mode, a file that was copied and verified but whose source could not be deleted has outcome `copied` with a `reason`, and also counts as an error. A log with no `run_ended` line belongs to a run that was cut off, for example by a power failure.

If the log file cannot be created, the run does not start and nothing is transferred. If the log stops being writable during a run, the run stops before the next file. The counts in the completion dialog and in the `--cli` output come from the same place as the log, so they always agree with it.

## Requirements

### Build Dependencies

- Rust toolchain (edition 2021, Cargo 1.74+)
- GTK4 development libraries (4.10 or later)
- `pkg-config`

#### Installing the Rust Toolchain

If you don't already have Rust and Cargo installed:

```bash
# Using wget (recommended on Ubuntu where curl may be a snap with sandbox restrictions)
wget -qO- https://sh.rustup.rs | sh

# Or using curl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Accept the defaults, then restart your shell or run:

```bash
source "$HOME/.cargo/env"
```

#### macOS

```bash
brew install gtk4
```

#### Ubuntu / Debian (24.04+)

GTK 4.10 or later is required. Ubuntu 24.04 LTS ships GTK 4.14 and is the recommended build platform; Ubuntu 22.04 ships GTK 4.6, which is too old.

```bash
sudo apt install libgtk-4-dev build-essential pkg-config
```

### Runtime Dependencies

- GTK4 runtime libraries
- `ssh` for all remote transfers, and `scp` for remote transfers with the Standard method (both come with OpenSSH)
- `rsync` when the rsync method is selected, on this machine and on any remote host involved (usually pre-installed on macOS and Linux)
- `sha256sum` or `shasum` on the remote host, for hash verification (present on almost all Unix systems)

## Building

### From Source

```bash
cargo build --release
```

The binary is at `target/release/kosmokopy`.

### macOS (.dmg)

```bash
./macos/build-dmg.sh
```

Creates `target/macos/Kosmokopy-<version>-arm64.dmg` containing a drag-to-install `.app` bundle.

> **Note:** GTK4 must be installed via Homebrew on the target Mac.

### Linux (AppImage)

```bash
./appimage/build-appimage.sh
```

Creates a portable `target/appimage/Kosmokopy-<version>-x86_64.AppImage`.

> **Note:** GTK4 runtime libraries must be installed on the target system.

## Usage

1. **Select source** in one of these ways:
   - Type a local path directly in the source field
   - Click "Browse Folder" to select a local directory (fills the source field)
   - Click "Browse Files" to pick individual local files
   - Click "Browse Remote" to visually browse and select files or folders on a remote SSH host
   - Type `host:/remote/path` in the source field for a remote source
2. **Set destination**: browse for a local folder, type a local path, enter `host:/path` for a remote destination, or click "Browse Remote" to pick a remote directory interactively
3. **Choose mode**: Copy or Move, Files Only or Folders and Files
4. **Choose transfer method**: Standard (cp/scp) or rsync; with rsync, tick "Resume interrupted transfers" so that a later run can finish files that were only partly copied
5. **Set exclusions** (optional): use the picker buttons or type wildcard patterns (e.g. `*.log`, `tmp*`) and click "+ File Pattern" or "+ Dir Pattern"
6. **Choose conflict handling** (optional): select Skip (default), Overwrite, or Auto-rename to decide what happens when a file with the same name is already at the destination
7. **Click Transfer**

To see which version you are running, choose "About Kosmokopy" from the Kosmokopy menu in the menu bar (macOS) or from the menu button at the top right of the window (Linux), or run `kosmokopy --version`.

### Transfer Scenarios

| Source             | Destination     | How it works                                                             |
| ------------------ | --------------- | ------------------------------------------------------------------------ |
| Local folder/files | Local path      | Direct file copy/move with byte-by-byte verification                     |
| Local folder/files | `host:/path`  | Upload via SCP or rsync with SHA-256 verification                        |
| `host:/path`     | Local path      | Download via SCP or rsync with SHA-256 verification                      |
| `host1:/path`    | `host2:/path` | Download to a local temporary folder, verify, upload, verify again, then delete the temporary copy |

## Test Suite

Kosmokopy includes an external Python test suite that exercises the real Rust binary via its `--cli` headless mode, then verifies results in Python.

### What It Tests

| Test file              | What it covers                                                                                                                                                                                                                                                                                                                                                                              |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `test_local.py`      | Local copy and move (standard + rsync), directory structure preservation, strip-spaces, destination auto-creation, single-file copy/move                                                                                                                                                                                                                                                    |
| `test_conflicts.py`  | All three conflict modes (Skip, Overwrite, Rename) for both local and remote destinations, including the `_1`, `_2`, ... auto-rename numbering                                                                                                                                                                                                                                |
| `test_exclusions.py` | Exact directory and file exclusions, wildcard directory and file exclusions (`*`, `?`), combined exclusion rules, case-insensitive matching                                                                                                                                                                                                                                             |
| `test_integrity.py`  | Byte-by-byte identity after copy, SHA-256 hash verification, empty and large binary files, move-mode source deletion, rsync integrity, **plus 30 negative/corruption tests**: single-byte flip, appended byte, truncation, content replacement, file deletion, empty and non-empty swaps, nested corruption, remote corruption (append/truncate/replace/delete), and hash-helper self-tests |
| `test_remote.py`     | Local to remote (SCP + rsync), remote to local (SCP + rsync), remote to remote relay (SCP + rsync), move-mode source deletion, conflict handling on remote, exclusions, strip-spaces, single-file remote upload/download, real source directory upload                                                                                                                                            |
| `test_routes.py`     | The following, on all eight routes (local or remote source, local or remote destination, Standard or rsync): copy keeping folder structure, files-only mode, move, single-file source, second runs with Skip, Overwrite and Rename, files already at the destination with the same or different content (including moves onto identical files), two files with the same name in one files-only run, exclusions and their counts, and space stripping below the destination folder |
| `test_logging.py`    | The transfer log on all eight routes: first and last lines, one line per file with its destination, size and SHA-256 checked against the real destination, excluded files and folders, moves, Skip/Rename/Overwrite, identical files already there, same-name clashes; plus failed files, an unusable log folder, one log per run, cancellation, unusual file names, and the default log folder |
| `test_resume.py`     | Resuming on the four rsync routes: a normal run leaves no partial files, a partly copied file is finished and removed, a partial file is left alone without `--resume`, an rsync that cannot resume stops the run before any file (and still copies without `--resume`), and `--resume` needs rsync |
| `test_version.py`    | `kosmokopy --version` and the transfer log both report the version set in `Cargo.toml` |
| `test_cancel.py`     | Graceful SIGINT cancellation: partial copy count, copied files intact, no errors, move-cancel preserves un-transferred sources, rsync cancel, cancel with exclusions, immediate cancel                                                                                                                                                                                                    |

### How It Works

Every test invokes `kosmokopy --cli` (the headless mode) via Python's `subprocess` module. The Rust binary performs the actual file operation and prints a JSON result. Python then inspects the destination filesystem (or the remote host via SSH) to check that files exist, SHA-256 hashes match, sources were deleted after moves, and errors were handled correctly.

Remote tests use real SSH connections and are automatically **skipped** when the remote host environment variables are not set.

During a test run, every transfer log goes to a temporary folder, never to your own log folder.

Rust unit tests in `src/main.rs` (run with `cargo test`) cover the parts that are easier to check directly: JSON writing, UTC date and time conversion, handling a destination name already used earlier in a run, exclusion matching, file comparison, and the log's counting and line order.

### Negative / Corruption Tests

The integrity test file includes 30 negative tests that prove the test suite's own checks catch data corruption, so a passing test can be trusted. The method is:

1. **Copy files** using `kosmokopy --cli` (the real Rust binary performs the transfer)
2. **Verify** the copy is intact (SHA-256 hash match, byte-identical comparison)
3. **Deliberately corrupt** the destination file using one of the techniques below
4. **Assert** that `sha256_of_file()` and `files_are_identical()` now detect the mismatch

#### Corruption techniques used

| Technique                       | How it works                                                    | What it proves                                      |
| ------------------------------- | --------------------------------------------------------------- | --------------------------------------------------- |
| **Single-byte flip**      | XOR one byte at the midpoint with `0xFF`                      | Detects minimal single-bit corruption               |
| **Appended byte**         | Write `\x00` at end of file                                   | Detects extra data appended after transfer          |
| **Truncation**            | Rewrite file with only the first half of its content            | Detects incomplete or truncated transfers           |
| **Content replacement**   | Replace entire file contents with different text of same length | Detects wholesale content substitution              |
| **File deletion**         | Remove the destination file entirely                            | Detects missing files                               |
| **Empty to non-empty**   | Write data into a previously zero-byte file                     | Detects corruption of empty files                   |
| **Non-empty to empty**   | Truncate a file to zero bytes                                   | Detects total data loss                             |
| **Nested corruption**     | Corrupt files 1 and 2 levels deep in subdirectories             | Proves checks work at any directory depth           |
| **Pinpointed corruption** | Corrupt one file among many, verify the rest are still intact   | Proves corruption detection is per-file, not global |

#### Coverage across transfer modes

Each corruption technique is tested after transfers using:

- **Standard local copy** (9 tests): single byte flip, append, truncate, replace, delete, empty and non-empty swaps, nested, deeply nested
- **rsync local copy** (3 tests): byte flip, truncation, content replacement
- **Move mode** (2 tests): corrupt after move, pinpoint one corrupted file among many
- **Flat / files-only mode** (1 test): corruption in flattened output
- **Strip-spaces mode** (1 test): corruption after space-stripping renames
- **Remote upload** (5 tests): append, truncate, replace, and delete the remote file via SSH; pinpoint one corrupted remote file
- **Remote download** (3 tests): corrupt, truncate, and delete the local copy; verify against still-intact remote

#### Hash helper self-tests (6 tests)

The `sha256_of_file()` and `files_are_identical()` helpers are themselves validated:

- Identical files: match
- Different files: mismatch
- Same size, different content: mismatch
- One-byte difference: mismatch
- Empty vs non-empty: mismatch
- Both empty: match

### CLI Mode

The `--cli` flag runs the application headlessly (no GTK window). It accepts the same options as the GUI but as command-line arguments:

```
kosmokopy --cli --src <dir> --dst <dir> [options]
```

`kosmokopy --version` prints the version number and exits.

| Flag                                   | Description                                                  |
| -------------------------------------- | ------------------------------------------------------------ |
| `--src <path>`                       | Source directory or file (local or `host:/path`)             |
| `--dst <path>`                       | Destination directory (local or `host:/path`)              |
| `--src-files <a,b,c>`                | Comma-separated list of individual source files              |
| `--move`                             | Move instead of copy                                         |
| `--conflict <skip\|overwrite\|rename>` | Conflict resolution strategy (default: `skip`)              |
| `--strip-spaces`                     | Remove spaces from the names of the files and folders copied (the destination folder's own name is kept) |
| `--mode <files\|folders>`             | Transfer mode (default: `folders`)                          |
| `--method <standard\|rsync>`          | Transfer method (default: `standard`)                       |
| `--exclude <pattern>`                | Exclusion pattern (repeatable)                               |
| `--resume`                           | With `--method rsync`, keep partly copied files so that a later run can finish them; if rsync cannot do this, the run stops with an error before transferring anything |

Output is a single JSON line:

```json
{"status":"finished","copied":3,"skipped":[],"excluded_files":0,"excluded_dirs":0,"errors":[],"log":"/Users/me/Library/Logs/Kosmokopy/kosmokopy_2026-12-14_134502Z_12345_1.jsonl"}
```

If cancelled via Ctrl+C, the status is `"cancelled"` and counts reflect work done before stopping.

`log` is the path of the run's transfer log (see [Transfer Log](#transfer-log)); set `KOSMOKOPY_LOG_DIR` to choose its folder. If something stops the whole run (for example, the SSH connection fails), the output is `{"status":"error","message":"...","log":"..."}`, with `log` set to `null` if the log itself could not be created.

### Running the Tests

**Prerequisites:** Python 3.9+, pipenv, pytest

```bash
# Install test dependencies (one-time)
pipenv install --dev pytest

# Run all local tests
pipenv run python -m pytest tests/ -v

# Run a specific test file
pipenv run python -m pytest tests/test_integrity.py -v

# Run a specific test class
pipenv run python -m pytest tests/test_exclusions.py::TestWildcardMatching -v

# Run the Rust unit tests
cargo test
```

### Enabling Remote Tests

Remote tests require SSH access to one or two hosts listed in `~/.ssh/config`. Set the following environment variables before running:

```bash
# Single remote host (tests between this machine and a remote host)
export KOSMOKOPY_TEST_REMOTE_HOST="myserver"          # or "user@myserver"
export KOSMOKOPY_TEST_REMOTE_PATH="/tmp/kosmokopy_test"

# Second remote host (remote to remote relay tests)
export KOSMOKOPY_TEST_REMOTE_HOST2="otherserver"
export KOSMOKOPY_TEST_REMOTE_PATH2="/tmp/kosmokopy_test2"

# Optional: real source directory (uploads first 10 files and verifies hashes)
export KOSMOKOPY_TEST_SOURCE_DIR="/path/to/real/files"

pipenv run python -m pytest tests/ -v
```

Remote test directories are created automatically and cleaned up after each test.

### Test Reports

A timestamped report file is automatically generated after every test run and saved to `tests/reports/`. Each report includes:

- Date, duration, platform, Python version, binary path
- Remote host configuration
- Full pass/fail/skip summary with counts
- Failure details (traceback) for any failed tests
- Complete list of all passed and skipped tests

Report filenames follow the pattern `report_YYYY-MM-DD_HHMMSS.txt`.

## To Do

Add optional virus checking for files transferred from remote locations.

## Author

**Dan Bright** ([dan@danbright.uk](mailto:dan@danbright.uk))

The code in this application is written and maintained using the Claude Opus LLM, managed and overseen by Dan Bright.

## Licence

Copyright (C) 2026 Dan Bright

This project is licensed under the **GNU General Public License v3.0**; see [LICENSE](LICENSE) for details.

All third-party dependency licences (MIT, Apache-2.0, Unlicense) are bundled in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

## Changelog

See [CHANGELOG.md](CHANGELOG.md).
