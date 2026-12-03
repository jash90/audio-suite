//! Keeps the app out of App Nap while audio streams (Swift Sender:
//! `ProcessInfo.beginActivity(options: [.userInitiated, .latencyCritical])`
//! while streaming). A menu-bar app without a visible window is a prime
//! App Nap candidate; Swift measured a windowless sender starved to 26 of
//! 194 kB/s without the activity.
//!
//! [`NapGuard`] is the pure part: it begins the activity once when
//! streaming starts and ends it once when it stops. The shell calls
//! [`NapGuard::set`] from its activity poll (it runs while the window is
//! closed too). The guard stays on the thread that made it.

/// Begins and ends the system activity.
pub trait ActivityHold {
    fn begin(&mut self);
    fn end(&mut self);
}

pub struct NapGuard {
    hold: Box<dyn ActivityHold>,
    held: bool,
}

impl NapGuard {
    pub fn new(hold: Box<dyn ActivityHold>) -> Self {
        Self { hold, held: false }
    }

    /// The real activity on macOS; nothing elsewhere.
    pub fn system() -> Self {
        Self::new(Box::new(SystemHold::default()))
    }

    /// Streaming (or playing a Mac here) or not.
    pub fn set(&mut self, active: bool) {
        if active != self.held {
            if active {
                self.hold.begin();
            } else {
                self.hold.end();
            }
            self.held = active;
        }
    }

    pub fn held(&self) -> bool {
        self.held
    }
}

impl Drop for NapGuard {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// `NSProcessInfo` activity on macOS.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub struct SystemHold {
    token: Option<
        objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
    >,
}

#[cfg(target_os = "macos")]
impl ActivityHold for SystemHold {
    fn begin(&mut self) {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
        if self.token.is_none() {
            let reason = NSString::from_str("Streaming audio");
            let options = NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical;
            self.token = Some(
                NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason),
            );
        }
    }

    fn end(&mut self) {
        if let Some(token) = self.token.take() {
            // SAFETY: the token is the object `beginActivityWithOptions:reason:`
            // returned, ended once.
            unsafe { objc2_foundation::NSProcessInfo::processInfo().endActivity(&token) };
        }
    }
}

/// No App Nap here. (Not a unit struct, so `SystemHold::default()` reads
/// the same on every target.)
#[cfg(not(target_os = "macos"))]
#[derive(Default)]
pub struct SystemHold {
    _none: (),
}

#[cfg(not(target_os = "macos"))]
impl ActivityHold for SystemHold {
    fn begin(&mut self) {}
    fn end(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct Counting(Arc<Mutex<Vec<&'static str>>>);

    impl ActivityHold for Counting {
        fn begin(&mut self) {
            self.0.lock().unwrap().push("begin");
        }
        fn end(&mut self) {
            self.0.lock().unwrap().push("end");
        }
    }

    #[test]
    fn begins_and_ends_once_per_stream() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut guard = NapGuard::new(Box::new(Counting(calls.clone())));
        guard.set(false);
        guard.set(true);
        guard.set(true);
        assert!(guard.held());
        guard.set(false);
        guard.set(false);
        guard.set(true);
        drop(guard);
        assert_eq!(
            *calls.lock().unwrap(),
            ["begin", "end", "begin", "end"],
            "dropping ends a held activity"
        );
    }

    #[test]
    fn the_system_hold_begins_and_ends() {
        let mut guard = NapGuard::system();
        guard.set(true);
        guard.set(false);
        assert!(!guard.held());
    }
}
