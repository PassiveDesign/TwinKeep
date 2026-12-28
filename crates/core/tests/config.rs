//! The config file format and job validation.

use std::path::PathBuf;

use twinkeep_core::{Colourway, Config, CopyMode, Settings, SyncMode, Theme, Trigger};

fn abs(rel: &str) -> String {
    // Absolute on every platform, and safe inside a TOML basic string.
    std::env::temp_dir()
        .join(rel)
        .to_string_lossy()
        .replace('\\', "\\\\")
}

fn parse(body: &str) -> anyhow::Result<Config> {
    let config = Config::parse(body)?;
    config.validate()?;
    Ok(config)
}

fn job(extra: &str) -> String {
    format!(
        "[[jobs]]\nname = \"docs\"\nsource = \"{}\"\ndestination = \"{}\"\n{extra}\n",
        abs("ps-src"),
        abs("ps-dst")
    )
}

#[test]
fn a_minimal_job_gets_safe_defaults() {
    let config = parse(&job("")).unwrap();
    let job = &config.jobs[0];
    assert!(job.enabled);
    assert_eq!(job.mode, SyncMode::OneWay);
    assert_eq!(job.trigger, Trigger::Manual);
    assert_eq!(job.copy, CopyMode::WholeFile);
    assert!(job.propagate_deletes);
    assert!(!job.archive.enabled);
}

#[test]
fn every_option_parses_and_survives_a_save() {
    let text = job(concat!(
        "mode = \"two-way\"\n",
        "copy = \"delta\"\n",
        "propagate_deletes = false\n",
        "exclude = [\"*.tmp\"]\n",
        "trigger = { type = \"realtime\", debounce_ms = 500, rescan_secs = 300 }\n",
        "archive = { enabled = true, retention_days = 90 }\n",
    ));
    let config = parse(&text).unwrap();
    let job = &config.jobs[0];
    assert_eq!(job.mode, SyncMode::TwoWay);
    assert_eq!(job.copy, CopyMode::Delta);
    assert_eq!(
        job.trigger,
        Trigger::Realtime {
            debounce_ms: 500,
            rescan_secs: Some(300)
        }
    );
    assert_eq!(job.archive.retention_days, Some(90));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    config.save(&path).unwrap();
    assert_eq!(Config::load(&path).unwrap(), config);
}

#[test]
fn schedules_parse() {
    let config = parse(&job("trigger = { type = \"interval\", every_secs = 900 }")).unwrap();
    assert_eq!(
        config.jobs[0].trigger,
        Trigger::Interval { every_secs: 900 }
    );
    parse(&job(
        "trigger = { type = \"cron\", expression = \"0 30 2 * * *\" }",
    ))
    .unwrap();
}

#[test]
fn a_missing_config_file_is_an_empty_config() {
    let config = Config::load(&PathBuf::from(abs("ps-no-such-dir/config.toml"))).unwrap();
    assert!(config.jobs.is_empty());
}

#[test]
fn bad_jobs_are_rejected() {
    let rejects = |text: String, why: &str| {
        let error = parse(&text).expect_err(why);
        assert!(format!("{error:#}").contains(why), "{error:#}");
    };
    rejects(
        job("trigger = { type = \"cron\", expression = \"nope\" }"),
        "cron",
    );
    rejects(
        job("trigger = { type = \"interval\", every_secs = 0 }"),
        "interval",
    );
    rejects(job("exclude = [\"[\"]"), "exclude");
    rejects(format!("{}{}", job(""), job("")), "two jobs are named");
    rejects(
        format!(
            "[[jobs]]\nname = \"n\"\nsource = \"{}\"\ndestination = \"{}\"\n",
            abs("ps-a"),
            abs("ps-a/inside")
        ),
        "inside one another",
    );
    rejects(
        "[[jobs]]\nname = \"n\"\nsource = \"relative\"\ndestination = \"also\"\n".into(),
        "absolute",
    );
    rejects(
        format!(
            "[[jobs]]\nname = \"bad/name\"\nsource = \"{}\"\ndestination = \"{}\"\n",
            abs("ps-a"),
            abs("ps-b")
        ),
        "job name",
    );
    assert!(
        parse(&job("colour = \"blue\"")).is_err(),
        "unknown keys are typos"
    );
}

#[test]
fn settings_default_when_absent_and_stay_out_of_the_file() {
    let config = parse(&job("")).unwrap();
    assert_eq!(config.settings, Settings::default());
    assert_eq!(config.settings.max_parallel_jobs, 2);
    assert_eq!(config.settings.theme, Theme::System);
    assert!(!toml::to_string_pretty(&config)
        .unwrap()
        .contains("settings"));
}

/// Options of the Windows build that is no more still load, and are
/// dropped when the file is saved again.
#[test]
fn retired_windows_options_are_read_and_dropped() {
    let text = format!(
        "[settings]\nlow_priority = true\nwake_for_schedules = true\nrun_as_admin = true\n\n{}",
        job("shadow_copy = true")
    );
    let config = parse(&text).unwrap();
    assert!(config.settings.low_priority);
    let saved = toml::to_string_pretty(&config).unwrap();
    for retired in ["wake_for_schedules", "run_as_admin", "shadow_copy"] {
        assert!(!saved.contains(retired), "{retired} written back: {saved}");
    }
    // Anything else unknown is still refused.
    assert!(parse(&job("shadow_copies = true")).is_err());
}

#[test]
fn settings_parse_and_survive_a_save() {
    let text = format!(
        "[settings]\ntheme = \"dark\"\ncolourway = \"forest\"\nstart_at_login = true\nmax_parallel_jobs = 4\nlow_priority = true\n\n{}",
        job("")
    );
    let config = parse(&text).unwrap();
    assert_eq!(
        config.settings,
        Settings {
            theme: Theme::Dark,
            colourway: Colourway::Forest,
            start_at_login: true,
            max_parallel_jobs: 4,
            low_priority: true,
        }
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    config.save(&path).unwrap();
    assert_eq!(Config::load(&path).unwrap(), config);

    // A partial table keeps the defaults for the rest.
    let partial = parse(&format!("[settings]\nlow_priority = true\n\n{}", job(""))).unwrap();
    assert!(partial.settings.low_priority);
    assert_eq!(partial.settings.max_parallel_jobs, 2);
    assert_eq!(partial.settings.colourway, Colourway::Classic);
    assert!(parse("[settings]\ncolourway = \"beige\"\n").is_err());
}

#[test]
fn bad_settings_are_rejected() {
    for bad in [
        "max_parallel_jobs = 0",
        "max_parallel_jobs = 99",
        "theme = \"pink\"",
        "colour = 1",
    ] {
        assert!(parse(&format!("[settings]\n{bad}\n")).is_err(), "{bad}");
    }
}

#[test]
fn jobs_can_be_exported_and_imported() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("jobs.toml");
    let mut original = parse(&format!(
        "[settings]\ntheme = \"dark\"\n{}",
        job("copy = \"delta\"")
    ))
    .unwrap();
    original.export_jobs(&file).unwrap();
    assert!(!std::fs::read_to_string(&file).unwrap().contains("theme"));

    // Onto an empty config: the job arrives, turned off.
    let mut fresh = Config::default();
    let import = fresh.import_jobs(&file).unwrap();
    assert_eq!(import.added, ["docs"]);
    assert_eq!(fresh.settings, Settings::default());
    assert_eq!(fresh.jobs[0].copy, CopyMode::Delta);
    assert!(!fresh.jobs[0].enabled);

    // Again: it is already there, so nothing is added.
    let import = fresh.import_jobs(&file).unwrap();
    assert!(import.added.is_empty());
    assert_eq!(import.unchanged, 1);
    assert_eq!(fresh.jobs.len(), 1);

    // A different job of the same name comes in under a new name.
    original.jobs[0].copy = CopyMode::WholeFile;
    original.export_jobs(&file).unwrap();
    let import = fresh.import_jobs(&file).unwrap();
    assert_eq!(import.renamed, [("docs".to_string(), "docs 2".to_string())]);
    assert_eq!(fresh.jobs.len(), 2);

    // A file that is not valid adds nothing.
    std::fs::write(&file, job("mode = \"sideways\"")).unwrap();
    assert!(fresh.import_jobs(&file).is_err());
    std::fs::write(&file, "hello").unwrap();
    assert!(fresh.import_jobs(&file).is_err());
    assert_eq!(fresh.jobs.len(), 2);
}
