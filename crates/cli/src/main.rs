//! `twinkeep`: manage jobs, run one now, or keep them all running.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use twinkeep_core::catalogue;
use twinkeep_core::runner::Event;
use twinkeep_core::{
    joblog, run_job, runner, snapshot, ArchivePolicy, Config, CopyMode, Job, Report, RunOptions,
    SnapshotPolicy, SyncMode, Trigger,
};

#[derive(Parser)]
#[command(name = "twinkeep", version, about = "Sync files and folders")]
struct Cli {
    /// Config file. Defaults to the per-user config folder.
    #[arg(long, global = true, env = "TWINKEEP_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Add, list, show, remove, export or import jobs.
    #[command(subcommand)]
    Job(JobCommand),
    /// Run one job now.
    Sync {
        name: String,
        /// Show what would happen without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Go ahead even when a side looks unexpectedly empty.
        #[arg(long)]
        force: bool,
        /// Walk the destination even if the job keeps a snapshot of it.
        #[arg(long)]
        full_scan: bool,
    },
    /// Keep running every enabled real-time and scheduled job until stopped.
    Run,
    /// Show a job's log, newest first.
    Log {
        name: String,
        /// Only runs that had a problem.
        #[arg(long)]
        errors: bool,
        /// How many entries to show.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Catalogue a job's source folder: file types, sizes, ages, largest
    /// files, duplicates and names other systems may refuse.
    Catalogue {
        name: String,
        /// Find files in the last catalogue instead of building a new one.
        /// Words must all appear in the path; a word like `.pdf` matches
        /// the extension.
        #[arg(long, value_name = "WORDS")]
        search: Option<String>,
        /// Print the figures as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum JobCommand {
    /// Add a job.
    Add(Box<AddJob>),
    /// List jobs.
    List,
    /// Write every job to a file, to back them up or move them.
    Export { file: PathBuf },
    /// Add the jobs from an exported file. They arrive turned off.
    Import { file: PathBuf },
    /// Show one job's settings.
    Show { name: String },
    /// Remove a job. Synced files are left alone.
    Remove { name: String },
}

#[derive(Args)]
struct AddJob {
    name: String,
    /// Folder to sync from.
    #[arg(long)]
    source: PathBuf,
    /// Folder to sync to: local, or on a network share.
    #[arg(long)]
    destination: PathBuf,
    #[arg(long, value_enum, default_value = "one-way")]
    mode: ModeArg,
    #[arg(long, value_enum, default_value = "whole-file")]
    copy: CopyArg,
    /// Run when files change.
    #[arg(long, group = "trigger")]
    realtime: bool,
    /// Run every this many seconds.
    #[arg(long, value_name = "SECONDS", group = "trigger")]
    every: Option<u64>,
    /// Run on a cron schedule: "sec min hour day-of-month month day-of-week".
    #[arg(long, value_name = "EXPRESSION", group = "trigger")]
    cron: Option<String>,
    /// With --realtime, also run every this many seconds. Use for shares,
    /// which often do not report changes.
    #[arg(long, value_name = "SECONDS", requires = "realtime")]
    rescan: Option<u64>,
    /// Keep old revisions of files that are overwritten or deleted.
    #[arg(long)]
    archive: bool,
    /// Folder for old revisions. Defaults to .twinkeep/archive in the
    /// folder the revision came from.
    #[arg(long, value_name = "FOLDER", requires = "archive")]
    archive_path: Option<PathBuf>,
    /// Delete archived revisions older than this many days.
    #[arg(long, value_name = "DAYS", requires = "archive")]
    archive_retention_days: Option<u32>,
    /// Read each copy back and check it against the source by checksum.
    #[arg(long)]
    verify: bool,
    /// One-way jobs: remember what is in the destination between runs
    /// instead of walking it every time. Faster for large folders.
    #[arg(long)]
    snapshot: bool,
    /// With --snapshot, walk the destination in full at least this often.
    #[arg(
        long,
        value_name = "HOURS",
        default_value_t = 24,
        requires = "snapshot"
    )]
    snapshot_full_scan_hours: u32,
    /// Read a file another program has locked from a shadow copy.
    /// Needs administrator rights.
    #[cfg(windows)]
    #[arg(long)]
    shadow_copy: bool,
    /// Do not carry deletions across.
    #[arg(long)]
    keep_deleted: bool,
    /// Glob pattern to leave out. Repeat for more.
    #[arg(long, value_name = "GLOB")]
    exclude: Vec<String>,
    /// Glob pattern for the files to sync; others are left out. Repeat for
    /// more.
    #[arg(long, value_name = "GLOB")]
    include: Vec<String>,
    /// When a file's size matches but its time does not, compare contents
    /// before copying it. Always done on a job's first run.
    #[arg(long)]
    compare_contents: bool,
    /// Stop instead of deleting more than this percentage of a side's files
    /// in one run (applies from 10 deletions up).
    #[arg(long, value_name = "PERCENT")]
    max_delete_percent: Option<u8>,
    /// Most kilobytes per second to copy.
    #[arg(long, value_name = "KB_PER_SEC")]
    bandwidth_limit: Option<u32>,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    OneWay,
    TwoWay,
}

#[derive(Clone, Copy, ValueEnum)]
enum CopyArg {
    WholeFile,
    Delta,
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_secs()
        .init();
    if let Err(e) = real_main() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<()> {
    let cli = Cli::parse();
    // Bring the pre-rename storage over before anything reads or writes it.
    if cli.config.is_none()
        && std::env::var_os(twinkeep_core::migrate::LEGACY_CONFIG_ENV).is_none()
    {
        if let Some(report) = twinkeep_core::migrate::migrate_default_storage() {
            log::info!("{}", report.summary);
            for warning in &report.warnings {
                log::warn!("{warning}");
            }
        }
    }
    let config_path = match cli
        .config
        .or_else(|| std::env::var_os(twinkeep_core::migrate::LEGACY_CONFIG_ENV).map(PathBuf::from))
    {
        Some(path) => std::path::absolute(path)?,
        None => twinkeep_core::config::default_path()?,
    };
    let state_dir = twinkeep_core::config::state_dir(&config_path);
    let log_dir = joblog::log_dir(&config_path);
    let mut config = Config::load(&config_path)?;
    twinkeep_core::engine::configure(&config.settings);
    let find = |config: &Config, name: &str| -> Result<Job> {
        config
            .job(name)
            .cloned()
            .ok_or_else(|| anyhow!("no job named \"{name}\""))
    };

    match cli.command {
        Command::Job(JobCommand::Add(add)) => {
            if config.job(&add.name).is_some() {
                bail!("a job named \"{}\" already exists", add.name);
            }
            let job = add.into_job()?;
            twinkeep_core::engine::check_two_way_setup(&job, &state_dir)?;
            config.jobs.push(job);
            config.save(&config_path)?;
            println!("Job added to {}", config_path.display());
        }
        Command::Job(JobCommand::List) => {
            if config.jobs.is_empty() {
                println!("No jobs yet. Add one with: twinkeep job add --help");
            }
            for job in &config.jobs {
                println!(
                    "{}{}\n  {} {} {}\n  {}, {}{}",
                    job.name,
                    if job.enabled { "" } else { " (disabled)" },
                    job.source.display(),
                    match job.mode {
                        SyncMode::OneWay => "->",
                        SyncMode::TwoWay => "<->",
                    },
                    job.destination.display(),
                    describe_trigger(&job.trigger),
                    match job.copy {
                        CopyMode::WholeFile => "whole-file copies",
                        CopyMode::Delta => "delta copies",
                    },
                    if job.archive.enabled {
                        ", old revisions archived"
                    } else {
                        ""
                    },
                );
            }
        }
        Command::Job(JobCommand::Export { file }) => {
            config.export_jobs(&file)?;
            println!("{} job(s) written to {}", config.jobs.len(), file.display());
        }
        Command::Job(JobCommand::Import { file }) => {
            let import = config.import_jobs(&file)?;
            config.save(&config_path)?;
            for name in &import.added {
                println!("Added \"{name}\", turned off");
            }
            for (old, new) in &import.renamed {
                println!("\"{old}\" was taken, so that one was added as \"{new}\"");
            }
            if import.unchanged > 0 {
                println!("{} already here, left alone", import.unchanged);
            }
            if !import.added.is_empty() {
                println!(
                    "Check the folders, then turn a job on by setting enabled = true in {}",
                    config_path.display()
                );
            }
        }
        Command::Job(JobCommand::Show { name }) => {
            let job = find(&config, &name)?;
            print!("{}", toml::to_string_pretty(&job)?);
        }
        Command::Job(JobCommand::Remove { name }) => {
            let job = find(&config, &name)?;
            config.jobs.retain(|j| j.name != job.name);
            config.save(&config_path)?;
            // A later job of the same name must not inherit this one's memory.
            let state = twinkeep_core::state::State::file(&state_dir, &job.name);
            if let Err(e) = std::fs::remove_file(&state) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(e).with_context(|| format!("removing {}", state.display()));
                }
            }
            snapshot::forget(&state_dir, &job.name);
            joblog::clear(&log_dir, &job.name)?;
            println!("Job \"{}\" removed. Its files were left alone.", job.name);
        }
        Command::Sync {
            name,
            dry_run,
            force,
            full_scan,
        } => {
            let job = find(&config, &name)?;
            let result = run_job(
                &job,
                &state_dir,
                RunOptions {
                    dry_run,
                    force,
                    full_scan,
                },
            );
            if !dry_run {
                let outcome = result.as_ref().map_err(|e| format!("{e:#}")).cloned();
                let (entry, _) = joblog::Entry::from_run(&job.name, &outcome);
                if let Err(e) = joblog::append(&log_dir, &entry) {
                    log::warn!("could not write the job log: {e}");
                }
            }
            let report = result?;
            if dry_run {
                print_plan(&report);
            } else {
                println!("{}", report.summary());
            }
            print_problems(&report);
            if !report.errors.is_empty() {
                bail!("{} item(s) failed", report.errors.len());
            }
        }
        Command::Run => {
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed))
                .context("setting the Ctrl-C handler")?;
            log::info!("running; press Ctrl-C to stop");
            // The last entry logged per job, so a failure that keeps
            // repeating is logged once.
            let last: Mutex<HashMap<String, joblog::Entry>> = Mutex::default();
            runner::run_all(&config, &state_dir, &stop, &|event| match event {
                Event::Started(_) | Event::Progress(..) => {}
                Event::Finished(job, result) => {
                    match result {
                        Ok(report) => {
                            if report.changed_anything() || !report.errors.is_empty() {
                                log::info!("[{}] {}", job.name, report.summary());
                            } else {
                                log::debug!("[{}] nothing to do", job.name);
                            }
                            for (path, error) in &report.errors {
                                log::error!("[{}] {path}: {error}", job.name);
                            }
                            for (path, reason) in &report.skipped {
                                log::warn!("[{}] skipped {path}: {reason}", job.name);
                            }
                        }
                        Err(e) => log::error!("[{}] {e:#}", job.name),
                    }
                    let outcome = result.as_ref().map_err(|e| format!("{e:#}")).cloned();
                    let (entry, notable) = joblog::Entry::from_run(&job.name, &outcome);
                    let mut last = last.lock().unwrap_or_else(|p| p.into_inner());
                    let repeat = last.get(&job.name).is_some_and(|e| entry.repeats(e));
                    if notable && !repeat {
                        if let Err(e) = joblog::append(&log_dir, &entry) {
                            log::warn!("could not write the job log: {e}");
                        }
                    }
                    last.insert(job.name.clone(), entry);
                }
                Event::Retrying {
                    job,
                    failures,
                    after,
                } => log::warn!(
                    "[{}] failed {failures} time(s) in a row; trying again in {}s",
                    job.name,
                    after.as_secs()
                ),
            })?;
        }
        Command::Catalogue { name, search, json } => {
            let job = find(&config, &name)?;
            if let Some(query) = search {
                let cat = catalogue::load(&state_dir, &job.name).ok_or_else(|| {
                    anyhow!("no catalogue yet; run `twinkeep catalogue \"{name}\"` first")
                })?;
                let (rows, found) = cat.search(&query, 200);
                for row in &rows {
                    println!("{:>10}  {}", size_text(row.size), row.path);
                }
                println!("{found} found (catalogue built {})", cat.built_at);
                return Ok(());
            }
            let cat = catalogue::build(&job, &|_| {})?;
            catalogue::save(&state_dir, &cat)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&cat.summary)?);
            } else {
                print_catalogue(&cat);
            }
        }
        Command::Log {
            name,
            errors,
            limit,
        } => {
            let job = find(&config, &name)?;
            let entries = joblog::read(&log_dir, &job.name, usize::MAX)?;
            let shown: Vec<_> = entries
                .iter()
                .filter(|e| !errors || !e.ok)
                .take(limit)
                .collect();
            if shown.is_empty() {
                println!("Nothing logged.");
            }
            for entry in shown {
                println!(
                    "{}  {}  {}",
                    entry.at,
                    if entry.ok { "ok    " } else { "FAILED" },
                    entry.text
                );
                for line in entry.folders.iter().chain(&entry.details) {
                    println!("    {line}");
                }
            }
        }
    }
    Ok(())
}

fn size_text(bytes: u64) -> String {
    let units = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} bytes")
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

fn print_catalogue(cat: &catalogue::Catalogue) {
    let s = &cat.summary;
    println!(
        "{}: {} files, {} folders, {} (built {} in {:.1}s)",
        cat.job,
        s.files,
        s.folders,
        size_text(s.bytes),
        cat.built_at,
        cat.took_ms as f64 / 1000.0
    );
    let table = |title: &str, groups: &[catalogue::Group], rows: usize| {
        println!("\n{title}");
        for g in groups.iter().filter(|g| g.files > 0).take(rows) {
            let name = if g.name.is_empty() { "(none)" } else { &g.name };
            println!(
                "  {name:<24} {:>8} files  {:>10}",
                g.files,
                size_text(g.bytes)
            );
        }
    };
    table("By kind", &s.kinds, 20);
    table("By extension", &s.extensions, 15);
    table("By size", &s.sizes, 10);
    table("By last modified", &s.ages, 10);
    table("By top folder", &s.folders_by_size, 15);
    println!("\nLargest files");
    for f in s.largest.iter().take(10) {
        println!("  {:>10}  {}", size_text(f.size), f.path);
    }
    if !s.duplicates.is_empty() {
        println!(
            "\nDuplicates: {} could be freed. Biggest sets:",
            size_text(s.duplicate_bytes)
        );
        for d in s.duplicates.iter().take(10) {
            println!("  {} x {}", d.paths.len(), size_text(d.size));
            for p in &d.paths {
                println!("      {p}");
            }
        }
    }
    let p = &s.problems;
    if p.long_paths + p.bad_names + p.case_clashes > 0 {
        println!("\nNames that may cause trouble");
        println!("  {} paths too long for Windows", p.long_paths);
        println!("  {} names Windows does not allow", p.bad_names);
        println!("  {} names that differ only by case", p.case_clashes);
    }
    if s.unreadable > 0 {
        println!("\n{} items could not be read", s.unreadable);
    }
}

impl AddJob {
    fn into_job(self) -> Result<Job> {
        let trigger = if self.realtime {
            Trigger::Realtime {
                debounce_ms: 2000,
                rescan_secs: self.rescan,
            }
        } else if let Some(every_secs) = self.every {
            Trigger::Interval { every_secs }
        } else if let Some(expression) = self.cron {
            Trigger::Cron { expression }
        } else {
            Trigger::Manual
        };
        let job = Job {
            name: self.name,
            source: std::path::absolute(self.source)?,
            destination: std::path::absolute(self.destination)?,
            enabled: true,
            mode: match self.mode {
                ModeArg::OneWay => SyncMode::OneWay,
                ModeArg::TwoWay => SyncMode::TwoWay,
            },
            trigger,
            copy: match self.copy {
                CopyArg::WholeFile => CopyMode::WholeFile,
                CopyArg::Delta => CopyMode::Delta,
            },
            propagate_deletes: !self.keep_deleted,
            archive: ArchivePolicy {
                enabled: self.archive,
                path: self.archive_path.map(std::path::absolute).transpose()?,
                retention_days: self.archive_retention_days,
            },
            exclude: self.exclude,
            include: self.include,
            compare_contents: self.compare_contents,
            max_delete_percent: self.max_delete_percent,
            bandwidth_limit_kbps: self.bandwidth_limit,
            verify: self.verify,
            snapshot: SnapshotPolicy {
                enabled: self.snapshot,
                full_scan_hours: self.snapshot_full_scan_hours,
            },
            // Shadow copies are a Windows feature.
            #[cfg(windows)]
            shadow_copy: self.shadow_copy,
            #[cfg(not(windows))]
            shadow_copy: false,
        };
        job.validate()?;
        Ok(job)
    }
}

fn describe_trigger(trigger: &Trigger) -> String {
    match trigger {
        Trigger::Manual => "manual".to_string(),
        Trigger::Realtime { .. } => "real-time".to_string(),
        Trigger::Interval { every_secs } => format!("every {every_secs}s"),
        Trigger::Cron { expression } => format!("cron \"{expression}\""),
    }
}

fn print_plan(report: &Report) {
    if report.planned.is_empty() {
        println!("Nothing to do.");
    }
    for action in &report.planned {
        println!("{}", action.describe());
    }
}

fn print_problems(report: &Report) {
    for path in &report.conflicts {
        println!("conflict: {path} changed on both sides; kept the newer and saved the other");
    }
    for (path, reason) in &report.skipped {
        println!("skipped: {path} {reason}");
    }
    for (path, error) in &report.errors {
        eprintln!("failed: {path}: {error}");
    }
}
