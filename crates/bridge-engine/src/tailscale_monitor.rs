//! Polls `tailscale status --json` off the control thread (Swift
//! `TailscaleMonitor`): every [`TailscaleMonitor::ACTIVE_INTERVAL`] while
//! streaming, every [`TailscaleMonitor::IDLE_INTERVAL`] otherwise (the
//! desktop sender has no menu to open; this computer's own tailnet
//! addresses must reach the phones before any stream so a phone can come
//! back over the tailnet), once at start and at once on activation.
//! Tolerates the CLI missing, Tailscale stopped or logged out, and a hung
//! CLI (killed and given up on after [`CliTailscaleProbe::TIMEOUT`]); a
//! poll the CLI gives no answer to is [`TailscaleState::ProbeFailed`], not
//! "stopped". Read-only: never logs in or changes anything.
//!
//! The system call sits behind [`TailscaleProbe`], so tests never run the
//! real CLI.

use std::fmt;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_proto::tailscale::TailscaleStatus;

use crate::sender_internet::TailscaleState;

/// One poll's result.
pub type TailscaleUpdate = (TailscaleState, Option<TailscaleStatus>);

/// Reads Tailscale's status (blocking; runs on the monitor's thread).
pub trait TailscaleProbe: Send + Sync + fmt::Debug {
    fn poll(&self) -> TailscaleUpdate;
}

/// Runs the Tailscale CLI.
#[derive(Clone, Debug)]
pub struct CliTailscaleProbe {
    candidates: Vec<PathBuf>,
    timeout: Duration,
}

impl Default for CliTailscaleProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl CliTailscaleProbe {
    /// Swift `processTimeout`.
    pub const TIMEOUT: Duration = Duration::from_secs(5);
    /// How long the output may take to arrive after the CLI exited.
    const OUTPUT_GRACE: Duration = Duration::from_millis(500);

    /// The usual CLI locations of this platform.
    pub fn new() -> Self {
        let candidates: &[&str] = if cfg!(target_os = "macos") {
            // Standalone / Homebrew CLI, then the app bundle's binary (it
            // acts as the CLI when given arguments).
            &["/usr/local/bin/tailscale", "/opt/homebrew/bin/tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"]
        } else if cfg!(windows) {
            &[r"C:\Program Files\Tailscale\tailscale.exe"]
        } else {
            &["/usr/bin/tailscale", "/usr/local/bin/tailscale", "/usr/sbin/tailscale"]
        };
        Self::with_candidates(candidates.iter().map(PathBuf::from).collect(), Self::TIMEOUT)
    }

    pub fn with_candidates(candidates: Vec<PathBuf>, timeout: Duration) -> Self {
        Self { candidates, timeout }
    }

    fn executable(&self) -> Option<&PathBuf> {
        self.candidates.iter().find(|path| is_executable(path))
    }

    /// The CLI's stdout, `None` when it failed to start, did not exit
    /// within the timeout, or left its stdout open past it. Never blocks
    /// longer than the timeout (plus [`Self::OUTPUT_GRACE`] after an exit):
    /// a CLI that survives the kill (a sandbox can deny signals, as the
    /// AppArmor profile of an Incus container does) or a process it started
    /// that still holds stdout is left behind; a detached thread reaps it.
    fn run(&self, path: &PathBuf) -> Option<Vec<u8>> {
        let mut child = Command::new(path)
            .args(["status", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let (output_tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut data = Vec::new();
            let _ = stdout.read_to_end(&mut data);
            let _ = output_tx.send(data);
        });
        let deadline = Instant::now() + self.timeout;
        let exited = loop {
            match child.try_wait() {
                Ok(Some(_)) => break true,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                _ => break false,
            }
        };
        if !exited {
            abandon(child);
            return None;
        }
        // The output is complete when stdout closes, which a process the
        // CLI left running can delay forever.
        output.recv_timeout(deadline.saturating_duration_since(Instant::now()).max(Self::OUTPUT_GRACE)).ok()
    }
}

/// Kills a CLI that overran its timeout, without waiting for it to die.
fn abandon(mut child: Child) {
    let _ = child.kill();
    // If the thread cannot start, the child stays a zombie until we exit.
    let _ = std::thread::Builder::new().name("tailscale-reaper".into()).spawn(move || {
        let _ = child.wait();
    });
}

impl TailscaleProbe for CliTailscaleProbe {
    fn poll(&self) -> TailscaleUpdate {
        let Some(path) = self.executable() else { return (TailscaleState::NotInstalled, None) };
        let Some(data) = self.run(path) else {
            return (TailscaleState::ProbeFailed, None);
        };
        match TailscaleStatus::parse(&data) {
            Some(status) if status.is_running() => (TailscaleState::Running, Some(status)),
            Some(status) => (TailscaleState::NotRunning(status.backend_state.clone()), Some(status)),
            None => (TailscaleState::NotRunning("Tailscale is not running".into()), None),
        }
    }
}

#[cfg(unix)]
fn is_executable(path: &PathBuf) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &PathBuf) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// The polling thread.
pub struct TailscaleMonitor {
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    updates: Receiver<TailscaleUpdate>,
    thread: Option<JoinHandle<()>>,
}

impl TailscaleMonitor {
    /// Swift `pollInterval`.
    pub const ACTIVE_INTERVAL: Duration = Duration::from_secs(10);
    pub const IDLE_INTERVAL: Duration = Duration::from_secs(30);
    const STEP: Duration = Duration::from_millis(100);

    pub fn start(probe: Arc<dyn TailscaleProbe>) -> io::Result<Self> {
        Self::with_intervals(probe, Self::ACTIVE_INTERVAL, Self::IDLE_INTERVAL)
    }

    pub fn with_intervals(probe: Arc<dyn TailscaleProbe>, active: Duration, idle: Duration) -> io::Result<Self> {
        let active_flag = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, updates) = mpsc::channel();
        let thread = {
            let (active_flag, stop) = (Arc::clone(&active_flag), Arc::clone(&stop));
            std::thread::Builder::new().name("tailscale-monitor".into()).spawn(move || {
                let mut last_poll: Option<Instant> = None;
                let mut was_active = false;
                while !stop.load(Ordering::SeqCst) {
                    let is_active = active_flag.load(Ordering::SeqCst);
                    let interval = if is_active { active } else { idle };
                    let due = last_poll.map_or(true, |at| at.elapsed() >= interval) || (is_active && !was_active);
                    was_active = is_active;
                    if due {
                        last_poll = Some(Instant::now());
                        if tx.send(probe.poll()).is_err() {
                            return;
                        }
                    }
                    std::thread::sleep(Self::STEP);
                }
            })?
        };
        Ok(Self { active: active_flag, stop, updates, thread: Some(thread) })
    }

    /// Streaming: poll more often (and at once on activation).
    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::SeqCst);
    }

    /// The newest result since the last call.
    pub fn latest(&self) -> Option<TailscaleUpdate> {
        self.updates.try_iter().last()
    }
}

impl Drop for TailscaleMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Debug, Default)]
    struct CountingProbe {
        polls: AtomicUsize,
    }

    impl TailscaleProbe for CountingProbe {
        fn poll(&self) -> TailscaleUpdate {
            self.polls.fetch_add(1, Ordering::SeqCst);
            (TailscaleState::NotInstalled, None)
        }
    }

    fn wait_for(mut condition: impl FnMut() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < Duration::from_secs(20), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn polls_at_start_and_at_once_on_activation() {
        let probe = Arc::new(CountingProbe::default());
        let monitor =
            TailscaleMonitor::with_intervals(probe.clone(), Duration::from_secs(3600), Duration::from_secs(3600))
                .unwrap();
        wait_for(|| probe.polls.load(Ordering::SeqCst) == 1);
        wait_for(|| monitor.latest().is_some());
        monitor.set_active(true);
        // The result is sent after the probe counts the poll.
        let mut latest = None;
        wait_for(|| {
            latest = latest.take().or_else(|| monitor.latest());
            latest.is_some()
        });
        assert_eq!(probe.polls.load(Ordering::SeqCst), 2);
        assert_eq!(latest, Some((TailscaleState::NotInstalled, None)));
    }

    #[test]
    fn a_missing_cli_is_not_installed() {
        let probe = CliTailscaleProbe::with_candidates(vec![PathBuf::from("/nonexistent/tailscale")], Duration::from_secs(1));
        assert_eq!(probe.poll(), (TailscaleState::NotInstalled, None));
    }

    /// A stand-in CLI script in a fresh temporary directory.
    #[cfg(unix)]
    fn fake_cli(name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("suite-tailscale-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tailscale");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn the_cli_output_is_parsed_and_a_hung_cli_is_killed() {
        let json = r#"{"BackendState":"Running","Self":{"TailscaleIPs":["100.64.0.1"]},"Peer":{}}"#;
        let ok = fake_cli("ok", &format!("[ \"$1 $2\" = \"status --json\" ] && echo '{json}'"));
        let probe = CliTailscaleProbe::with_candidates(vec![PathBuf::from("/nonexistent/tailscale"), ok.clone()], Duration::from_secs(10));
        let (state, status) = probe.poll();
        assert_eq!(state, TailscaleState::Running);
        assert_eq!(status.unwrap().self_addresses, ["100.64.0.1"]);

        let stopped = fake_cli("stopped", r#"echo '{"BackendState":"Stopped"}'"#);
        let probe = CliTailscaleProbe::with_candidates(vec![stopped.clone()], Duration::from_secs(10));
        assert_eq!(probe.poll().0, TailscaleState::NotRunning("Stopped".into()));

        let hung = fake_cli("hung", "exec sleep 30");
        let probe = CliTailscaleProbe::with_candidates(vec![hung.clone()], Duration::from_millis(300));
        let start = Instant::now();
        assert_eq!(probe.poll(), (TailscaleState::ProbeFailed, None));
        assert!(start.elapsed() < Duration::from_secs(10), "the hung CLI was killed");
        for path in [ok, stopped, hung] {
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    /// The poll gives up at the timeout even when the process holding the
    /// CLI's stdout is not the one it can kill or wait for: a hung child of
    /// the CLI (as when the kill is denied on a CI runner), or a background
    /// process of a CLI that already exited.
    #[cfg(unix)]
    #[test]
    fn a_cli_whose_stdout_stays_open_is_given_up_on_at_the_timeout() {
        let json = r#"{"BackendState":"Running","Self":{"TailscaleIPs":["100.64.0.1"]},"Peer":{}}"#;
        let hung_child = fake_cli("hung-child", "sleep 30\n:");
        let lingering = fake_cli("lingering", &format!("sleep 30 &\necho '{json}'"));
        for cli in [&hung_child, &lingering] {
            let probe = CliTailscaleProbe::with_candidates(vec![cli.clone()], Duration::from_millis(300));
            let start = Instant::now();
            assert_eq!(probe.poll(), (TailscaleState::ProbeFailed, None), "{cli:?}");
            assert!(start.elapsed() < Duration::from_secs(10), "{cli:?} took {:?}", start.elapsed());
        }
        for path in [hung_child, lingering] {
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }
}
