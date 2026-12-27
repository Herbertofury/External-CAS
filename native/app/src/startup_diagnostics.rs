//! Pure startup admission/deadline policy. No worker, timer thread or idle polling.
use std::time::Duration;

pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const CAPTURE_TIMEOUT_MS: u64 = 10_000;

pub fn timeout(hidden: bool, exit_on_ready: bool, explicit: Option<u64>) -> Option<Duration> {
    explicit.or((hidden && exit_on_ready).then_some(DEFAULT_TIMEOUT_MS)).map(Duration::from_millis)
}

pub fn failure(elapsed: Duration, limit: Option<Duration>, terminal: bool,
               capture_elapsed: Option<Duration>) -> Option<&'static str> {
    if terminal { return Some("terminal_startup_error"); }
    if capture_elapsed.is_some_and(|elapsed| elapsed >= Duration::from_millis(CAPTURE_TIMEOUT_MS)) {
        return Some("capture_deadline_exceeded");
    }
    if limit.is_some_and(|limit| elapsed >= limit) {
        return Some("startup_deadline_exceeded");
    }
    None
}

pub fn report_due(blocked: &[&str], failure: Option<&str>) -> bool {
    failure.is_some() || blocked.iter().all(|stage| matches!(*stage, "screenshot" | "session_save"))
}

pub fn write_report(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// One event-loop wake at the nearest absolute deadline, never a polling cadence.
pub fn wake_after(elapsed: Duration, limit: Option<Duration>, capture_elapsed: Option<Duration>) -> Option<Duration> {
    let startup = limit.map(|limit| limit.saturating_sub(elapsed));
    let capture = capture_elapsed.map(|elapsed| Duration::from_millis(CAPTURE_TIMEOUT_MS).saturating_sub(elapsed));
    match (startup, capture) { (Some(a), Some(b)) => Some(a.min(b)), (a, b) => a.or(b) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_unattended_exit_defaults_to_a_deadline() {
        assert_eq!(timeout(true, true, None), Some(Duration::from_millis(DEFAULT_TIMEOUT_MS)));
        for (hidden, exit) in [(false,false),(true,false),(false,true)] {
            assert_eq!(timeout(hidden,exit,None),None);
        }
        assert_eq!(timeout(true,true,Some(3500)),Some(Duration::from_millis(3500)));
    }
    #[test]
    fn failed_preparation_does_not_wait_for_profile_or_capture_success() {
        assert_eq!(failure(Duration::ZERO,Some(Duration::from_secs(120)),true,None),Some("terminal_startup_error"));
    }
    #[test]
    fn deadline_is_inclusive_and_never_restarts_when_a_worker_progresses() {
        let limit=Some(Duration::from_secs(120));
        assert_eq!(failure(Duration::from_millis(119999),limit,false,None),None);
        assert_eq!(failure(Duration::from_secs(120),limit,false,None),Some("startup_deadline_exceeded"));
        assert_eq!(wake_after(Duration::from_secs(119),limit,None),Some(Duration::from_secs(1)));
        assert_eq!(wake_after(Duration::from_secs(121),limit,None),Some(Duration::ZERO));
    }
    #[test]
    fn a_missing_screenshot_has_its_own_bounded_wait() {
        let limit=Some(Duration::from_secs(120));
        assert_eq!(failure(Duration::from_secs(20),limit,false,Some(Duration::from_secs(10))),Some("capture_deadline_exceeded"));
        assert_eq!(wake_after(Duration::from_secs(20),limit,Some(Duration::from_secs(8))),Some(Duration::from_secs(2)));
        assert_eq!(wake_after(Duration::ZERO,None,None),None);
    }

    #[test]
    fn failure_can_report_while_success_stages_are_impossible() {
        let blocked = ["workspace", "room", "character", "profile_frames", "source_ui_capture_ready"];
        assert!(!report_due(&blocked, None));
        assert!(report_due(&blocked, Some("terminal_startup_error")));
        assert!(report_due(&blocked, Some("startup_deadline_exceeded")));
        assert!(report_due(&[], None));
        assert!(report_due(&["screenshot"], None));
        assert!(!report_due(&["screenshot", "character"], None));
    }

    #[test]
    fn an_existing_receipt_is_never_overwritten() {
        let workspace = option_env!("CARGO_MANIFEST_DIR")
            .map(std::path::PathBuf::from)
            .and_then(|path| path.parent()?.parent().map(std::path::Path::to_path_buf))
            .unwrap_or_else(|| std::env::current_dir().unwrap());
        let folder = workspace.join(".local/tmp");
        std::fs::create_dir_all(&folder).unwrap();
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = folder.join(format!("startup-report-{}-{stamp}.json", std::process::id()));
        write_report(&path, b"{\"diagnostic\":\"failed\"}").unwrap();
        assert!(write_report(&path, b"replacement").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"diagnostic\":\"failed\"}");
        std::fs::remove_file(path).unwrap();
    }
}
