//! This library's `log` records (the receiver, the phone handoff) to the
//! app, which writes them to its own log (a Swift `Logger`, so its
//! diagnostic log file and Console see them).
//!
//! Warnings and errors always reach the sink; with `verbose` ("Detailed
//! logs" in the app's Settings) the suite's info and debug records too.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

/// Implemented by the app.
#[uniffi::export(with_foreign)]
pub trait LogSink: Send + Sync {
    fn on_record(&self, level: LogLevel, target: String, message: String);
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

/// The crates whose detail `verbose` adds.
const OUR_CRATES: [&str; 7] = ["suite_ffi", "peer_link", "bridge_engine", "bridge_core", "bridge_proto", "bridge_opus", "discovery"];

static SINK: RwLock<Option<Arc<dyn LogSink>>> = RwLock::new(None);
static VERBOSE: AtomicBool = AtomicBool::new(false);
static LOGGER: SinkLogger = SinkLogger;

fn wanted(level: log::Level, target: &str, verbose: bool) -> bool {
    let ours = OUR_CRATES.contains(&target.split("::").next().unwrap_or(target));
    level <= log::Level::Warn || (verbose && level <= log::Level::Debug && ours)
}

/// Sends this process's records to `sink` (replacing an earlier one).
#[uniffi::export]
pub fn install_log_sink(sink: Arc<dyn LogSink>, verbose: bool) {
    VERBOSE.store(verbose, Ordering::SeqCst);
    *SINK.write().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    // Fails only when a logger is set already: this one, from an earlier call.
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
}

/// "Detailed logs" on or off.
#[uniffi::export]
pub fn set_log_verbose(verbose: bool) {
    VERBOSE.store(verbose, Ordering::SeqCst);
}

struct SinkLogger;

impl log::Log for SinkLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        wanted(metadata.level(), metadata.target(), VERBOSE.load(Ordering::Relaxed))
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let Some(sink) = SINK.read().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        let level = match record.level() {
            log::Level::Error => LogLevel::Error,
            log::Level::Warn => LogLevel::Warn,
            log::Level::Info => LogLevel::Info,
            log::Level::Debug | log::Level::Trace => LogLevel::Debug,
        };
        sink.on_record(level, record.target().to_owned(), record.args().to_string());
    }

    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Collect(Mutex<Vec<(LogLevel, String, String)>>);

    impl LogSink for Collect {
        fn on_record(&self, level: LogLevel, target: String, message: String) {
            self.0.lock().unwrap().push((level, target, message));
        }
    }

    #[test]
    fn records_reach_the_sink_and_detail_only_when_verbose() {
        let sink = Arc::new(Collect::default());
        install_log_sink(sink.clone(), false);
        log::info!(target: "peer_link::net::runner", "quiet");
        log::warn!(target: "peer_link::net::runner", "lost");
        log::info!(target: "some_other_crate", "never");
        set_log_verbose(true);
        log::debug!(target: "peer_link::net::runner", "step {}", 2);
        log::info!(target: "some_other_crate", "never");
        set_log_verbose(false);
        let got = sink.0.lock().unwrap().clone();
        assert_eq!(
            got,
            [(LogLevel::Warn, "peer_link::net::runner".to_owned(), "lost".to_owned()), (LogLevel::Debug, "peer_link::net::runner".to_owned(), "step 2".to_owned())]
        );
    }
}
