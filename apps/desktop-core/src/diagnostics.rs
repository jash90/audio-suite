//! Diagnostic logs: the `log` records of this suite's crates in one
//! rolling text file, `~/Library/Logs/Audio Suite/audio-suite.log` (with
//! [`OLDER_FILES`] older files beside it), and "Export logs…", a ZIP of
//! them with the system's Bluetooth and audio log of the same hours.
//!
//! Nothing but a crash is written while "Detailed logs" in Settings
//! ([`set_verbose`]) is off. On, it writes every warning and error and this suite's info and
//! debug records: each step of a handoff, the Bluetooth calls and how long
//! they took.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const FILE_NAME: &str = "audio-suite.log";
/// A file is rolled over past this size.
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Rolled-over files kept (`audio-suite.log.1` is the newest of them).
pub const OLDER_FILES: usize = 3;

/// The crates whose info and debug records "Detailed logs" writes; other
/// crates (the UI toolkit, the HTTP stack) only write warnings and errors.
const OUR_CRATES: [&str; 11] = [
    "suite_desktop_gpui",
    "suite_desktop_core",
    "peer_link",
    "bridge_engine",
    "bridge_core",
    "bridge_proto",
    "bt_idle",
    "app_audio",
    "audio_io",
    "discovery",
    "suite_cli",
];

static VERBOSE: AtomicBool = AtomicBool::new(false);
static INSTALLED: OnceLock<PathBuf> = OnceLock::new();

/// The folder of the log files: `~/Library/Logs/Audio Suite` on macOS.
pub fn default_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    let home = PathBuf::from(home);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Logs/Audio Suite"))
    } else {
        Some(home.join(".local/state/audio-suite/logs"))
    }
}

/// The folder [`install`] writes to, once installed.
pub fn installed_dir() -> Option<&'static Path> {
    INSTALLED.get().map(PathBuf::as_path)
}

pub fn is_ours(target: &str) -> bool {
    let root = target.split("::").next().unwrap_or(target);
    OUR_CRATES.contains(&root)
}

/// The target of a panic's record: written whatever the setting.
pub const PANIC_TARGET: &str = "suite_desktop_core::panic";

/// Whether a record is written: with "Detailed logs" off only a panic;
/// with it on, every warning and error and this suite's info and debug
/// records.
pub fn wanted(level: log::Level, target: &str, verbose: bool) -> bool {
    // Off means off: nothing is written, not even warnings; only a crash
    // still leaves its line.
    target == PANIC_TARGET || (verbose && (level <= log::Level::Warn || (level <= log::Level::Debug && is_ours(target))))
}

/// "Detailed logs" on or off; takes effect for the next record.
pub fn set_verbose(on: bool) {
    // The file says when the detail starts and ends: the last line before
    // it is turned off, the first after it is turned on.
    if !on && verbose() && INSTALLED.get().is_some() {
        log::warn!("detailed logs turned off");
    }
    let was = VERBOSE.swap(on, Ordering::SeqCst);
    if on && !was && INSTALLED.get().is_some() {
        log::warn!("detailed logs turned on, process {}", std::process::id());
    }
}

pub fn verbose() -> bool {
    VERBOSE.load(Ordering::SeqCst)
}

/// Sends this process's records to `dir/audio-suite.log` (a writer thread
/// of its own) and panics there too; `app` names the program in the first
/// line. Once per process; later calls do nothing.
pub fn install(dir: &Path, app: &str) -> Result<(), String> {
    if INSTALLED.get().is_some() {
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let (tx, rx) = mpsc::channel::<String>();
    let mut file = RollingFile::new(dir.join(FILE_NAME), MAX_BYTES, OLDER_FILES);
    std::thread::Builder::new()
        .name("diagnostic-log".into())
        .spawn(move || {
            for line in rx {
                // Nowhere to report a failed write: the line is dropped.
                let _ = file.write_line(&line);
            }
        })
        .map_err(|e| format!("cannot start the log writer: {e}"))?;
    let echo = io::stderr().is_terminal();
    log::set_boxed_logger(Box::new(FileLogger { tx, echo }))
        .map_err(|e| format!("a logger is installed already: {e}"))?;
    log::set_max_level(log::LevelFilter::Debug);
    let _ = INSTALLED.set(dir.to_path_buf());
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!(target: PANIC_TARGET, "{info}");
        previous(info);
    }));
    log::warn!("{app} started, process {}", std::process::id());
    Ok(())
}

struct FileLogger {
    tx: Sender<String>,
    /// Also to stderr: a development build run from a terminal.
    echo: bool,
}

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        wanted(metadata.level(), metadata.target(), verbose())
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let thread = std::thread::current();
        let line = format_line(
            SystemTime::now(),
            record.level(),
            record.target(),
            thread.name().unwrap_or("-"),
            record.args(),
        );
        if self.echo {
            eprintln!("{line}");
        }
        let _ = self.tx.send(line);
    }

    fn flush(&self) {}
}

/// `2026-12-06T13:27:28.123Z WARN  [thread] peer_link::net::runner: text`
pub fn format_line(
    at: SystemTime,
    level: log::Level,
    target: &str,
    thread: &str,
    args: &std::fmt::Arguments<'_>,
) -> String {
    let mut line = utc_timestamp(at);
    let _ = write!(line, " {level:<5} [{thread}] {target}: {args}");
    // One record, one line.
    if line.contains('\n') {
        line = line.replace('\n', "\n    ");
    }
    line
}

/// ISO 8601 in UTC with milliseconds (`2026-12-06T13:27:28.123Z`).
pub fn utc_timestamp(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs() as i64;
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let rest = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        since.subsec_millis()
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date (H. Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A text file rolled over to `name.1` … `name.N` past `max_bytes`.
pub struct RollingFile {
    path: PathBuf,
    max_bytes: u64,
    older: usize,
    file: Option<File>,
    size: u64,
}

impl RollingFile {
    pub fn new(path: PathBuf, max_bytes: u64, older: usize) -> Self {
        Self {
            path,
            max_bytes,
            older,
            file: None,
            size: 0,
        }
    }

    fn numbered(&self, n: usize) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(format!(".{n}"));
        PathBuf::from(name)
    }

    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        if self.file.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.size = file.metadata()?.len();
            self.file = Some(file);
        }
        let needed = line.len() as u64 + 1;
        if self.size > 0 && self.size + needed > self.max_bytes {
            self.roll()?;
        }
        let file = self.file.as_mut().expect("opened above");
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        self.size += needed;
        Ok(())
    }

    fn roll(&mut self) -> io::Result<()> {
        self.file = None;
        if self.older == 0 {
            fs::remove_file(&self.path)?;
        } else {
            for n in (1..self.older).rev() {
                let from = self.numbered(n);
                if from.exists() {
                    fs::rename(&from, self.numbered(n + 1))?;
                }
            }
            fs::rename(&self.path, self.numbered(1))?;
        }
        self.file = Some(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?,
        );
        self.size = 0;
        Ok(())
    }
}

// MARK: - Export

/// The sender's stats logs ("Write a stats log"), added when they exist.
pub fn stats_files() -> Vec<PathBuf> {
    crate::identity::config_dir()
        .map(|dir| dir.join("logs"))
        .map(|logs| {
            vec![
                logs.join("sender-stats.jsonl"),
                logs.join("sender-events.jsonl"),
            ]
        })
        .unwrap_or_default()
}

/// Where an export goes: the Downloads folder.
pub fn downloads_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| PathBuf::from(home).join("Downloads"))
}

/// Selects `path` in a Finder window.
pub fn reveal_in_finder(path: &Path) -> Result<(), String> {
    let status = Command::new("/usr/bin/open")
        .arg("-R")
        .arg(path)
        .status()
        .map_err(|e| format!("cannot open Finder: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Finder could not show {}", path.display()))
    }
}

/// The system log `log show` adds to an export: this app's own process
/// (CoreBluetooth and Core Audio report there), the audio driver, the
/// Bluetooth daemon's connects, disconnects and power changes, and
/// Control Center's Bluetooth menu.
pub const SYSTEM_LOG_PREDICATE: &str = concat!(
    "process == \"suite-desktop-gpui\"",
    " OR subsystem BEGINSWITH \"dev.audiosuite\"",
    " OR (process == \"bluetoothd\" AND (eventMessage CONTAINS[c] \"connect\" OR eventMessage CONTAINS[c] \"power\" OR eventMessage CONTAINS[c] \"page\"))",
    " OR (process == \"ControlCenter\" AND eventMessage CONTAINS[c] \"bluetooth\")",
);

/// How far back the system log of an export reaches.
pub const SYSTEM_LOG_SPAN: &str = "2h";

/// What an export holds besides the files.
pub struct ExportRequest<'a> {
    /// The folder of `audio-suite.log` and its older files.
    pub log_dir: &'a Path,
    /// Other files to add when they exist (the sender's stats logs).
    pub extra_files: Vec<PathBuf>,
    /// `info.txt`, a line each: versions and switches.
    pub info: Vec<(String, String)>,
    /// The ZIP goes here (the Downloads folder).
    pub out_dir: &'a Path,
}

/// Builds `Audio Suite logs <date>.zip` in `out_dir` and returns its path.
pub fn export(request: &ExportRequest<'_>) -> Result<PathBuf, String> {
    export_with(request, SystemTime::now(), write_system_log)
}

/// [`export`] with the clock and the system log given (tests).
pub fn export_with(
    request: &ExportRequest<'_>,
    now: SystemTime,
    system_log: impl FnOnce(&Path),
) -> Result<PathBuf, String> {
    let stamp = utc_timestamp(now);
    // `2026-12-06 13.27 UTC`: no colons in a file name.
    let label = format!("{} {}.{} UTC", &stamp[..10], &stamp[11..13], &stamp[14..16]);
    let name = format!("Audio Suite logs {label}");
    let scratch = std::env::temp_dir().join(format!(
        "audio-suite-export-{}-{}",
        std::process::id(),
        now.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let folder = scratch.join(&name);
    let result = (|| {
        fs::create_dir_all(&folder)
            .map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
        if let Ok(entries) = fs::read_dir(request.log_dir) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with(FILE_NAME) {
                    copy_into(&entry.path(), &folder)?;
                }
            }
        }
        for extra in &request.extra_files {
            if extra.is_file() {
                copy_into(extra, &folder)?;
            }
        }
        let mut info = String::new();
        let _ = writeln!(info, "Exported: {stamp}");
        for (key, value) in &request.info {
            let _ = writeln!(info, "{key}: {value}");
        }
        for (key, program, args) in [
            ("macOS", "/usr/bin/sw_vers", &["-productVersion"][..]),
            ("macOS build", "/usr/bin/sw_vers", &["-buildVersion"][..]),
            ("Model", "/usr/sbin/sysctl", &["-n", "hw.model"][..]),
            ("Time zone offset", "/bin/date", &["+%z"][..]),
        ] {
            if let Some(value) = command_output(program, args) {
                let _ = writeln!(info, "{key}: {value}");
            }
        }
        fs::write(folder.join("info.txt"), info)
            .map_err(|e| format!("cannot write info.txt: {e}"))?;
        system_log(&folder.join("system.log"));
        fs::create_dir_all(request.out_dir)
            .map_err(|e| format!("cannot create {}: {e}", request.out_dir.display()))?;
        let zip = free_name(request.out_dir, &name, "zip");
        let status = Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
            .arg(&folder)
            .arg(&zip)
            .status()
            .map_err(|e| format!("cannot run ditto: {e}"))?;
        if !status.success() {
            return Err(format!("ditto could not write {}", zip.display()));
        }
        Ok(zip)
    })();
    let _ = fs::remove_dir_all(&scratch);
    result
}

fn copy_into(file: &Path, folder: &Path) -> Result<(), String> {
    let name = file
        .file_name()
        .ok_or_else(|| format!("{} has no file name", file.display()))?;
    fs::copy(file, folder.join(name))
        .map(drop)
        .map_err(|e| format!("cannot copy {}: {e}", file.display()))
}

/// `dir/name.ext`, or `dir/name 2.ext` and so on when it exists.
fn free_name(dir: &Path, name: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{name}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{name} {n}.{ext}")))
        .find(|p| !p.exists())
        .expect("an unused name")
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// `log show` of [`SYSTEM_LOG_PREDICATE`] into `path`; a failure or a
/// minute's wait is written into the file instead.
fn write_system_log(path: &Path) {
    let note = |text: String| {
        let _ = fs::write(path, text);
    };
    let Ok(file) = File::create(path) else { return };
    let child = Command::new("/usr/bin/log")
        .args([
            "show",
            "--last",
            SYSTEM_LOG_SPAN,
            "--style",
            "compact",
            "--info",
            "--debug",
            "--predicate",
            SYSTEM_LOG_PREDICATE,
        ])
        .stdout(file)
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return note(format!("could not run log show: {e}\n")),
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let mut f = OpenOptions::new().append(true).open(path).ok();
                if let Some(f) = f.as_mut() {
                    let _ = writeln!(f, "\n(log show stopped after a minute)");
                }
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("suite-diag-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_this_suites_detail_is_written_and_only_when_asked() {
        use log::Level::*;
        assert!(!wanted(Warn, "gpui::window", false), "off writes nothing");
        assert!(!wanted(Error, "peer_link::net::runner", false), "off writes nothing");
        assert!(!wanted(Info, "peer_link::net::runner", false));
        assert!(wanted(Error, PANIC_TARGET, false), "a crash is written anyway");
        assert!(wanted(Warn, "gpui::window", true));
        assert!(wanted(Error, "peer_link::net::runner", true));
        assert!(wanted(Info, "peer_link::net::runner", true));
        assert!(wanted(Debug, "suite_desktop_core::handoff", true));
        assert!(!wanted(Trace, "suite_desktop_core::handoff", true));
        assert!(!wanted(Info, "gpui::window", true));
        assert!(!wanted(Debug, "peer_linkage", true));
    }

    #[test]
    fn timestamps_are_utc_dates() {
        assert_eq!(utc_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            utc_timestamp(UNIX_EPOCH + Duration::from_millis(951_782_400_250)),
            "2000-02-29T00:00:00.250Z"
        );
        assert_eq!(
            utc_timestamp(UNIX_EPOCH + Duration::from_secs(1_796_563_648)),
            "2026-12-06T13:27:28.000Z"
        );
    }

    #[test]
    fn a_line_holds_time_level_thread_target_and_text() {
        let line = format_line(
            UNIX_EPOCH,
            log::Level::Warn,
            "peer_link::net::runner",
            "session",
            &format_args!("lost\nlink"),
        );
        assert_eq!(
            line,
            "1970-01-01T00:00:00.000Z WARN  [session] peer_link::net::runner: lost\n    link"
        );
    }

    #[test]
    fn the_file_rolls_over_and_keeps_the_newest_older_files() {
        let dir = scratch("roll");
        let path = dir.join(FILE_NAME);
        let mut file = RollingFile::new(path.clone(), 25, 2);
        for n in 0..8 {
            file.write_line(&format!("line {n:02} xxxxxx")).unwrap();
        }
        // 16 bytes a line: one line per file.
        assert_eq!(fs::read_to_string(&path).unwrap(), "line 07 xxxxxx\n");
        assert_eq!(
            fs::read_to_string(dir.join("audio-suite.log.1")).unwrap(),
            "line 06 xxxxxx\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("audio-suite.log.2")).unwrap(),
            "line 05 xxxxxx\n"
        );
        assert!(!dir.join("audio-suite.log.3").exists());
        // Reopened later: appends to what is there.
        let mut again = RollingFile::new(path.clone(), 1000, 2);
        again.write_line("after").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "line 07 xxxxxx\nafter\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_export_zips_the_logs_the_stats_the_system_log_and_the_info() {
        let dir = scratch("export");
        let logs = dir.join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join(FILE_NAME), "now\n").unwrap();
        fs::write(logs.join("audio-suite.log.1"), "before\n").unwrap();
        fs::write(logs.join("other.txt"), "not ours\n").unwrap();
        let stats = dir.join("sender-stats.jsonl");
        fs::write(&stats, "{}\n").unwrap();
        let out = dir.join("out");
        let request = ExportRequest {
            log_dir: &logs,
            extra_files: vec![stats, dir.join("missing.jsonl")],
            info: vec![("App".into(), "Audio Suite 9.9.9".into())],
            out_dir: &out,
        };
        let at = UNIX_EPOCH + Duration::from_secs(1_796_563_648);
        let zip = export_with(&request, at, |path| {
            fs::write(path, "bluetoothd: connected\n").unwrap()
        })
        .unwrap();
        assert_eq!(zip, out.join("Audio Suite logs 2026-12-06 13.27 UTC.zip"));
        // A second export of the same minute gets a name of its own.
        let second = export_with(&request, at, |path| fs::write(path, "").unwrap()).unwrap();
        assert_eq!(
            second,
            out.join("Audio Suite logs 2026-12-06 13.27 UTC 2.zip")
        );

        let unpacked = dir.join("unpacked");
        assert!(Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .arg(&zip)
            .arg(&unpacked)
            .status()
            .unwrap()
            .success());
        let folder = unpacked.join("Audio Suite logs 2026-12-06 13.27 UTC");
        let mut names: Vec<String> = fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "audio-suite.log",
                "audio-suite.log.1",
                "info.txt",
                "sender-stats.jsonl",
                "system.log"
            ]
        );
        let info = fs::read_to_string(folder.join("info.txt")).unwrap();
        assert!(info.contains("App: Audio Suite 9.9.9"), "{info}");
        assert!(info.contains("macOS: "), "{info}");
        assert_eq!(
            fs::read_to_string(folder.join("system.log")).unwrap(),
            "bluetoothd: connected\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
