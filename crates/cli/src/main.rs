//! `passivesync`: manage jobs, run one now, or keep them all running.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use passivesync_core::plan::{Action, Side};
use passivesync_core::{
    run_job, runner, ArchivePolicy, Config, CopyMode, Job, Report, RunOptions, SyncMode, Trigger,
};

#[derive(Parser)]
#[command(name = "passivesync", version, about = "Sync files and folders")]
struct Cli {
    /// Config file. Defaults to the per-user config folder.
    #[arg(long, global = true, env = "PASSIVESYNC_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Add, list, show, or remove jobs.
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
    },
    /// Keep running every enabled real-time and scheduled job until stopped.
    Run,
}

#[derive(Subcommand)]
enum JobCommand {
    /// Add a job.
    Add(AddJob),
    /// List jobs.
    List,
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
    /// Folder for old revisions. Defaults to .passivesync/archive in the
    /// folder the revision came from.
    #[arg(long, value_name = "FOLDER", requires = "archive")]
    archive_path: Option<PathBuf>,
    /// Delete archived revisions older than this many days.
    #[arg(long, value_name = "DAYS", requires = "archive")]
    archive_retention_days: Option<u32>,
    /// Do not carry deletions across.
    #[arg(long)]
    keep_deleted: bool,
    /// Glob pattern to leave out. Repeat for more.
    #[arg(long, value_name = "GLOB")]
    exclude: Vec<String>,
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
    let config_path = match cli.config {
        Some(path) => std::path::absolute(path)?,
        None => directories::ProjectDirs::from("", "", "PassiveSync")
            .ok_or_else(|| anyhow!("cannot find a config folder; pass --config"))?
            .config_dir()
            .join("config.toml"),
    };
    // Two-way jobs remember the last run here, beside the config file.
    let state_dir = config_path.parent().unwrap_or(Path::new(".")).join("state");
    let mut config = Config::load(&config_path)?;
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
            config.jobs.push(job);
            config.save(&config_path)?;
            println!("Job added to {}", config_path.display());
        }
        Command::Job(JobCommand::List) => {
            if config.jobs.is_empty() {
                println!("No jobs yet. Add one with: passivesync job add --help");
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
        Command::Job(JobCommand::Show { name }) => {
            let job = find(&config, &name)?;
            print!("{}", toml::to_string_pretty(&job)?);
        }
        Command::Job(JobCommand::Remove { name }) => {
            let job = find(&config, &name)?;
            config.jobs.retain(|j| j.name != job.name);
            config.save(&config_path)?;
            // A later job of the same name must not inherit this one's memory.
            let state = passivesync_core::state::State::file(&state_dir, &job.name);
            if let Err(e) = std::fs::remove_file(&state) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(e).with_context(|| format!("removing {}", state.display()));
                }
            }
            println!("Job \"{}\" removed. Its files were left alone.", job.name);
        }
        Command::Sync {
            name,
            dry_run,
            force,
        } => {
            let job = find(&config, &name)?;
            let report = run_job(&job, &state_dir, RunOptions { dry_run, force })?;
            if dry_run {
                print_plan(&report);
            } else {
                println!("{}", summary(&report));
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
            runner::run_all(&config, &state_dir, &stop, &|job, result| match result {
                Ok(report) => {
                    if report.changed_anything() || !report.errors.is_empty() {
                        log::info!("[{}] {}", job.name, summary(report));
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
            })?;
        }
    }
    Ok(())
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

fn summary(report: &Report) -> String {
    let mut text = format!(
        "{} created, {} updated, {} deleted, {} archived",
        report.files_created, report.files_updated, report.files_deleted, report.archived
    );
    if report.bytes_copied > 0 {
        text.push_str(&format!(
            "; wrote {} of {} bytes",
            report.bytes_written, report.bytes_copied
        ));
    }
    if !report.conflicts.is_empty() {
        text.push_str(&format!("; {} conflict(s)", report.conflicts.len()));
    }
    if !report.errors.is_empty() {
        text.push_str(&format!("; {} failed", report.errors.len()));
    }
    text
}

fn print_plan(report: &Report) {
    if report.planned.is_empty() {
        println!("Nothing to do.");
    }
    let arrow = |to: &Side| match to {
        Side::Destination => "source -> destination",
        Side::Source => "destination -> source",
    };
    let on = |side: &Side| match side {
        Side::Source => "source",
        Side::Destination => "destination",
    };
    for action in &report.planned {
        match action {
            Action::CreateDir { side, path } => {
                println!("create folder  {path}  (on {})", on(side))
            }
            Action::Copy { to, path, conflict } => println!(
                "copy  {path}  ({}{})",
                arrow(to),
                if *conflict { ", conflict" } else { "" }
            ),
            Action::Delete { side, path, .. } => println!("delete  {path}  (on {})", on(side)),
        }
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
