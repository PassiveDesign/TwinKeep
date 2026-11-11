# PassiveSync

Syncs files and folders with jobs. Each job goes from a source folder to a
destination folder, which can be local or on a network share.

This is the starting framework: the sync engine and a command line front end.
There is no graphical app yet (see [Next steps](#next-steps)).

## What a job can do

| Setting | Options |
| --- | --- |
| Direction | **One-way** backup (destination is made to match the source) or **two-way** sync (changes on either side go to the other) |
| When it runs | On demand, in **real time** as files change, every N seconds, or on a **cron** schedule |
| How changed files are copied | **Whole file** replacement, or **delta** (only the blocks that differ are rewritten) |
| Old revisions | Optionally **archived** when a file is overwritten or deleted, with an optional retention period |
| Deletions | Carried across by default; can be turned off |
| Exclusions | Glob patterns such as `*.tmp` or `node_modules` |

## Quick start

Needs [Rust](https://rustup.rs) 1.80 or later.

```sh
cargo build --release        # binary at target/release/passivesync

# A real-time one-way backup to a network share, keeping old revisions 90 days
passivesync job add documents \
    --source ~/Documents --destination /mnt/nas/backups/documents \
    --realtime --copy delta --archive --archive-retention-days 90

# A two-way sync that runs every 5 minutes
passivesync job add projects \
    --source ~/Projects --destination /mnt/nas/projects \
    --mode two-way --every 300

passivesync job list
passivesync sync documents --dry-run   # show what would happen
passivesync sync documents             # run once now
passivesync run                        # keep all triggered jobs running
```

### Windows

No install is needed. Every run of the CI workflow builds `passivesync.exe`:
open the latest run under the repo's **Actions** tab, download
`passivesync-windows-x64` from its **Artifacts** section, and unzip it. Then
in PowerShell, from the folder holding the exe:

```powershell
# A one-way backup you run by hand, keeping old revisions
.\passivesync.exe job add documents `
    --source "$HOME\Documents" --destination "D:\Backups\Documents" --archive

.\passivesync.exe sync documents --dry-run   # show what would happen
.\passivesync.exe sync documents             # run once now

# A real-time two-way sync to a network share
.\passivesync.exe job add projects `
    --source "C:\Projects" --destination "\\nas\share\Projects" `
    --mode two-way --realtime --rescan 300

.\passivesync.exe run                        # keep triggered jobs running; Ctrl-C stops
```

The destination can be a local folder, a mapped drive (`Z:\backups`) or a UNC
path (`\\nas\backups\documents`). The destination folder itself is created if
missing, but the folder above it must already exist.

## Config file

Jobs live in a TOML file in the per-user config folder
(`~/.config/passivesync/config.toml` on Linux, `%APPDATA%\PassiveSync\config\config.toml`
on Windows, `~/Library/Application Support/PassiveSync/config.toml` on macOS).
Pass `--config <file>` or set `PASSIVESYNC_CONFIG` to use another. The CLI
writes it, and it can be edited by hand:

```toml
[[jobs]]
name = "documents"
source = "/home/me/Documents"
destination = "/mnt/nas/backups/documents"
mode = "one-way"                 # or "two-way"
copy = "delta"                   # or "whole-file"
propagate_deletes = true
exclude = ["*.tmp", "~$*"]

[jobs.trigger]
type = "realtime"                # or "manual", "interval", "cron"
debounce_ms = 2000               # quiet time before a run starts
rescan_secs = 900                # optional: also run on a timer

# type = "interval"
# every_secs = 300

# type = "cron"                  # sec min hour day-of-month month day-of-week
# expression = "0 30 2 * * *"    # 02:30 every night, local time

[jobs.archive]
enabled = true
retention_days = 90              # optional
# path = "/mnt/nas/revisions"    # optional, defaults to <folder>/.passivesync/archive
```

## How it behaves

**Detecting changes.** A file counts as changed when its size or modification
time differs. Times on the two sides may differ by up to 2 seconds, because
shares and FAT volumes store them coarsely.

**One-way.** The destination is made to match the source. A file edited only
in the destination is put back to the source version.

**Two-way.** After each run the job records what both sides looked like
(in a `state` folder beside the config file). Comparing against that record
tells a new file from a deleted one and tells which side changed. If a file
changed on both sides, the newer one wins and the other version is always
kept: in the archive if it is on, otherwise beside the file as
`name (conflict <time>).ext`. If a file was deleted on one side and edited on
the other, the edit wins.

**Delta copies.** The changed file is compared with the existing copy in
128 KiB blocks and only differing blocks are rewritten in place. This cuts
what is *written* to the destination. It still *reads* the existing copy to
compare, so over a network share it saves upload, not download. A new file is
always copied whole.

**Whole-file copies.** Written to a temporary file beside the target and then
renamed into place, so a half-written file is never visible.

**Archive.** Old revisions from one run go under
`<archive>/<YYYYMMDD-HHMMSS>/<original path>`. The default archive is
`.passivesync/archive` inside the folder the revision came from, and that
folder is never synced.

**Real time.** The source (and for two-way jobs, the destination) is watched
for changes. A run starts once things have been quiet for `debounce_ms`.
Network shares often do not report changes, so set `rescan_secs` on a
two-way job to a share.

**Safety checks.** A run refuses to start if the source or destination cannot
be reached. It also refuses if a side that had files is now empty and deletes
would be carried across, since that is what an unplugged drive or dropped
share looks like. `--force` overrides this.

## Layout

```
crates/core   passivesync-core: the engine, usable by any front end
  job.rs        job settings and validation
  config.rs     the TOML config file
  scan.rs       walks a folder
  plan.rs       decides what to do (no file access, easy to test)
  exec.rs       copies, delta copies, deletes
  archive.rs    old revisions and retention
  state.rs      what a two-way job remembers between runs
  engine.rs     one full run of a job
  runner.rs     real-time watching and schedules
crates/cli    passivesync: the command line front end
```

```sh
cargo test                                  # engine and config tests
cargo clippy --all-targets -- -D warnings
cargo fmt --all --check
```

## Next steps

Not built yet:

- A graphical app (tray icon, job editor, run history) on top of `passivesync-core`.
- Running as a background service that starts with the computer.
- Restoring a file from the archive through the app.
- Cached block checksums, so delta copies need not read the destination.
- Verifying copies by checksum.

Known limits:

- Symlinks are skipped.
- Only content and modification time are copied, not permissions or other metadata beyond what the OS copy keeps.
- File names that differ only by case are not reconciled between case-sensitive and case-insensitive file systems.
- A file that is a folder on the other side is skipped and reported.
- A real-time run rescans the whole job rather than only the changed paths.
