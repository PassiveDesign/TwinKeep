//! The config file: preferences and a list of jobs, in TOML.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::job::Job;
use crate::settings::Settings;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Settings::is_default")]
    pub settings: Settings,
    #[serde(default)]
    pub jobs: Vec<Job>,
}

/// What `Config::import_jobs` did.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Import {
    /// Names of the jobs added, as they are now called.
    pub added: Vec<String>,
    /// Jobs added under a new name because theirs was taken: (old, new).
    pub renamed: Vec<(String, String)>,
    /// Jobs passed over because the same job was already here.
    pub unchanged: usize,
}

/// The per-user config file every front end shares, so jobs added in one
/// show up in the others.
pub fn default_path() -> Result<PathBuf> {
    Ok(directories::ProjectDirs::from("", "", "TwinKeep")
        .context("cannot find a per-user config folder")?
        .config_dir()
        .join("config.toml"))
}

/// Where two-way jobs remember their last run: beside the config file.
pub fn state_dir(config_path: &Path) -> PathBuf {
    config_path.parent().unwrap_or(Path::new(".")).join("state")
}

/// Options earlier versions wrote that no longer mean anything: the
/// Windows-only ones. They are read and dropped, so an old file still loads.
const RETIRED_SETTINGS: [&str; 2] = ["wake_for_schedules", "run_as_admin"];
const RETIRED_JOB_KEYS: [&str; 1] = ["shadow_copy"];

impl Config {
    /// Reads a config from TOML text, without validating it.
    pub fn parse(text: &str) -> Result<Self> {
        let mut table: toml::Table = text.parse()?;
        if let Some(toml::Value::Table(settings)) = table.get_mut("settings") {
            for key in RETIRED_SETTINGS {
                settings.remove(key);
            }
        }
        if let Some(toml::Value::Array(jobs)) = table.get_mut("jobs") {
            for job in jobs {
                if let toml::Value::Table(job) = job {
                    for key in RETIRED_JOB_KEYS {
                        job.remove(key);
                    }
                }
            }
        }
        Ok(toml::Value::Table(table).try_into()?)
    }

    /// Loads the config. A missing file is an empty config.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let config = Config::parse(&text).with_context(|| format!("parsing {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        crate::write_atomically(path, &tmp, text.as_bytes())
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        self.settings.validate()?;
        let mut seen = HashSet::new();
        for job in &self.jobs {
            job.validate()?;
            if !seen.insert(job.name.to_lowercase()) {
                bail!("two jobs are named \"{}\"", job.name);
            }
        }
        Ok(())
    }

    /// Writes the jobs alone to `path`, in the same format as the config
    /// file, to carry them to another computer or keep as a backup.
    pub fn export_jobs(&self, path: &Path) -> Result<()> {
        let jobs = Config {
            settings: Settings::default(),
            jobs: self.jobs.clone(),
        };
        let text = toml::to_string_pretty(&jobs)?;
        fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    /// Adds the jobs in the file at `path`, which may be an export or a
    /// whole config file. Preferences in the file are ignored.
    ///
    /// A job the same as one already here is passed over. One that shares a
    /// name with a different job is added under a new name. Added jobs are
    /// turned off, so nothing runs before the folders have been checked on
    /// this computer. Nothing is added if any job in the file is not valid.
    pub fn import_jobs(&mut self, path: &Path) -> Result<Import> {
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let file = Config::parse(&text)
            .with_context(|| format!("{} is not a TwinKeep jobs file", path.display()))?;
        file.validate()?;

        let mut import = Import::default();
        let mut jobs = self.jobs.clone();
        for mut job in file.jobs {
            let same = |other: &Job| {
                Job {
                    enabled: job.enabled,
                    ..other.clone()
                } == job
            };
            if jobs.iter().any(same) {
                import.unchanged += 1;
                continue;
            }
            let taken = |name: &str| jobs.iter().any(|j| j.name.eq_ignore_ascii_case(name));
            if taken(&job.name) {
                let original = job.name.clone();
                let mut n = 2;
                while taken(&format!("{original} {n}")) {
                    n += 1;
                }
                job.name = format!("{original} {n}");
                import.renamed.push((original, job.name.clone()));
            }
            job.enabled = false;
            import.added.push(job.name.clone());
            jobs.push(job);
        }
        self.jobs = jobs;
        self.validate()?;
        Ok(import)
    }

    pub fn job(&self, name: &str) -> Option<&Job> {
        self.jobs.iter().find(|j| j.name.eq_ignore_ascii_case(name))
    }
}
