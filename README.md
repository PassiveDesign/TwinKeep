# TwinKeep

Syncs files and folders with jobs. Each job goes from a source folder to a
destination folder, which can be local or on a network share.

There are two front ends over one sync engine: a desktop app with a window
and tray icon, and a command line tool. They share the same jobs.

## What a job can do

| Setting | Options |
| --- | --- |
| Direction | **One-way** backup (destination is made to match the source) or **two-way** sync (changes on either side go to the other) |
| When it runs | On demand, in **real time** as files change, every N seconds, or on a **cron** schedule |
| How changed files are copied | **Whole file** replacement, or **delta** (only the blocks that differ are taken from the source) |
| Old revisions | Optionally **archived** when a file is overwritten or deleted, with an optional retention period |
| Verification | Optionally read each copy back and compare its **checksum** with the source |
| Destination snapshot | One-way jobs can **remember what is in the destination** instead of reading through it on every run, for large folders and network shares |
| Files in use | On Windows, a file locked by another program can be copied from a **shadow copy** |
| Files already in place | A job's **first run compares contents** where only the times differ, so files already in the destination are not copied again. **Compare contents** does this on every run |
| Deletions | Carried across by default; can be turned off. A **deletion limit** stops a run that would delete too much of a side |
| Bandwidth | An optional **limit** on how fast a job copies |
| Filters | **Exclude** patterns such as `*.tmp` or `node_modules`, and **include** patterns such as `*.pdf` to sync only some files |

## Preferences

These apply to every job. The desktop app has a Preferences page, and they
are the `[settings]` table of the config file.

| Preference | What it does |
| --- | --- |
| Appearance | Light, dark, or match the system |
| Colourway | The accent colour: Classic (blue), Forest, Ocean, Ember, Violet or Mono. Each has a light and a dark form |
| Open TwinKeep at start-up | Starts the app hidden in the tray when you sign in |
| Jobs running at the same time | When more jobs than this are due, the rest wait. Default 2 |
| Run jobs at low priority | Syncing gives way to other programs for the processor and the disk |
| Wake the computer for scheduled jobs | Windows. Wakes the computer from sleep for daily and cron jobs |
| Run as administrator | Windows. Starts the app with administrator rights |

## Desktop app

`twinkeep-desktop` lists every job and lets you add, edit, run, preview,
switch off, and delete jobs. Real-time and scheduled jobs run in the
background for as long as the app is open.

The jobs page is a table with one row per job. Beside each job is its
**timeline**: a lane of the last 18 hours and the next 6 (or, at 7d, the
last six days and the next one). It shows:

- each run as a mark: grey when it changed files, faint when there was
  nothing to do, orange when some files failed, red when it failed outright.
  Point at a mark to see what the run did. Runs that changed nothing are
  shown from while the app has been open; earlier ones come from the job's
  log.
- the run under way, from when it started;
- the runs it is due to make on its own, dashed: the times of a schedule, or
  of a timer counted from the last run. A real-time job shows a dotted line
  from now on, as it runs whenever files change.

Click a job, or move with J and K, to show it in full underneath: its
status, progress, buttons, log and settings. Keys: **N** new job, **E** edit,
**R** run now, **V** preview, **C** catalogue, **P** pause or resume syncing.
The bar along the bottom says how many jobs are running, how many need
attention, and which runs next.

The job picked shows:

- **Its status in words** under the name: up to date and what it is waiting
  for, running, turned off, paused, or what went wrong. A real-time job that
  fails says how many times in a row and when it will try again (see
  [Failsafes](#how-it-behaves)).
- **A progress bar** while it runs, with a rough percentage, how many of the
  changes are done, and the file being worked on. The percentage follows the
  size of the files to copy, so one large file moves it steadily instead of
  holding it still. While the folders are still being read, before the job
  knows what there is to do, the bar sweeps instead.
- **Last run**: how long ago, how many files and folders it changed, and how
  many errors it had. This is read from the job's log, so it is there after a
  restart.
- **Folder**: the size of the source folder and how many files and folders
  are in it, counting only what the job syncs. It is measured in the
  background when the app starts and after a run changes something.

Around the list:

- **The job editor** opens down the right-hand side. As you choose when the
  job runs, it draws when that would be over the next 24 hours, and a cron
  expression the app cannot read is pointed out before you save.
- **The log panel** under the job shows the past runs of the selected job,
  with a line for each subfolder the run changed (such as
  `Photos: 3 created, 1 updated`), every file that failed, and can be filtered to errors only. Click a
  job to select it. Logs are kept on disk, so they survive a restart.
- **Export** saves every job to a file, and **Import** adds the jobs from
  such a file (or from another computer's `config.toml`). Imported jobs
  arrive turned off so you can check their folders first. A job that is
  already there is left alone, and one that shares a name with a different
  job is added under a new name. Preferences are not exported.
- **Closing the window keeps it running** in the system tray. Click the tray
  icon to bring the window back, or right-click it to pause syncing or quit.
- **Preview** shows what a run would change without changing anything.
- **Catalogue** reads the job's source folder and shows what it holds: totals,
  space by kind (Documents, Images, Video...) and by file type, by size and
  by age, the biggest folders and files, duplicate files and the space they
  waste, and names that may fail on Windows (too long, characters such as `?`,
  names differing only by case). Its Find box searches the file list. A
  catalogue is kept, so it opens instantly next time; Refresh reads the
  folder again.
- **Pause syncing** stops real-time and scheduled jobs until you resume.
  Running a job by hand still works.
- **Activity** lists runs across all jobs that changed files or failed since
  the app started.
- Starting the app a second time brings the first window forward, so the same
  jobs never run twice at once.

On Windows, download it as described under [Windows](#windows) and
double-click `twinkeep-desktop.exe`. It needs the WebView2 runtime, which
is part of Windows 11 and of up-to-date Windows 10.

The app is set in IBM Plex Sans, with JetBrains Mono for paths, times and
figures. Light and dark are the same layout: light is a paper ground with
hairlines where dark is graphite, and each colourway has a darker form of
its accent so it still reads on paper. Both are bundled in
`crates/app/ui/fonts` under the SIL Open Font License.

To build it yourself: `cargo build --release -p twinkeep-app`. On Linux
that first needs `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`,
`libayatana-appindicator3-dev`, `librsvg2-dev` and `libxdo-dev`.

## Command line quick start

Needs [Rust](https://rustup.rs) 1.91 or later.

```sh
cargo build --release        # binary at target/release/twinkeep

# A real-time one-way backup to a network share, keeping old revisions 90 days
twinkeep job add documents \
    --source ~/Documents --destination /mnt/nas/backups/documents \
    --realtime --copy delta --archive --archive-retention-days 90

# A two-way sync that runs every 5 minutes
twinkeep job add projects \
    --source ~/Projects --destination /mnt/nas/projects \
    --mode two-way --every 300

twinkeep job list
twinkeep sync documents --dry-run   # show what would happen
twinkeep sync documents             # run once now
twinkeep run                        # keep all triggered jobs running
twinkeep log documents --errors     # past runs that had a problem
twinkeep catalogue documents        # file types, sizes, duplicates, ...
twinkeep catalogue documents --search ".pdf invoice"
twinkeep job export jobs.toml       # save every job to a file
twinkeep job import jobs.toml       # add the jobs from a file, turned off
```

Add `--verify` to `job add` to check every copy by checksum, `--snapshot` to
remember the destination between runs, and, on Windows, `--shadow-copy` to
copy locked files through a shadow copy. `--include <glob>` syncs only matching
files, `--compare-contents` checks contents when only times differ,
`--max-delete-percent 50` stops a run that would delete more than half a side's
files, and `--bandwidth-limit 5000` copies at most 5,000 KB/s.
`sync --full-scan` reads through the destination even when the job keeps a
snapshot.

### Windows

Every run of the CI workflow builds two downloads. Open the latest run under
the repo's **Actions** tab and look in its **Artifacts** section.

- **`twinkeep-windows-installer`** holds `TwinKeep_<version>_x64-setup.exe`.
  It installs the app for the current user without needing administrator
  rights, adds a Start menu entry and an uninstaller, and puts the command
  line tool `twinkeep.exe` in the same folder. The installer is not
  code-signed, so Windows SmartScreen will warn the first time: choose
  **More info**, then **Run anyway**.
- **`twinkeep-windows-x64`** holds the two programs on their own, to run
  without installing: `twinkeep-desktop.exe` (the app) and
  `twinkeep.exe` (the command line tool).

To build the installer yourself on Windows, from `crates/app`:
`cargo build --release -p twinkeep` then
`npx @tauri-apps/cli@2 build --bundles nsis --config tauri.installer.conf.json`.

For the command line, in PowerShell from the folder holding `twinkeep.exe`:

```powershell
# A one-way backup you run by hand, keeping old revisions
.\twinkeep.exe job add documents `
    --source "$HOME\Documents" --destination "D:\Backups\Documents" --archive

.\twinkeep.exe sync documents --dry-run   # show what would happen
.\twinkeep.exe sync documents             # run once now

# A real-time two-way sync to a network share
.\twinkeep.exe job add projects `
    --source "C:\Projects" --destination "\\nas\share\Projects" `
    --mode two-way --realtime --rescan 300

.\twinkeep.exe run                        # keep triggered jobs running; Ctrl-C stops
```

The destination can be a local folder, a mapped drive (`Z:\backups`) or a UNC
path (`\\nas\backups\documents`). The destination folder itself is created if
missing, but the folder above it must already exist.

### Linux (Flatpak)

`packaging/flatpak` builds the desktop app and the command line tool as a
Flatpak, `io.github.PassiveDesign.TwinKeep`. It needs `flatpak-builder`
(the `org.flatpak.Builder` app), the GNOME 51 SDK and the Rust extension:

```sh
flatpak install --user flathub org.flatpak.Builder org.gnome.Sdk//51 \
    org.freedesktop.Sdk.Extension.rust-stable//26.08
cd packaging/flatpak
git clone --depth 1 https://github.com/flathub/shared-modules.git   # once
flatpak run org.flatpak.Builder --user --install --force-clean \
    --disable-rofiles-fuse build-dir io.github.PassiveDesign.TwinKeep.yml
```

The build runs offline, so the crates it needs are listed in
`cargo-sources.json`. After changing `Cargo.lock`, regenerate it with
[`flatpak-cargo-generator.py`](https://github.com/flatpak/flatpak-builder-tools/tree/master/cargo):
`python3 flatpak-cargo-generator.py ../../Cargo.lock -o cargo-sources.json`.

How the Flatpak differs from a plain build:

- The app can read and write any folder on the computer, including mounted
  drives and network shares, but it has no network access of its own.
- **Open TwinKeep at start-up** asks the desktop through the Background
  portal. Some desktops ask you to allow it the first time.
- Jobs are kept in
  `~/.var/app/io.github.PassiveDesign.TwinKeep/config/twinkeep/config.toml`,
  not `~/.config/twinkeep`. Use **Import** to bring jobs over.
- The command line tool is inside it:
  `flatpak run --command=twinkeep io.github.PassiveDesign.TwinKeep job list`.
- If the window does not open on Wayland with an NVIDIA graphics card (the
  log shows `Error 71 (Protocol error) dispatching to Wayland display`), turn
  off WebKit's DMA-BUF renderer for this app:
  `flatpak override --user --env=WEBKIT_DISABLE_DMABUF_RENDERER=1 io.github.PassiveDesign.TwinKeep`.

Options that only work on Windows (waking for scheduled jobs, running as
administrator, shadow copies) are left out of the app and the command line on
other systems.

## Config file

Jobs live in a TOML file in the per-user config folder
(`~/.config/twinkeep/config.toml` on Linux, `%APPDATA%\TwinKeep\config\config.toml`
on Windows, `~/Library/Application Support/TwinKeep/config.toml` on macOS).
Pass `--config <file>` or set `TWINKEEP_CONFIG` to use another. The CLI
writes it, and it can be edited by hand:

```toml
[settings]                       # optional, these are the defaults
theme = "system"                 # or "light", "dark"
colourway = "classic"            # or "forest", "ocean", "ember", "violet", "mono"
start_at_login = false           # open the desktop app when you sign in
max_parallel_jobs = 2            # 1 to 16
low_priority = false
wake_for_schedules = false       # Windows only
run_as_admin = false             # Windows only, desktop app only

[[jobs]]
name = "documents"
source = "/home/me/Documents"
destination = "/mnt/nas/backups/documents"
mode = "one-way"                 # or "two-way"
copy = "delta"                   # or "whole-file"
propagate_deletes = true
verify = true                    # check each copy against the source by checksum
shadow_copy = true               # Windows: copy locked files from a shadow copy
compare_contents = false         # compare contents when only times differ
max_delete_percent = 50          # optional: stop before deleting more than this
bandwidth_limit_kbps = 5000      # optional: most KB per second copied
exclude = ["*.tmp", "~$*"]
include = []                     # optional: only sync files matching these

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
# path = "/mnt/nas/revisions"    # optional, defaults to <folder>/.twinkeep/archive

[jobs.snapshot]                  # one-way jobs only
enabled = true                   # remember the destination between runs
full_scan_hours = 24             # read it in full at least this often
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

**Changes during a run.** A file that changes while a run is under way is left
alone, reported as skipped, and dealt with by the next run.

**Starting a two-way job.** A new two-way job has no record yet, so it could
not tell which side changed a file, and every file that differs would become
a conflict. So it has to start with at least one of its folders empty (folders
with nothing in them but other empty folders count as empty, and only files the
job syncs count). The desktop app and `twinkeep job add` will not save a
two-way job whose folders both have files in them, and the first run checks
again in case files arrived in the meantime. Once the job has synced, files
can be added on either side as usual. The record belongs to the job's folders:
pointing the job at a different folder counts as a new start. A run by hand
with force goes ahead anyway, merging the two folders with every difference
treated as a conflict.

**Switching a one-way job to two-way.** A one-way job that has already run
with the same folders can be switched to two-way whatever is in them, since
the destination is a known copy of the source. The first two-way run is a
changeover: like a one-way run, the source wins wherever the two differ, but
the destination's copy is kept as for a conflict, and nothing is deleted (a
file on one side only goes to the other, since without a record it cannot be
told from a deleted one). After that the job carries changes both ways.

**Files already in place.** On a job's first run (and the first run after its
source or destination changes), files with the same size on both sides but
different times are compared byte by byte. Where they match, the
destination's time is set to the source's and nothing is copied; in a two-way
job they are not treated as conflicts. Later runs trust times again unless the
job has **Compare contents** on. The run's summary says how many already
matched.

**Deletion limit.** With a limit set, a run that would delete more than that
percentage of the files on either side stops with an error instead. It only
applies from 10 deletions up, so tidying a small folder is never stopped. A run
by hand with force goes ahead.

**Bandwidth limit.** Copying pauses whenever the run gets ahead of the limit,
so it holds to that rate on average across all the job's files.

**Include patterns.** When a job has include patterns, only files that match
them are synced, and folders that hold no matching file are left out. Exclude
patterns still apply on top.

**Delta copies.** The existing copy is duplicated beside itself, only the
128 KiB blocks that differ from the source are rewritten in the duplicate, and
it is then renamed into place. An interrupted run never leaves a half-updated
file. It needs free space for a second copy. On a share that cannot copy files
by itself the duplicate passes over the network, so whole-file copies can be
faster there. A new file is always copied whole.

**Whole-file copies.** Written to a temporary file beside the target and then
renamed into place, so a half-written file is never visible.

**Archive.** Old revisions from one run go under
`<archive>/<YYYYMMDD-HHMMSS>/<original path>`. The default archive is
`.twinkeep/archive` inside the folder the revision came from, and that
folder is never synced.

**Real time.** The source (and for two-way jobs, the destination) is watched
for changes. A run starts once things have been quiet for `debounce_ms`.
Network shares often do not report changes, so set `rescan_secs` on a
two-way job to a share.

**Failsafes for real-time jobs.** A run that goes wrong can itself change
files, which would trigger the next run, and so on. Three things stop that:

- After a failed run the job waits before running again: 30 seconds, then
  double each time, up to 15 minutes. Changes made meanwhile are picked up by
  the retry. One clean run resets the wait.
- If a run copies a file that the run before also copied, and the file has
  not changed in between, the copy is not sticking (for example the
  destination does not keep file times). That is reported as an error, so the
  job backs off instead of copying the same file forever.
- If the folder cannot be watched, for example the source drive is not
  connected yet, setting up the watch is retried on the same schedule rather
  than the job stopping until the next restart.

**Checksum verification.** With `verify` on, each copy is read back and its
BLAKE3 checksum compared with the source. Both kinds of copy are checked before
they replace the existing file, so a bad copy is never kept. A delta copy that
does not match is redone as a whole-file copy. If the source changed while it
was being copied, that is reported and the file is copied again on the next
run. Verification reads both files in full, so it roughly doubles the time a
copy takes.

**Destination snapshots.** Reading through a large folder, above all on a
network share, can take far longer than copying the few files that changed.
With `snapshot.enabled` on, a one-way job saves what it found in the
destination, and later runs start from that saved picture plus what the job
has done since, instead of reading through the destination again. The source
is still read in full on every run. The saved picture is only right while
nothing else changes the destination, so it is checked and renewed:

- The destination is read in full again once the picture is older than
  `snapshot.full_scan_hours` (24 by default).
- Before each use, the top level of the destination is listed, which is one
  quick call, and must match. This catches a wiped or swapped drive.
- A run that had any error reads the destination in full next time. So does
  one that wrote to a name the destination also has in another case, as when
  renaming only the case of a folder was refused.
- A run you start by hand in the app, and `sync --full-scan`, read it in full.
- Changing the job's destination or exclusions starts a new picture.

The cost is that a file changed or deleted inside the destination by
something else is not put right until the next full read. Two-way jobs
cannot use a snapshot, because they have to see changes on both sides. The
picture is kept beside the job's other state, in `state/<job>.snapshot.json`.

**Shadow copies (Windows).** Windows will not let a file be read while
another program holds it open for itself alone, such as a mail store or an
open database. With `shadow_copy` on, when a copy fails for that reason the
job asks Windows for a shadow copy of the drive (a frozen picture of it) and
copies the file from there. One is made only when a file is actually locked,
at most once per drive per run, and it is deleted when the run ends. A shadow
copy left behind by a crash is deleted the next time one is needed. Making
one needs administrator rights, so turn on "Run as administrator" too.
Without them the file fails as before, with a message saying why. It works
for local drives, not network shares, and it helps with reading a locked
file, not with replacing one that is locked on the other side.

**Logs.** Each job has a log file in a `logs` folder beside the config file,
one JSON object per line. Runs that changed files, runs that failed, and runs
started by hand are logged, with a line for each top-level subfolder where
something changed or failed (files directly in the job's folder are listed as
`(top folder)`), and a line for every file that failed, was skipped, or was in
conflict. A failure that only repeats the one before is
logged once. A log is trimmed when it passes 512 KB.

**Jobs at the same time.** At most `max_parallel_jobs` runs go at once,
counting runs started by hand. A run that is due while all places are taken
waits, and shows as running while it does. Previews do not wait.

The app and the command line tool never run the same job at once; the second
waits. They coordinate through `state/<job>.lock`, which is empty and can
stay.

**Low priority.** On Windows the thread doing a run enters background mode,
which lowers its processor, disk and memory priority together and leaves the
window responsive. On Linux the thread's niceness is raised and its disk I/O
put in the lowest best-effort class. It is not available on macOS.

**Waking the computer (Windows).** For a job on a daily time or cron
schedule, a wake timer is set for one minute before the run, and the system
is held awake until the run ends. Timer jobs ("every N minutes") and
real-time jobs do not wake the computer. It needs TwinKeep left running
(the tray is enough) and "Allow wake timers" enabled in the Windows power
plan. It wakes from sleep, and from hibernate where the hardware allows, but
cannot start a computer that is shut down.

**Run as administrator (Windows).** With this on, the app restarts itself
with administrator rights when it starts, which makes Windows show its
permission prompt each time. If the prompt is declined the app carries on
without and says so. An administrator session often cannot see drive letters
mapped to network shares, so give such jobs `\\server\share` paths. The
command line tool has no such setting: run it from an administrator prompt.

**Safety checks.** A run refuses to start if the source or destination cannot
be reached. It also refuses if a side that had files is now empty and deletes
would be carried across, since that is what an unplugged drive or dropped
share looks like. A new two-way job refuses if both folders already have
files (see [Starting a two-way job](#how-it-behaves)). `--force` overrides
both.

A two-way job also refuses when a side has lost all, or nearly all (over 95%,
from 10 files up), of the files it synced before. `--force` overrides.

## Layout

```
crates/core   twinkeep-core: the engine, usable by any front end
  job.rs        job settings and validation
  config.rs     the TOML config file
  scan.rs       walks a folder
  plan.rs       decides what to do (no file access, easy to test)
  exec.rs       copies, delta copies, deletes
  archive.rs    old revisions and retention
  state.rs      what a two-way job remembers between runs
  joblog.rs     the per-job log files
  snapshot.rs   the remembered picture of a one-way job's destination
  compare.rs    comparing contents of files that differ only by time
  catalogue.rs  the catalogue of a job's source folder
  shadow.rs     reading locked files through a Windows shadow copy
  settings.rs   preferences that apply to every job
  platform.rs   low priority, wake timers and keep-awake, per operating system
  engine.rs     one full run of a job
  runner.rs     real-time watching, schedules, and the real-time failsafes
crates/cli    twinkeep: the command line front end
crates/app    twinkeep-desktop: the desktop app (Tauri)
  src/main.rs   commands the window calls, background runner, tray icon
  src/admin.rs  administrator rights on Windows
  src/autostart.rs  the start-up entry, through the portal in a Flatpak
  ui/           the window's page: plain HTML, CSS and JavaScript, no build step
  tests/ui.js   browser test of the page against a stand-in backend
packaging/flatpak  the Flatpak manifest, desktop entry and metainfo
```

```sh
cargo test                                  # engine and config tests
cargo clippy --all-targets -- -D warnings
cargo fmt --all --check
node crates/app/tests/ui.js                 # needs: npm install --no-save playwright
```

## Next steps

Not built yet:

- Starting with the computer, and running as a background service.
- Code-signing the installer, and publishing it as a GitHub release.
- A full audit that compares every file on both sides by checksum.
- Restoring a file from the archive through the app.
- Cached block checksums, so delta copies need not read the destination.
- Tagging PDFs by their contents, and searching inside them, in the catalogue.

Known limits:

- Symlinks are skipped.
- Only content and modification time are copied, not permissions or other metadata beyond what the OS copy keeps.
- File names that differ only by case are not reconciled between case-sensitive and case-insensitive file systems.
- A file that is a folder on the other side is skipped and reported.
- A real-time run reads through the whole source rather than only the changed paths. A destination snapshot spares it reading through the destination.
