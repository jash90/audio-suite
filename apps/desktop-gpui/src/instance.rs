//! One running app per user. A second launch (the login agent, `open -n`,
//! a development build started beside the bundle) hands off to the running
//! one and exits before it starts the engine: two copies would claim the
//! same Bonjour name, ports and settings file.
//!
//! - The first launch takes an exclusive lock on a file and listens on a
//!   Unix socket next to it ([`SocketInstances`]). The lock goes with the
//!   process, so a crash leaves nothing stale behind.
//! - A later launch that would open the window asks the running one to show
//!   its window (`show` on the socket) and exits; a `--background` launch
//!   just exits.
//!
//! The decision ([`start`]) is behind [`Instances`], so it is tested
//! without files or sockets.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

/// What this launch asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Launch {
    /// Open the window (a launch from Finder, Spotlight or a terminal).
    Window,
    /// Stay in the menu bar (`--background`, the login agent).
    Background,
}

/// The OS side of the guard.
pub trait Instances {
    /// Held by the first instance for as long as it runs.
    type Guard;
    /// `Ok(Some(_))` when no other instance runs; `Ok(None)` when one does.
    fn claim(&self) -> io::Result<Option<Self::Guard>>;
    /// Asks the running instance to show its window.
    fn ask_to_show(&self) -> io::Result<()>;
}

/// What `main` does next.
#[derive(Debug)]
pub enum Start<G> {
    /// Run the app. `None`: the guard could not be set up, so the app runs
    /// without it (better a second copy than no app at all).
    Run(Option<G>),
    /// Another instance runs; exit now.
    Exit {
        /// The running instance was asked to show its window.
        handed_off: bool,
    },
}

/// Decides whether this process runs, and hands a window launch off to the
/// running instance. `warn` gets what goes wrong on the way.
pub fn start<I: Instances>(instances: &I, launch: Launch, mut warn: impl FnMut(String)) -> Start<I::Guard> {
    match instances.claim() {
        Ok(Some(guard)) => Start::Run(Some(guard)),
        Err(error) => {
            warn(format!("single-instance check failed, starting anyway: {error}"));
            Start::Run(None)
        }
        Ok(None) => match launch {
            Launch::Background => Start::Exit { handed_off: false },
            Launch::Window => match instances.ask_to_show() {
                Ok(()) => Start::Exit { handed_off: true },
                Err(error) => {
                    warn(format!("Audio Suite is already running; could not ask it to show its window: {error}"));
                    Start::Exit { handed_off: false }
                }
            },
        },
    }
}

/// The message a later launch sends.
const SHOW: &[u8] = b"show\n";
/// Connection attempts while the first instance may still be binding its
/// socket (it takes the lock first).
const CONNECT_ATTEMPTS: u32 = 10;
const CONNECT_RETRY: Duration = Duration::from_millis(100);

/// A lock file and a Unix socket in one directory.
pub struct SocketInstances {
    lock: PathBuf,
    socket: PathBuf,
}

impl SocketInstances {
    /// `<dir>/desktop-gpui.lock` and `<dir>/desktop-gpui.sock`.
    pub fn in_dir(dir: &Path) -> Self {
        Self { lock: dir.join("desktop-gpui.lock"), socket: dir.join("desktop-gpui.sock") }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket
    }
}

/// The first instance's lock and socket.
#[derive(Debug)]
pub struct Guard {
    lock: File,
    listener: io::Result<UnixListener>,
}

impl Guard {
    /// Calls `on_show` (on a thread of its own) each time a later launch
    /// asks for the window. The lock is held until the process ends, even
    /// when this fails: `Err` means the socket could not be bound or served,
    /// so later launches still exit but cannot hand off.
    pub fn serve(self, on_show: impl Fn() + Send + 'static) -> io::Result<()> {
        let Guard { lock, listener } = self;
        // The lock is the guard: dropping it on an error path below would
        // let the next launch start a second copy.
        std::mem::forget(lock);
        let listener = listener?;
        thread::Builder::new().name("single-instance".into()).spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut message = [0u8; 16];
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let read = stream.read(&mut message).unwrap_or(0);
                if message[..read].starts_with(SHOW) {
                    on_show();
                }
            }
        })?;
        Ok(())
    }
}

impl Instances for SocketInstances {
    type Guard = Guard;

    fn claim(&self) -> io::Result<Option<Guard>> {
        if let Some(dir) = self.lock.parent() {
            fs::create_dir_all(dir)?;
        }
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(&self.lock)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
        // A socket left by an instance that ended: only the lock holder
        // gets here, so nobody listens on it.
        match fs::remove_file(&self.socket) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Ok(Some(Guard { lock, listener: Err(error) })),
        }
        Ok(Some(Guard { lock, listener: UnixListener::bind(&self.socket) }))
    }

    fn ask_to_show(&self) -> io::Result<()> {
        let mut last = io::Error::other("no attempt");
        for attempt in 0..CONNECT_ATTEMPTS {
            if attempt > 0 {
                thread::sleep(CONNECT_RETRY);
            }
            match UnixStream::connect(&self.socket) {
                Ok(mut stream) => return stream.write_all(SHOW),
                Err(error) => last = error,
            }
        }
        Err(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::sync::mpsc;

    /// Records what the decision asked of the OS side.
    struct Fake {
        claim: RefCell<Option<io::Result<Option<&'static str>>>>,
        show: Cell<Option<io::ErrorKind>>,
        asked: Cell<u32>,
    }

    impl Fake {
        fn new(claim: io::Result<Option<&'static str>>) -> Self {
            Self { claim: RefCell::new(Some(claim)), show: Cell::new(None), asked: Cell::new(0) }
        }
        fn failing_show(self, kind: io::ErrorKind) -> Self {
            self.show.set(Some(kind));
            self
        }
    }

    impl Instances for Fake {
        type Guard = &'static str;
        fn claim(&self) -> io::Result<Option<&'static str>> {
            self.claim.borrow_mut().take().expect("claimed once")
        }
        fn ask_to_show(&self) -> io::Result<()> {
            self.asked.set(self.asked.get() + 1);
            match self.show.get() {
                Some(kind) => Err(kind.into()),
                None => Ok(()),
            }
        }
    }

    fn run(fake: &Fake, launch: Launch) -> (Start<&'static str>, Vec<String>) {
        let mut warnings = Vec::new();
        let start = start(fake, launch, |w| warnings.push(w));
        (start, warnings)
    }

    #[test]
    fn the_first_instance_runs_with_its_guard() {
        for launch in [Launch::Window, Launch::Background] {
            let fake = Fake::new(Ok(Some("guard")));
            let (start, warnings) = run(&fake, launch);
            assert!(matches!(start, Start::Run(Some("guard"))));
            assert_eq!(fake.asked.get(), 0);
            assert!(warnings.is_empty());
        }
    }

    #[test]
    fn a_background_launch_beside_a_running_one_exits_quietly() {
        let fake = Fake::new(Ok(None));
        let (start, warnings) = run(&fake, Launch::Background);
        assert!(matches!(start, Start::Exit { handed_off: false }));
        assert_eq!(fake.asked.get(), 0, "the login agent never opens the window");
        assert!(warnings.is_empty());
    }

    #[test]
    fn a_window_launch_beside_a_running_one_hands_off_and_exits() {
        let fake = Fake::new(Ok(None));
        let (start, _) = run(&fake, Launch::Window);
        assert!(matches!(start, Start::Exit { handed_off: true }));
        assert_eq!(fake.asked.get(), 1);
    }

    #[test]
    fn a_failed_hand_off_still_exits() {
        let fake = Fake::new(Ok(None)).failing_show(io::ErrorKind::ConnectionRefused);
        let (start, warnings) = run(&fake, Launch::Window);
        assert!(matches!(start, Start::Exit { handed_off: false }), "never a second copy");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("already running"));
    }

    #[test]
    fn a_broken_guard_runs_the_app_anyway() {
        let fake = Fake::new(Err(io::ErrorKind::PermissionDenied.into()));
        let (start, warnings) = run(&fake, Launch::Window);
        assert!(matches!(start, Start::Run(None)));
        assert_eq!(fake.asked.get(), 0);
        assert!(warnings[0].contains("starting anyway"));
    }

    /// A scratch directory under the system temp dir (the socket path stays
    /// well under the 104-byte limit).
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("sg-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_lock_lets_one_instance_in_and_the_socket_carries_show() {
        let scratch = Scratch::new("show");
        let first = SocketInstances::in_dir(&scratch.0);
        let guard = first.claim().unwrap().expect("nobody runs yet");
        let second = SocketInstances::in_dir(&scratch.0);
        assert!(second.claim().unwrap().is_none(), "the lock is held");

        let (shown, on_show) = mpsc::channel();
        guard.serve(move || shown.send(()).unwrap()).unwrap();
        second.ask_to_show().unwrap();
        on_show.recv_timeout(Duration::from_secs(5)).expect("the first instance was asked to show");

        let mut warned = Vec::new();
        assert!(matches!(start(&second, Launch::Window, |w| warned.push(w)), Start::Exit { handed_off: true }));
        on_show.recv_timeout(Duration::from_secs(5)).expect("asked again");
        assert!(warned.is_empty());
    }

    #[test]
    fn an_ended_instance_leaves_nothing_that_blocks_the_next() {
        let scratch = Scratch::new("stale");
        let instances = SocketInstances::in_dir(&scratch.0);
        let guard = instances.claim().unwrap().expect("first");
        assert!(instances.socket_path().exists());
        // The process ends: the lock goes, the socket file stays.
        drop(guard);
        assert!(instances.socket_path().exists());
        let again = instances.claim().unwrap().expect("the lock went with the guard");
        assert!(again.listener.is_ok(), "the stale socket is replaced");
    }

    #[test]
    fn a_socket_that_cannot_be_bound_keeps_the_lock() {
        let scratch = Scratch::new("nobind");
        let first = SocketInstances::in_dir(&scratch.0);
        // A directory where the socket goes: it cannot be removed or bound.
        fs::create_dir_all(first.socket_path().join("blocker")).unwrap();
        let guard = first.claim().unwrap().expect("the lock is free");
        assert!(guard.serve(|| {}).is_err(), "no socket to serve");
        let second = SocketInstances::in_dir(&scratch.0);
        assert!(second.claim().unwrap().is_none(), "the lock outlives the failed serve");
        let mut warned = Vec::new();
        assert!(matches!(start(&second, Launch::Background, |w| warned.push(w)), Start::Exit { handed_off: false }));
    }

    #[test]
    fn nobody_listening_is_an_error_not_a_hang() {
        let scratch = Scratch::new("none");
        let instances = SocketInstances::in_dir(&scratch.0);
        fs::create_dir_all(&scratch.0).unwrap();
        assert!(instances.ask_to_show().is_err());
    }
}
