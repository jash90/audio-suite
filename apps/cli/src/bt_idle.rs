//! `suite bt-idle`: disconnect idle Bluetooth headphones after N minutes of output silence.
//!
//! The macOS host loop lives in `bt_idle::host` (the tray app runs the same one); this file
//! only gives it time-stamped stdout lines and Ctrl-C.

#[derive(Debug, Clone, PartialEq)]
pub struct BtIdleOptions {
    pub minutes: f64,
    pub grace_seconds: f64,
    pub exclude: Vec<String>,
    pub dry_run: bool,
}

impl Default for BtIdleOptions {
    fn default() -> Self {
        Self { minutes: 10.0, grace_seconds: 30.0, exclude: Vec::new(), dry_run: false }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn run(_options: BtIdleOptions) -> Result<(), String> {
    Err("bt-idle has only a macOS input so far (Linux and Windows inputs are open)".to_owned())
}

#[cfg(target_os = "macos")]
pub use macos::run;

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use bt_idle::host::{self, HostOptions, HostSink};
    use bt_idle::IdleStatus;

    use super::BtIdleOptions;

    fn stamp() -> String {
        let now = unsafe { libc::time(std::ptr::null_mut()) };
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&now, &mut tm) };
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    }

    struct StdoutSink;

    impl HostSink for StdoutSink {
        fn log(&self, message: &str) {
            println!("[{}] {message}", stamp());
        }
        fn status(&self, _status: IdleStatus) {}
    }

    pub fn run(options: BtIdleOptions) -> Result<(), String> {
        let stop = Arc::new(AtomicBool::new(false));
        {
            let stop = stop.clone();
            ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst)).map_err(|e| e.to_string())?;
        }
        let options = HostOptions {
            minutes: options.minutes,
            grace_seconds: options.grace_seconds,
            exclude: options.exclude,
            dry_run: options.dry_run,
        };
        host::run(options, Arc::new(StdoutSink), stop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_swift_app() {
        let o = BtIdleOptions::default();
        assert_eq!((o.minutes, o.grace_seconds, o.dry_run), (10.0, 30.0, false));
    }
}
