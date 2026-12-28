//! TwinKeep desktop app: a window and tray icon over `twinkeep-core`.
//!
//! The window is the web page in `ui/`. It calls the commands below and
//! redraws when it hears a `changed` event. Jobs with a trigger run in the
//! background for as long as the app is open, including while the window is
//! hidden in the tray.

mod autostart;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime};

use serde::Serialize;
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;
use twinkeep_core::catalogue::{self, Catalogue, FileRow, Summary};
use twinkeep_core::config::Import;
use twinkeep_core::joblog::{self, Entry};
use twinkeep_core::runner::{self, Backoff, Event};
use twinkeep_core::scan::{self, FolderStats};
use twinkeep_core::state;
use twinkeep_core::{
    config, engine, run_job, run_job_with, Config, Job, Progress, Report, RunOptions, Settings,
    Theme, Trigger,
};

/// Passed when the app is opened at sign-in, so it starts in the tray
/// without putting its window in the way.
const MINIMIZED_FLAG: &str = "--minimized";

/// How many past runs the Activity view keeps.
const ACTIVITY_LIMIT: usize = 200;

/// How far back the timeline remembers runs, in days.
const MARK_DAYS: i64 = 8;
/// Most runs the timeline remembers for one job.
const MARK_LIMIT: usize = 3000;
/// Most forecast runs sent for one job.
const UPCOMING_LIMIT: usize = 200;
/// How the app writes local times.
const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

struct App {
    config_path: PathBuf,
    state_dir: PathBuf,
    log_dir: PathBuf,
    /// Asks the background measurer for a job's folder figures.
    measure_tx: Mutex<Option<Sender<String>>>,
    /// Catalogues read from disk or just built, by job name.
    catalogues: Mutex<HashMap<String, Arc<Catalogue>>>,
    /// Jobs whose catalogue is being built now.
    cataloguing: Mutex<HashSet<String>>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    config: Config,
    /// Set when the config file could not be read. Saving is refused while
    /// set, so a file with a typo in it is never overwritten.
    load_error: Option<String>,
    paused: bool,
    status: HashMap<String, Status>,
    activity: VecDeque<Entry>,
    /// Recent runs of each job for the timeline, oldest first. Unlike the
    /// log, this has the quiet runs too, from while the app has been open.
    marks: HashMap<String, VecDeque<Mark>>,
    /// Size of each job's source folder, once measured.
    folders: HashMap<String, Folder>,
    /// Jobs waiting to be measured.
    to_measure: HashSet<String>,
    /// The jobs running on their triggers in the background, each with the
    /// settings it was started with and the flag that stops it.
    runners: HashMap<String, (Job, Arc<AtomicBool>)>,
    /// Size and time of the config file as last read or written, to notice
    /// another program (such as the command line tool) changing it.
    config_seen: Option<(u64, SystemTime)>,
    pause_item: Option<CheckMenuItem<tauri::Wry>>,
}

#[derive(Clone, Default, Serialize)]
struct Status {
    running: bool,
    /// Local time the run under way started.
    started: Option<String>,
    /// How far along the run under way is.
    progress: Option<Progress>,
    last: Option<Entry>,
    /// Set while a failing real-time job waits to try again.
    retry: Option<Retry>,
}

/// One run on the timeline.
#[derive(Clone, Serialize)]
struct Mark {
    /// Local time the run finished.
    at: String,
    /// Local time it started, when known. Runs read back from the log only
    /// have the time they finished.
    started: Option<String>,
    ok: bool,
    changes: u64,
    errors: u64,
    /// What the run did, in one line.
    text: String,
}

impl Mark {
    fn of(entry: &Entry, started: Option<String>) -> Mark {
        Mark {
            at: entry.at.clone(),
            started,
            ok: entry.ok,
            changes: entry.changes,
            errors: entry.errors,
            text: entry.text.clone(),
        }
    }
}

/// Oldest time the timeline keeps, in the form the app writes times.
fn mark_cutoff() -> String {
    (chrono::Local::now() - chrono::TimeDelta::days(MARK_DAYS))
        .format(TIME_FORMAT)
        .to_string()
}

fn parse_time(at: &str) -> Option<chrono::DateTime<chrono::Local>> {
    use chrono::TimeZone;
    let naive = chrono::NaiveDateTime::parse_from_str(at, TIME_FORMAT).ok()?;
    chrono::Local.from_local_datetime(&naive).earliest()
}

#[derive(Clone, Serialize)]
struct Retry {
    /// Failed runs in a row.
    failures: u32,
    /// Local time of the next try, `HH:MM:SS`.
    at: String,
}

/// A job's source folder as last measured, or why it could not be.
#[derive(Clone, Serialize)]
struct Folder {
    stats: Option<FolderStats>,
    error: Option<String>,
}

#[derive(Serialize)]
struct JobView {
    job: Job,
    running: bool,
    /// Local time the run under way started.
    started: Option<String>,
    progress: Option<Progress>,
    last: Option<Entry>,
    retry: Option<Retry>,
    /// `None` until the folder has been measured.
    folder: Option<Folder>,
}

/// Sent to the window as a run moves along.
#[derive(Clone, Serialize)]
struct JobProgress<'a> {
    job: &'a str,
    progress: &'a Progress,
}

/// Everything the window shows, in one call.
#[derive(Serialize)]
struct Snapshot {
    jobs: Vec<JobView>,
    activity: Vec<Entry>,
    paused: bool,
    config_path: String,
    load_error: Option<String>,
    settings: Settings,
}

type Shared<'a> = tauri::State<'a, Arc<App>>;

impl App {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn started(&self, job: &str) {
        let mut inner = self.lock();
        let status = inner.status.entry(job.to_string()).or_default();
        status.running = true;
        status.started = Some(chrono::Local::now().format(TIME_FORMAT).to_string());
        status.progress = None;
        status.retry = None;
    }

    /// Notes how far a run has got and tells the window, which updates the
    /// one bar instead of drawing everything again.
    fn progress(&self, handle: &AppHandle, job: &str, progress: &Progress) {
        let mut inner = self.lock();
        let status = inner.status.entry(job.to_string()).or_default();
        status.progress = Some(progress.clone());
        drop(inner);
        let _ = handle.emit("progress", JobProgress { job, progress });
    }

    /// Records a finished run in the job's status, and in the Activity view
    /// and the job's log file if it is worth keeping: it changed files, had
    /// a problem, or was started by hand. A failure that only repeats the
    /// one before is recorded once.
    fn finished(&self, job: &str, result: &Result<Report, String>, manual: bool) {
        let (entry, notable) = Entry::from_run(job, result);
        // The folder is measured again when a run changed it, and when the
        // last attempt to measure it failed.
        let changed = result
            .as_ref()
            .is_ok_and(|report| report.changed_anything());
        let mut inner = self.lock();
        if changed || !inner.folders.get(job).is_some_and(|f| f.stats.is_some()) {
            self.measure(&mut inner, job);
        }
        let status = inner.status.entry(job.to_string()).or_default();
        status.running = false;
        status.progress = None;
        let started = status.started.take();
        let repeat = status.last.as_ref().is_some_and(|last| entry.repeats(last));
        status.last = Some(entry.clone());
        let cutoff = mark_cutoff();
        let marks = inner.marks.entry(job.to_string()).or_default();
        marks.push_back(Mark::of(&entry, started));
        while marks.len() > MARK_LIMIT || marks.front().is_some_and(|m| m.at < cutoff) {
            marks.pop_front();
        }
        if manual || (notable && !repeat) {
            if let Err(error) = joblog::append(&self.log_dir, &entry) {
                log::warn!("could not write the job log: {error}");
            }
            inner.activity.push_front(entry);
            inner.activity.truncate(ACTIVITY_LIMIT);
        }
    }

    fn retrying(&self, job: &str, failures: u32, after: std::time::Duration) {
        let at = chrono::Local::now() + after;
        self.lock().status.entry(job.to_string()).or_default().retry = Some(Retry {
            failures,
            at: at.format("%H:%M:%S").to_string(),
        });
    }

    /// Queues a job's source folder to be measured in the background.
    fn measure(&self, inner: &mut Inner, job: &str) {
        if inner.to_measure.insert(job.to_string()) {
            if let Some(tx) = &*self.measure_tx.lock().unwrap_or_else(|p| p.into_inner()) {
                let _ = tx.send(job.to_string());
            }
        }
    }

    fn save(&self, inner: &mut Inner) -> Result<(), String> {
        if let Some(error) = &inner.load_error {
            return Err(format!(
                "The config file could not be read, so nothing was saved. Fix or remove {} and restart. ({error})",
                self.config_path.display()
            ));
        }
        inner.config.save(&self.config_path).map_err(text)?;
        inner.config_seen = fingerprint(&self.config_path);
        Ok(())
    }

    /// Reads the config file again if another program has changed it since
    /// the app last read or wrote it. Returns whether it did. A file that no
    /// longer reads is noted, and saving is refused until it is fixed.
    fn refresh(&self, inner: &mut Inner) -> bool {
        let now = fingerprint(&self.config_path);
        if now == inner.config_seen {
            return false;
        }
        inner.config_seen = now;
        match Config::load(&self.config_path) {
            Ok(config) => {
                log::info!(
                    "{} was changed elsewhere; read it again",
                    self.config_path.display()
                );
                let added: Vec<String> = config
                    .jobs
                    .iter()
                    .filter(|job| inner.config.job(&job.name).is_none())
                    .map(|job| job.name.clone())
                    .collect();
                engine::configure(&config.settings);
                inner.config = config;
                inner.load_error = None;
                for name in added {
                    self.measure(inner, &name);
                }
            }
            Err(error) => inner.load_error = Some(text(error)),
        }
        true
    }
}

/// Size and modified time of a file, or `None` when it is not there.
fn fingerprint(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// How often the app looks for changes made to the config file elsewhere.
const CONFIG_CHECK: Duration = Duration::from_secs(2);

/// Watches the config file for changes made by another program, and picks
/// them up.
fn start_config_watch(handle: &AppHandle) {
    let handle = handle.clone();
    thread::spawn(move || loop {
        thread::sleep(CONFIG_CHECK);
        let app = handle.state::<Arc<App>>().inner().clone();
        let reloaded = app.refresh(&mut app.lock());
        if reloaded {
            restart_runner(&handle);
            changed(&handle);
        }
    });
}

fn text(error: anyhow::Error) -> String {
    format!("{error:#}")
}

fn changed(handle: &AppHandle) {
    let _ = handle.emit("changed", ());
}

/// Starts the thread that measures job folders, one at a time, and queues
/// every job. Walking a large folder takes a while, so the window never
/// waits for it: the figures appear when they are ready.
fn start_measurer(handle: &AppHandle) {
    let app = handle.state::<Arc<App>>().inner().clone();
    let (tx, rx) = mpsc::channel::<String>();
    *app.measure_tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    {
        let mut inner = app.lock();
        let names: Vec<String> = inner.config.jobs.iter().map(|j| j.name.clone()).collect();
        for name in names {
            app.measure(&mut inner, &name);
        }
    }
    let handle = handle.clone();
    thread::spawn(move || {
        for name in rx {
            let job = {
                let mut inner = app.lock();
                inner.to_measure.remove(&name);
                inner.config.jobs.iter().find(|j| j.name == name).cloned()
            };
            let Some(job) = job else { continue };
            let measured = job
                .filter()
                .and_then(|filter| scan::measure(&job.source, &filter));
            let folder = match measured {
                Ok(stats) => Folder {
                    stats: Some(stats),
                    error: None,
                },
                Err(error) => Folder {
                    stats: None,
                    error: Some(text(error)),
                },
            };
            {
                let mut inner = app.lock();
                // The job may have been deleted or pointed elsewhere meanwhile.
                if inner
                    .config
                    .jobs
                    .iter()
                    .any(|j| j.name == name && j.source == job.source)
                {
                    inner.folders.insert(name, folder);
                }
            }
            changed(&handle);
        }
    });
}

/// Puts the jobs running in the background in step with the config: starts
/// the enabled jobs with a trigger that are not running yet, stops those
/// that were removed, turned off or paused, and restarts only those whose
/// settings changed. Jobs left as they were carry on undisturbed, so editing
/// one job does not set off the others.
///
/// A job told to stop finishes any run in progress first. The engine never
/// overlaps two runs of one job, so a restarted job waits for that run.
fn restart_runner(handle: &AppHandle) {
    let app = handle.state::<Arc<App>>().inner().clone();
    let mut inner = app.lock();
    let wanted: HashMap<String, Job> = if inner.paused {
        HashMap::new()
    } else {
        inner
            .config
            .jobs
            .iter()
            .filter(|job| job.enabled && job.trigger != Trigger::Manual)
            .map(|job| (job.name.clone(), job.clone()))
            .collect()
    };
    let stale: Vec<String> = inner
        .runners
        .iter()
        .filter(|(name, (job, _))| wanted.get(*name) != Some(job))
        .map(|(name, _)| name.clone())
        .collect();
    for name in stale {
        if let Some((_, stop)) = inner.runners.remove(&name) {
            stop.store(true, Ordering::Relaxed);
        }
        // A restarted job starts afresh, with no wait pending.
        if let Some(status) = inner.status.get_mut(&name) {
            status.retry = None;
        }
    }
    for (name, job) in wanted {
        if inner.runners.contains_key(&name) {
            continue;
        }
        let stop = Arc::new(AtomicBool::new(false));
        inner.runners.insert(name, (job.clone(), stop.clone()));
        let (app, handle) = (app.clone(), handle.clone());
        thread::spawn(move || {
            runner::run_job_trigger(
                &job,
                &app.state_dir,
                &stop,
                &|event| {
                    // A job that has been replaced keeps quiet about the
                    // run it is finishing, apart from its result.
                    match event {
                        Event::Started(job) => app.started(&job.name),
                        Event::Finished(job, result) => {
                            let result = match result {
                                Ok(report) => Ok(report.clone()),
                                Err(error) => Err(format!("{error:#}")),
                            };
                            app.finished(&job.name, &result, false);
                        }
                        Event::Retrying {
                            job,
                            failures,
                            after,
                        } => {
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            app.retrying(&job.name, failures, after)
                        }
                        Event::Progress(job, progress) => {
                            app.progress(&handle, &job.name, progress);
                            return;
                        }
                    }
                    changed(&handle);
                },
                Backoff::default(),
            );
        });
    }
}

#[tauri::command(async)]
fn snapshot(app: Shared) -> Snapshot {
    let inner = app.lock();
    Snapshot {
        jobs: inner
            .config
            .jobs
            .iter()
            .map(|job| {
                let status = inner.status.get(&job.name).cloned().unwrap_or_default();
                JobView {
                    job: job.clone(),
                    running: status.running,
                    started: status.started,
                    progress: status.progress,
                    last: status.last,
                    retry: status.retry,
                    folder: inner.folders.get(&job.name).cloned(),
                }
            })
            .collect(),
        activity: inner.activity.iter().cloned().collect(),
        paused: inner.paused,
        config_path: app.config_path.display().to_string(),
        load_error: inner.load_error.clone(),
        settings: inner.config.settings.clone(),
    }
}

/// Adds a job, or with `original` set, replaces the job of that name.
#[tauri::command(async)]
fn save_job(
    handle: AppHandle,
    app: Shared,
    original: Option<String>,
    job: Job,
) -> Result<(), String> {
    // Start from what is in the file now, in case it was changed elsewhere.
    app.refresh(&mut app.lock());
    job.validate().map_err(text)?;
    // A two-way job has to start with one folder empty. This is checked
    // when the job is new or its folders or direction change, so other
    // edits are never held up by it.
    let old = original.as_ref().and_then(|name| {
        app.lock()
            .config
            .jobs
            .iter()
            .find(|j| &j.name == name)
            .cloned()
    });
    let set_up_anew = old.is_none_or(|old| {
        old.mode != job.mode || old.source != job.source || old.destination != job.destination
    });
    if set_up_anew {
        engine::check_two_way_setup(&job, &app.state_dir).map_err(text)?;
    }
    {
        let mut inner = app.lock();
        let before = inner.config.clone();
        match &original {
            Some(name) => {
                let slot = inner
                    .config
                    .jobs
                    .iter_mut()
                    .find(|j| &j.name == name)
                    .ok_or_else(|| format!("no job named \"{name}\""))?;
                *slot = job.clone();
            }
            None => inner.config.jobs.push(job.clone()),
        }
        let saved = inner
            .config
            .validate()
            .map_err(text)
            .and_then(|()| app.save(&mut inner));
        if let Err(error) = saved {
            inner.config = before;
            return Err(error);
        }
        if let Some(old) = original.filter(|old| *old != job.name) {
            // Carry what the job remembers over to its new name.
            state::rename_job(&app.state_dir, &old, &job.name);
            let _ = std::fs::rename(
                joblog::file(&app.log_dir, &old),
                joblog::file(&app.log_dir, &job.name),
            );
            app.catalogues
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&old);
            if let Some(status) = inner.status.remove(&old) {
                inner.status.insert(job.name.clone(), status);
            }
            if let Some(marks) = inner.marks.remove(&old) {
                inner.marks.insert(job.name.clone(), marks);
            }
            inner.folders.remove(&old);
        }
        // The source or what is left out may have changed.
        inner.folders.remove(&job.name);
        app.measure(&mut inner, &job.name);
    }
    restart_runner(&handle);
    changed(&handle);
    Ok(())
}

#[tauri::command(async)]
fn delete_job(handle: AppHandle, app: Shared, name: String) -> Result<(), String> {
    // Start from what is in the file now, in case it was changed elsewhere.
    app.refresh(&mut app.lock());
    {
        let mut inner = app.lock();
        let before = inner.config.clone();
        inner.config.jobs.retain(|j| j.name != name);
        if let Err(error) = app.save(&mut inner) {
            inner.config = before;
            return Err(error);
        }
        inner.status.remove(&name);
        inner.marks.remove(&name);
        inner.folders.remove(&name);
        // A later job of the same name must not inherit this one's memory.
        state::forget_job(&app.state_dir, &name);
        app.catalogues
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&name);
        let _ = joblog::clear(&app.log_dir, &name);
    }
    restart_runner(&handle);
    changed(&handle);
    Ok(())
}

/// A catalogue as the window shows it: the figures, without the file list.
#[derive(Serialize)]
struct CatalogueView {
    job: String,
    root: String,
    built_at: String,
    took_ms: u64,
    summary: Summary,
}

impl CatalogueView {
    fn of(cat: &Catalogue) -> CatalogueView {
        CatalogueView {
            job: cat.job.clone(),
            root: cat.root.display().to_string(),
            built_at: cat.built_at.clone(),
            took_ms: cat.took_ms,
            summary: cat.summary.clone(),
        }
    }
}

/// Sent to the window while a catalogue is built.
#[derive(Clone, Serialize)]
struct CatalogueProgress<'a> {
    job: &'a str,
    progress: &'a Progress,
}

fn cached_catalogue(app: &App, name: &str) -> Option<Arc<Catalogue>> {
    let mut cache = app.catalogues.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(cat) = cache.get(name) {
        return Some(cat.clone());
    }
    let cat = Arc::new(catalogue::load(&app.state_dir, name)?);
    cache.insert(name.to_string(), cat.clone());
    Some(cat)
}

/// The job's last catalogue, if it has one.
#[tauri::command(async)]
fn catalogue(app: Shared, name: String) -> Option<CatalogueView> {
    cached_catalogue(&app, &name).map(|cat| CatalogueView::of(&cat))
}

/// Reads the job's source folder and catalogues it. Takes a while for a
/// large folder, so it reports progress as it goes.
#[tauri::command(async)]
fn build_catalogue(handle: AppHandle, app: Shared, name: String) -> Result<CatalogueView, String> {
    let job = find_job(&app, &name)?;
    if !app
        .cataloguing
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(name.clone())
    {
        return Err("This job's catalogue is already being built.".to_string());
    }
    let result = catalogue::build(&job, &|progress| {
        let _ = handle.emit(
            "catalogue-progress",
            CatalogueProgress {
                job: &name,
                progress,
            },
        );
    });
    app.cataloguing
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&name);
    let cat = result.map_err(text)?;
    if let Err(error) = catalogue::save(&app.state_dir, &cat) {
        log::warn!("could not save the catalogue: {error:#}");
    }
    let view = CatalogueView::of(&cat);
    app.catalogues
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(name, Arc::new(cat));
    Ok(view)
}

#[derive(Serialize)]
struct Found {
    rows: Vec<FileRow>,
    found: usize,
}

/// Files in the job's last catalogue whose path has every word of `query`.
#[tauri::command(async)]
fn search_catalogue(app: Shared, name: String, query: String) -> Result<Found, String> {
    let cat = cached_catalogue(&app, &name).ok_or("This job has no catalogue yet.")?;
    let (rows, found) = cat.search(&query, 200);
    Ok(Found { rows, found })
}

#[tauri::command(async)]
fn set_enabled(handle: AppHandle, app: Shared, name: String, enabled: bool) -> Result<(), String> {
    // Start from what is in the file now, in case it was changed elsewhere.
    app.refresh(&mut app.lock());
    {
        let mut inner = app.lock();
        let job = inner
            .config
            .jobs
            .iter_mut()
            .find(|j| j.name == name)
            .ok_or_else(|| format!("no job named \"{name}\""))?;
        job.enabled = enabled;
        if let Err(error) = app.save(&mut inner) {
            if let Some(job) = inner.config.jobs.iter_mut().find(|j| j.name == name) {
                job.enabled = !enabled;
            }
            return Err(error);
        }
    }
    restart_runner(&handle);
    changed(&handle);
    Ok(())
}

fn find_job(app: &App, name: &str) -> Result<Job, String> {
    app.lock()
        .config
        .job(name)
        .cloned()
        .ok_or_else(|| format!("no job named \"{name}\""))
}

/// Starts a run in the background and returns at once. The result arrives
/// through the job's status.
#[tauri::command(async)]
fn run_now(handle: AppHandle, app: Shared, name: String, force: bool) -> Result<(), String> {
    let job = find_job(&app, &name)?;
    let app = app.inner().clone();
    thread::spawn(move || {
        app.started(&job.name);
        changed(&handle);
        // A run started by hand checks the destination itself, even for
        // a job that normally trusts its snapshot.
        let options = RunOptions {
            dry_run: false,
            force,
            full_scan: true,
        };
        let result = run_job_with(&job, &app.state_dir, options, &|progress| {
            app.progress(&handle, &job.name, progress)
        })
        .map_err(text);
        app.finished(&job.name, &result, true);
        changed(&handle);
    });
    Ok(())
}

/// Asks a running job to stop after the file it is on. The rest is left
/// for the next run.
#[tauri::command]
fn stop_job(app: Shared, name: String) -> Result<(), String> {
    let running = app
        .lock()
        .status
        .get(&name)
        .is_some_and(|status| status.running);
    if running {
        twinkeep_core::engine::request_stop(&name);
    }
    Ok(())
}

/// What a run would do, one line per action, without changing anything.
#[tauri::command(async)]
fn preview(app: Shared, name: String) -> Result<Vec<String>, String> {
    let job = find_job(&app, &name)?;
    let options = RunOptions {
        dry_run: true,
        force: true,
        full_scan: true,
    };
    let report = run_job(&job, &app.state_dir, options).map_err(text)?;
    let skipped = report
        .skipped
        .iter()
        .map(|(path, reason)| format!("skip  {path}  ({reason})"));
    Ok(report
        .planned
        .iter()
        .map(|action| action.describe())
        .chain(skipped)
        .collect())
}

fn apply_theme(handle: &AppHandle, theme: Theme) {
    if let Some(window) = handle.get_webview_window("main") {
        // `None` follows the operating system. This colours the title bar;
        // the page colours itself from the same setting.
        let _ = window.set_theme(match theme {
            Theme::System => None,
            Theme::Light => Some(tauri::Theme::Light),
            Theme::Dark => Some(tauri::Theme::Dark),
        });
    }
}

#[tauri::command(async)]
fn save_settings(handle: AppHandle, app: Shared, settings: Settings) -> Result<(), String> {
    // Start from what is in the file now, in case it was changed elsewhere.
    app.refresh(&mut app.lock());
    settings.validate().map_err(text)?;
    let before = {
        let mut inner = app.lock();
        let before = std::mem::replace(&mut inner.config.settings, settings.clone());
        if let Err(error) = app.save(&mut inner) {
            inner.config.settings = before;
            return Err(error);
        }
        before
    };
    // Outside the lock: in a sandbox the desktop may ask the user first.
    if before.start_at_login != settings.start_at_login {
        if let Err(error) = autostart::apply(&handle, settings.start_at_login) {
            // Keep the preference honest about what the system will do.
            let mut inner = app.lock();
            inner.config.settings.start_at_login = before.start_at_login;
            let _ = app.save(&mut inner);
            return Err(error);
        }
    }
    engine::configure(&settings);
    apply_theme(&handle, settings.theme);
    // Only matters when the file was changed elsewhere and read again above.
    restart_runner(&handle);
    changed(&handle);
    Ok(())
}

/// A job's log, newest first, and where it is kept.
#[derive(Serialize)]
struct JobLog {
    entries: Vec<Entry>,
    path: String,
}

/// How many log entries the window shows.
const LOG_SHOWN: usize = 300;

#[tauri::command(async)]
fn job_log(app: Shared, name: String) -> Result<JobLog, String> {
    Ok(JobLog {
        entries: joblog::read(&app.log_dir, &name, LOG_SHOWN).map_err(|e| e.to_string())?,
        path: joblog::file(&app.log_dir, &name).display().to_string(),
    })
}

#[tauri::command(async)]
fn clear_job_log(app: Shared, name: String) -> Result<(), String> {
    joblog::clear(&app.log_dir, &name).map_err(|e| e.to_string())
}

/// A job's line on the timeline.
#[derive(Serialize)]
struct Lane {
    name: String,
    /// Runs since the start of the range, oldest first.
    marks: Vec<Mark>,
    /// When it is due to run on its own, up to the end of the range.
    upcoming: Vec<String>,
}

#[derive(Serialize)]
struct Timeline {
    /// The app's local time now, which the page draws the timeline around.
    now: String,
    lanes: Vec<Lane>,
}

/// When a job with this trigger would run on its own over the next
/// `hours`, for the preview in the job editor.
#[tauri::command(async)]
fn forecast(trigger: Trigger, hours: u32) -> Result<Vec<String>, String> {
    trigger.check().map_err(text)?;
    let now = chrono::Local::now();
    let until = now + chrono::TimeDelta::hours(hours.into());
    Ok(trigger
        .upcoming(None, now, until, UPCOMING_LIMIT)
        .iter()
        .map(|t| t.format(TIME_FORMAT).to_string())
        .collect())
}

/// Runs of every job from `back_hours` ago, and the runs due in the next
/// `ahead_hours`.
#[tauri::command(async)]
fn timeline(app: Shared, back_hours: u32, ahead_hours: u32) -> Timeline {
    let now = chrono::Local::now();
    let from = (now - chrono::TimeDelta::hours(back_hours.into()))
        .format(TIME_FORMAT)
        .to_string();
    let until = now + chrono::TimeDelta::hours(ahead_hours.into());
    let inner = app.lock();
    let lanes = inner
        .config
        .jobs
        .iter()
        .map(|job| {
            let marks: Vec<Mark> = inner
                .marks
                .get(&job.name)
                .map(|marks| marks.iter().filter(|m| m.at >= from).cloned().collect())
                .unwrap_or_default();
            let last = inner
                .marks
                .get(&job.name)
                .and_then(|marks| marks.back())
                .map(|m| m.at.as_str())
                .or_else(|| {
                    let status = inner.status.get(&job.name)?;
                    status.last.as_ref().map(|e| e.at.as_str())
                })
                .and_then(parse_time);
            let upcoming = if job.enabled {
                job.trigger
                    .upcoming(last, now, until, UPCOMING_LIMIT)
                    .iter()
                    .map(|t| t.format(TIME_FORMAT).to_string())
                    .collect()
            } else {
                Vec::new()
            };
            Lane {
                name: job.name.clone(),
                marks,
                upcoming,
            }
        })
        .collect();
    Timeline {
        now: now.format(TIME_FORMAT).to_string(),
        lanes,
    }
}

/// Writes every job to a file the person picked.
#[tauri::command(async)]
fn export_jobs(app: Shared, path: PathBuf) -> Result<usize, String> {
    let config = app.lock().config.clone();
    config.export_jobs(&path).map_err(text)?;
    Ok(config.jobs.len())
}

/// Adds the jobs in a file the person picked. They arrive turned off.
#[tauri::command(async)]
fn import_jobs(handle: AppHandle, app: Shared, path: PathBuf) -> Result<Import, String> {
    // Start from what is in the file now, in case it was changed elsewhere.
    app.refresh(&mut app.lock());
    let import = {
        let mut inner = app.lock();
        let before = inner.config.clone();
        let import = inner.config.import_jobs(&path).map_err(text)?;
        if let Err(error) = app.save(&mut inner) {
            inner.config = before;
            return Err(error);
        }
        for name in &import.added {
            // Nothing left behind by an old job of the same name applies.
            inner.status.remove(name);
            inner.marks.remove(name);
            state::forget_job(&app.state_dir, name);
            app.catalogues
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(name);
            let _ = joblog::clear(&app.log_dir, name);
            app.measure(&mut inner, name);
        }
        import
    };
    restart_runner(&handle);
    changed(&handle);
    Ok(import)
}

fn apply_paused(handle: &AppHandle, paused: bool) {
    let app = handle.state::<Arc<App>>();
    {
        let mut inner = app.lock();
        inner.paused = paused;
        if let Some(item) = &inner.pause_item {
            let _ = item.set_checked(paused);
        }
    }
    restart_runner(handle);
    changed(handle);
}

#[tauri::command(async)]
fn set_paused(handle: AppHandle, paused: bool) {
    apply_paused(&handle, paused);
}

fn show_window(handle: &AppHandle) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn build_tray(handle: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(handle, "open", "Open TwinKeep", true, None::<&str>)?;
    let pause =
        CheckMenuItem::with_id(handle, "pause", "Pause syncing", true, false, None::<&str>)?;
    let quit = MenuItem::with_id(handle, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(handle, &[&open, &pause, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("TwinKeep")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|handle, event| match event.id().as_ref() {
            "open" => show_window(handle),
            "pause" => {
                let paused = !handle.state::<Arc<App>>().lock().paused;
                apply_paused(handle, paused);
            }
            "quit" => handle.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = handle.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(handle)?;
    handle.state::<Arc<App>>().lock().pause_item = Some(pause);
    Ok(())
}

fn main() {
    // Bring the pre-rename storage over before anything reads or writes it.
    if let Some(report) = twinkeep_core::migrate::migrate_default_storage() {
        log::info!("{}", report.summary);
        for warning in &report.warnings {
            log::warn!("{warning}");
        }
    }
    let config_path = std::env::var_os("TWINKEEP_CONFIG")
        .or_else(|| std::env::var_os(twinkeep_core::migrate::LEGACY_CONFIG_ENV))
        .map(PathBuf::from)
        .map(|path| std::path::absolute(&path).unwrap_or(path))
        .or_else(|| config::default_path().ok())
        .unwrap_or_else(|| PathBuf::from("twinkeep-config.toml"));
    let mut inner = Inner::default();
    match Config::load(&config_path) {
        Ok(config) => {
            // Show how each job last went, from its log, until it runs again,
            // and put its logged runs on the timeline.
            let log_dir = joblog::log_dir(&config_path);
            let cutoff = mark_cutoff();
            for job in &config.jobs {
                let entries = joblog::read(&log_dir, &job.name, 500).unwrap_or_default();
                if let Some(last) = entries.first() {
                    inner.status.entry(job.name.clone()).or_default().last = Some(last.clone());
                }
                let marks: VecDeque<Mark> = entries
                    .iter()
                    .rev()
                    .filter(|e| e.at >= cutoff)
                    .map(|e| Mark::of(e, None))
                    .collect();
                inner.marks.insert(job.name.clone(), marks);
            }
            inner.config = config;
        }
        Err(error) => inner.load_error = Some(text(error)),
    }
    engine::configure(&inner.config.settings);

    let theme = inner.config.settings.theme;
    let start_at_login = inner.config.settings.start_at_login;
    let minimized = std::env::args().any(|arg| arg == MINIMIZED_FLAG);
    inner.config_seen = fingerprint(&config_path);
    let app = Arc::new(App {
        measure_tx: Mutex::new(None),
        catalogues: Mutex::default(),
        cataloguing: Mutex::default(),
        state_dir: config::state_dir(&config_path),
        log_dir: joblog::log_dir(&config_path),
        config_path,
        inner: Mutex::new(inner),
    });

    tauri::Builder::default()
        // A second copy would run the same jobs at the same time, so
        // starting the app again just brings the first window forward.
        .plugin(tauri_plugin_single_instance::init(|handle, _, _| {
            show_window(handle)
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![MINIMIZED_FLAG]),
        ))
        .manage(app)
        .invoke_handler(tauri::generate_handler![
            snapshot,
            save_job,
            delete_job,
            set_enabled,
            run_now,
            stop_job,
            preview,
            set_paused,
            job_log,
            clear_job_log,
            timeline,
            forecast,
            save_settings,
            export_jobs,
            import_jobs,
            catalogue,
            build_catalogue,
            search_catalogue
        ])
        .setup(move |app| {
            let handle = app.handle();
            let has_tray = match build_tray(handle) {
                Ok(()) => true,
                Err(error) => {
                    log::warn!("no tray icon: {error}");
                    false
                }
            };
            app.manage(HasTray(has_tray));
            apply_theme(handle, theme);
            // The preference is the truth: put the system entry in step with
            // it, in case the config file was edited or the app was moved.
            // On its own thread, as the desktop may ask the user first.
            let autostart_handle = handle.clone();
            thread::spawn(move || {
                // Bring the pre-rename start-up entry over (or clear it when
                // the preference is off) before the repair pass runs.
                let sandboxed = cfg!(target_os = "linux") && autostart::sandboxed();
                if let Some(report) =
                    twinkeep_core::migrate::migrate_autostart(start_at_login, sandboxed)
                {
                    log::info!("{}", report.summary);
                    for warning in &report.warnings {
                        log::warn!("{warning}");
                    }
                }
                if let Err(error) = autostart::apply_at_launch(&autostart_handle, start_at_login) {
                    log::warn!("{error}");
                }
            });
            // The window starts hidden. Opened at sign-in it stays in the
            // tray, unless there is no tray to bring it back from.
            if !(minimized && has_tray) {
                show_window(handle);
            }
            restart_runner(handle);
            start_measurer(handle);
            start_config_watch(handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window keeps the app syncing from the tray. With
            // no tray there would be no way back, so then closing quits.
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.state::<HasTray>().0 {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("starting TwinKeep");
}

struct HasTray(bool);
