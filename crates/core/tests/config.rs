//! The config file format and job validation.

use std::path::PathBuf;

use passivesync_core::{Config, CopyMode, SyncMode, Trigger};

fn abs(rel: &str) -> String {
    // Absolute on every platform, and safe inside a TOML basic string.
    std::env::temp_dir()
        .join(rel)
        .to_string_lossy()
        .replace('\\', "\\\\")
}

fn parse(body: &str) -> anyhow::Result<Config> {
    let config: Config = toml::from_str(body)?;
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
