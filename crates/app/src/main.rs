//! PassiveSync desktop app: a window and tray icon over `passivesync-core`.
//!
//! The window is the web page in `ui/`. It calls the commands below and
//! redraws when it hears a `changed` event. Jobs with a trigger run in the
//! background for as long as the app is open, including while the window is
//! hidden in the tray.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use passivesync_core::runner::{self, Event};
use passivesync_core::state::State;
use passivesync_core::{config, run_job, Config, Job, Report, RunOptions};
use serde::Serialize;
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};

/// How many past runs the Activity view keeps.
const ACTIVITY_LIMIT: usize = 200;

struct App {
    config_path: PathBuf,
    state_dir: PathBuf,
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
    activity: VecDeque<Activity>,
    /// Stop flag of the background runner now in charge, if any.
    runner_stop: Option<Arc<AtomicBool>>,
    pause_item: Option<CheckMenuItem<tauri::Wry>>,
}

#[derive(Clone, Default, Serialize)]
struct Status {
    running: bool,
    last: Option<Activity>,
}

/// How one run went.
#[derive(Clone, Serialize, PartialEq)]
struct Activity {
    at: String,
    job: String,
    ok: bool,
    text: String,
    details: Vec<String>,
}

#[derive(Serialize)]
struct JobView {
    job: Job,
    running: bool,
    last: Option<Activity>,
}

/// Everything the window shows, in one call.
#[derive(Serialize)]
struct Snapshot {
    jobs: Vec<JobView>,
    activity: Vec<Activity>,
    paused: bool,
    config_path: String,
    load_error: Option<String>,
}

type Shared<'a> = tauri::State<'a, Arc<App>>;

impl App {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn started(&self, job: &str) {
        self.lock()
            .status
            .entry(job.to_string())
            .or_default()
            .running = true;
    }

    /// Records a finished run. Background runs that found nothing to do are
    /// left out of the Activity view, as is an error that keeps repeating.
    fn finished(&self, job: &str, result: &Result<Report, String>, manual: bool) {
        let (ok, text, details, notable) = match result {
            Ok(report) => {
                let mut details: Vec<String> = Vec::new();
                for path in &report.conflicts {
                    details.push(format!(
                        "Conflict: {path} changed on both sides. Kept the newer, saved the other."
                    ));
                }
                for (path, reason) in &report.skipped {
                    details.push(format!("Skipped: {path} {reason}"));
                }
                for (path, error) in &report.errors {
                    details.push(format!("Failed: {path}: {error}"));
                }
                let text = if report.changed_anything() || !report.errors.is_empty() {
                    report.summary()
                } else {
                    "Up to date".to_string()
                };
                let notable = report.changed_anything() || !details.is_empty();
                (report.errors.is_empty(), text, details, notable)
            }
            Err(error) => (false, error.clone(), Vec::new(), true),
        };
        let entry = Activity {
            at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            job: job.to_string(),
            ok,
            text,
            details,
        };
        let mut inner = self.lock();
        let status = inner.status.entry(job.to_string()).or_default();
        status.running = false;
        let repeat = status.last.as_ref().is_some_and(|last| {
            !last.ok && !entry.ok && last.text == entry.text && last.details == entry.details
        });
        status.last = Some(entry.clone());
        if manual || (notable && !repeat) {
            inner.activity.push_front(entry);
            inner.activity.truncate(ACTIVITY_LIMIT);
        }
    }

    fn save(&self, inner: &Inner) -> Result<(), String> {
        if let Some(error) = &inner.load_error {
            return Err(format!(
                "The config file could not be read, so nothing was saved. Fix or remove {} and restart. ({error})",
                self.config_path.display()
            ));
        }
        inner.config.save(&self.config_path).map_err(text)
    }
}

fn text(error: anyhow::Error) -> String {
    format!("{error:#}")
}

fn changed(handle: &AppHandle) {
    let _ = handle.emit("changed", ());
}

/// Starts the background runner for the current jobs, replacing the one
/// before. The old one stops at its next tick, after any run in progress.
/// The engine never overlaps two runs of one job, so the handover is safe.
fn restart_runner(handle: &AppHandle) {
    let app = handle.state::<Arc<App>>().inner().clone();
    let (config, stop) = {
        let mut inner = app.lock();
        if let Some(old) = inner.runner_stop.take() {
            old.store(true, Ordering::Relaxed);
        }
        if inner.paused {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        inner.runner_stop = Some(stop.clone());
        (inner.config.clone(), stop)
    };
    let handle = handle.clone();
    thread::spawn(move || {
        // An error here only means no job has a trigger.
        let _ = runner::run_all(&config, &app.state_dir, &stop, &|event| {
            match event {
                Event::Started(job) => app.started(&job.name),
                Event::Finished(job, result) => {
                    let result = match result {
                        Ok(report) => Ok(report.clone()),
                        Err(error) => Err(format!("{error:#}")),
                    };
                    app.finished(&job.name, &result, false);
                }
            }
            changed(&handle);
        });
    });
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
                    last: status.last,
                }
            })
            .collect(),
        activity: inner.activity.iter().cloned().collect(),
        paused: inner.paused,
        config_path: app.config_path.display().to_string(),
        load_error: inner.load_error.clone(),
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
    job.validate().map_err(text)?;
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
            .and_then(|()| app.save(&inner));
        if let Err(error) = saved {
            inner.config = before;
            return Err(error);
        }
        if let Some(old) = original.filter(|old| *old != job.name) {
            // Carry what the job remembers over to its new name.
            let _ = std::fs::rename(
                State::file(&app.state_dir, &old),
                State::file(&app.state_dir, &job.name),
            );
            if let Some(status) = inner.status.remove(&old) {
                inner.status.insert(job.name.clone(), status);
            }
        }
    }
    restart_runner(&handle);
    changed(&handle);
    Ok(())
}

#[tauri::command(async)]
fn delete_job(handle: AppHandle, app: Shared, name: String) -> Result<(), String> {
    {
        let mut inner = app.lock();
        let before = inner.config.clone();
        inner.config.jobs.retain(|j| j.name != name);
        if let Err(error) = app.save(&inner) {
            inner.config = before;
            return Err(error);
        }
        inner.status.remove(&name);
        // A later job of the same name must not inherit this one's memory.
        let _ = std::fs::remove_file(State::file(&app.state_dir, &name));
    }
    restart_runner(&handle);
    changed(&handle);
    Ok(())
}

#[tauri::command(async)]
fn set_enabled(handle: AppHandle, app: Shared, name: String, enabled: bool) -> Result<(), String> {
    {
        let mut inner = app.lock();
        let job = inner
            .config
            .jobs
            .iter_mut()
            .find(|j| j.name == name)
            .ok_or_else(|| format!("no job named \"{name}\""))?;
        job.enabled = enabled;
        if let Err(error) = app.save(&inner) {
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
        let options = RunOptions {
            dry_run: false,
            force,
        };
        let result = run_job(&job, &app.state_dir, options).map_err(text);
        app.finished(&job.name, &result, true);
        changed(&handle);
    });
    Ok(())
}

/// What a run would do, one line per action, without changing anything.
#[tauri::command(async)]
fn preview(app: Shared, name: String) -> Result<Vec<String>, String> {
    let job = find_job(&app, &name)?;
    let options = RunOptions {
        dry_run: true,
        force: true,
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
    let open = MenuItem::with_id(handle, "open", "Open PassiveSync", true, None::<&str>)?;
    let pause =
        CheckMenuItem::with_id(handle, "pause", "Pause syncing", true, false, None::<&str>)?;
    let quit = MenuItem::with_id(handle, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(handle, &[&open, &pause, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("PassiveSync")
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
    let config_path = std::env::var_os("PASSIVESYNC_CONFIG")
        .map(PathBuf::from)
        .map(|path| std::path::absolute(&path).unwrap_or(path))
        .or_else(|| config::default_path().ok())
        .unwrap_or_else(|| PathBuf::from("passivesync-config.toml"));
    let mut inner = Inner::default();
    match Config::load(&config_path) {
        Ok(config) => inner.config = config,
        Err(error) => inner.load_error = Some(text(error)),
    }
    let app = Arc::new(App {
        state_dir: config::state_dir(&config_path),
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
        .manage(app)
        .invoke_handler(tauri::generate_handler![
            snapshot,
            save_job,
            delete_job,
            set_enabled,
            run_now,
            preview,
            set_paused
        ])
        .setup(|app| {
            let handle = app.handle();
            let has_tray = match build_tray(handle) {
                Ok(()) => true,
                Err(error) => {
                    log::warn!("no tray icon: {error}");
                    false
                }
            };
            app.manage(HasTray(has_tray));
            restart_runner(handle);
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
        .expect("starting PassiveSync");
}

struct HasTray(bool);
