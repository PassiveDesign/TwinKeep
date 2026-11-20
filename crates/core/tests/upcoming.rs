//! Forecasts of when a job runs next, as the desktop timeline draws them.

use chrono::{Local, TimeDelta, TimeZone};
use passivesync_core::Trigger;

fn at(h: u32, m: u32) -> chrono::DateTime<Local> {
    Local.with_ymd_and_hms(2026, 11, 20, h, m, 0).unwrap()
}

#[test]
fn a_timer_counts_from_the_last_run() {
    let every = Trigger::Interval { every_secs: 900 };
    let times = every.upcoming(Some(at(14, 5)), at(14, 14), at(15, 0), 10);
    assert_eq!(times, [at(14, 20), at(14, 35), at(14, 50)]);
    // Never run: the first is a whole interval away.
    assert_eq!(
        every.upcoming(None, at(14, 14), at(14, 40), 10),
        [at(14, 29)]
    );
    // Long overdue: the next lands after now, not in the past.
    let late = every.upcoming(Some(at(9, 0)), at(14, 14), at(14, 40), 10);
    assert_eq!(late, [at(14, 15), at(14, 30)]);
    assert_eq!(
        every
            .upcoming(Some(at(14, 5)), at(14, 14), at(23, 0), 2)
            .len(),
        2
    );
}

#[test]
fn a_schedule_lists_its_times() {
    let daily = Trigger::Cron {
        expression: "0 30 2 * * *".into(),
    };
    let times = daily.upcoming(None, at(14, 14), at(14, 14) + TimeDelta::days(2), 10);
    assert_eq!(times.len(), 2);
    assert_eq!(
        times[0],
        Local.with_ymd_and_hms(2026, 11, 21, 2, 30, 0).unwrap()
    );
    let broken = Trigger::Cron {
        expression: "not cron".into(),
    };
    assert!(broken.upcoming(None, at(14, 14), at(23, 0), 10).is_empty());
}

#[test]
fn only_the_regular_check_of_a_real_time_job_is_foreseen() {
    let watch = Trigger::Realtime {
        debounce_ms: 2000,
        rescan_secs: None,
    };
    assert!(watch.upcoming(None, at(14, 14), at(23, 0), 10).is_empty());
    let checked = Trigger::Realtime {
        debounce_ms: 2000,
        rescan_secs: Some(3600),
    };
    assert_eq!(
        checked.upcoming(Some(at(14, 0)), at(14, 14), at(16, 30), 10),
        [at(15, 0), at(16, 0)]
    );
    assert!(Trigger::Manual
        .upcoming(None, at(14, 14), at(23, 0), 10)
        .is_empty());
}
