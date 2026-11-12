//! Preferences that apply to every job. They live in the `[settings]`
//! table of the config file.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// Colours of the desktop app.
    pub theme: Theme,
    /// Colour scheme of the desktop app. Each has a light and a dark form.
    pub colourway: Colourway,
    /// Open the desktop app, hidden in the tray, when the user signs in.
    pub start_at_login: bool,
    /// How many jobs may run at the same time. The rest wait their turn.
    pub max_parallel_jobs: u32,
    /// Run jobs at low CPU and disk priority, so syncing gives way to
    /// whatever else the computer is doing.
    pub low_priority: bool,
    /// Wake the computer from sleep for jobs on a daily time or cron
    /// schedule, and keep it awake until the run ends. Windows only.
    pub wake_for_schedules: bool,
    /// Start the desktop app with administrator rights, to reach files a
    /// normal account cannot read. Windows only.
    pub run_as_admin: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: Theme::System,
            colourway: Colourway::Classic,
            start_at_login: false,
            max_parallel_jobs: 2,
            low_priority: false,
            wake_for_schedules: false,
            run_as_admin: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    /// Follow the operating system.
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Colourway {
    /// Blue on cool grey.
    #[default]
    Classic,
    /// Green.
    Forest,
    /// Teal.
    Ocean,
    /// Warm orange.
    Ember,
    /// Purple.
    Violet,
    /// Black, white and grey only.
    Mono,
}

/// The most jobs that may be allowed to run at once.
pub const MAX_PARALLEL_LIMIT: u32 = 16;

impl Settings {
    pub fn validate(&self) -> Result<()> {
        if !(1..=MAX_PARALLEL_LIMIT).contains(&self.max_parallel_jobs) {
            bail!("max_parallel_jobs must be between 1 and {MAX_PARALLEL_LIMIT}");
        }
        Ok(())
    }

    pub fn is_default(&self) -> bool {
        *self == Settings::default()
    }
}
