//! Docker probes observe completed work. They must never start a second Telegram
//! long poll, inspect credentials, or change the offset consumed by the bot.
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

const WATCH: &str = "/run/waillet-monitor/watch";
const POLL: &str = "/run/waillet-monitor/poll";

fn mark(path: &Path) {
    // tmpfs is private to this process and its probe. A missing or unwritable
    // mount naturally makes the probe fail, without a new log on every tick.
    let _ = fs::write(path, []);
}

pub(super) fn mark_watch() {
    mark(Path::new(WATCH));
}

pub(super) fn mark_poll() {
    mark(Path::new(POLL));
}

fn fresh(path: &Path, max_age: Duration) -> bool {
    fs::metadata(path)
        .and_then(|file| file.modified())
        .is_ok_and(|at| {
            SystemTime::now()
                .duration_since(at)
                .is_ok_and(|age| age < max_age)
        })
}

fn healthy(watch: &Path, poll: &Path) -> bool {
    // Health of the watcher is independent of the API it watches. A completed
    // probe of a down API counts, but failed getUpdates calls never count.
    fresh(watch, Duration::from_secs(20)) && fresh(poll, Duration::from_secs(75))
}

pub(super) fn status() -> i32 {
    i32::from(!healthy(Path::new(WATCH), Path::new(POLL)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn both_workers_must_be_live_and_clock_regressions_fail_closed() {
        let d = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&d).unwrap();
        let watch = d.join("watch");
        let poll = d.join("poll");
        assert!(!healthy(&watch, &poll));
        mark(&watch);
        assert!(!healthy(&watch, &poll));
        mark(&poll);
        assert!(healthy(&watch, &poll));
        assert_eq!(fs::metadata(&poll).unwrap().len(), 0);
        let set_time = |path: &Path, time| {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(time)
                .unwrap()
        };
        let now = SystemTime::now();
        set_time(&watch, now - Duration::from_secs(20));
        assert!(!healthy(&watch, &poll));
        mark(&watch);
        set_time(&poll, now - Duration::from_secs(75));
        assert!(!healthy(&watch, &poll));
        set_time(&poll, now + Duration::from_secs(60));
        assert!(!healthy(&watch, &poll));
        mark(&poll);
        assert!(healthy(&watch, &poll));
        fs::remove_dir_all(d).unwrap();
    }
}
