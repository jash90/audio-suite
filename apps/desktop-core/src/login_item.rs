//! "Launch at login" without the Tauri autostart plugin (the native window).
//!
//! Two ways, chosen by where the binary runs from ([`bundle_of`]):
//! - inside an `.app` bundle: the bundle itself as a login item
//!   (`SMAppService.mainAppService`, macOS 13+), listed by macOS under
//!   System Settings > General > Login Items;
//! - an unbundled binary (a development build): a LaunchAgent plist in
//!   `~/Library/LaunchAgents` that starts it with `--background`.
//!
//! The OS side is behind [`LoginService`], so [`SystemLoginItem`] is tested
//! with fakes; the plist is built by a pure function. The setting itself
//! stays in the shared settings ([`crate::Settings::launch_at_login`]),
//! written by [`crate::AppCore::set_launch_at_login`] after this succeeds.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::app::LoginItem;

/// The LaunchAgent label (and file name) of the native window. Distinct
/// from the Tauri app's agent, so the two never overwrite each other.
pub const AGENT_LABEL: &str = "dev.audiosuite.desktop-gpui";

/// What the system reports about the login item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginStatus {
    Enabled,
    NotRegistered,
    /// Registered, but the user has to allow it in System Settings.
    RequiresApproval,
    /// The system cannot find the app (not a bundle it knows).
    NotFound,
}

/// The OS side of a login item.
pub trait LoginService: Send {
    fn register(&self) -> Result<(), String>;
    fn unregister(&self) -> Result<(), String>;
    fn status(&self) -> LoginStatus;
}

/// The `.app` bundle `exe` runs from (`…/Name.app/Contents/MacOS/exe`), if any.
pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let is_bundle = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"));
    is_bundle.then(|| bundle.to_path_buf())
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// A LaunchAgent that starts `program` with `args` at login (and not again
/// when it quits).
pub fn launch_agent_plist(label: &str, program: &Path, args: &[&str]) -> String {
    let mut arguments = format!("    <string>{}</string>\n", xml_escape(&program.to_string_lossy()));
    for arg in args {
        arguments.push_str(&format!("    <string>{}</string>\n", xml_escape(arg)));
    }
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n",
            "<dict>\n",
            "  <key>Label</key>\n",
            "  <string>{label}</string>\n",
            "  <key>ProgramArguments</key>\n",
            "  <array>\n",
            "{arguments}",
            "  </array>\n",
            "  <key>RunAtLoad</key>\n",
            "  <true/>\n",
            "  <key>KeepAlive</key>\n",
            "  <false/>\n",
            "  <key>ProcessType</key>\n",
            "  <string>Interactive</string>\n",
            "</dict>\n",
            "</plist>\n",
        ),
        label = xml_escape(label),
        arguments = arguments,
    )
}

/// A LaunchAgent file: registering writes it, unregistering removes it.
/// launchd reads it at the next login; nothing is loaded now.
pub struct LaunchAgentFile {
    path: PathBuf,
    contents: String,
}

impl LaunchAgentFile {
    /// `<dir>/<label>.plist` starting `program --background`.
    pub fn new(dir: &Path, label: &str, program: &Path) -> Self {
        Self { path: dir.join(format!("{label}.plist")), contents: launch_agent_plist(label, program, &["--background"]) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl LoginService for LaunchAgentFile {
    fn register(&self) -> Result<(), String> {
        let write = || -> io::Result<()> {
            if let Some(dir) = self.path.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&self.path, &self.contents)
        };
        write().map_err(|e| format!("launch at login: could not write the login agent: {e}"))
    }

    fn unregister(&self) -> Result<(), String> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("launch at login: could not remove the login agent: {e}")),
        }
    }

    /// Enabled only when the file starts this binary (a stale agent for a
    /// moved build counts as not registered).
    fn status(&self) -> LoginStatus {
        match fs::read_to_string(&self.path) {
            Ok(text) if text == self.contents => LoginStatus::Enabled,
            _ => LoginStatus::NotRegistered,
        }
    }
}

/// The bundle itself as a login item (`SMAppService.mainAppService`).
#[cfg(target_os = "macos")]
pub struct MainAppService;

#[cfg(target_os = "macos")]
impl LoginService for MainAppService {
    fn register(&self) -> Result<(), String> {
        use objc2_service_management::SMAppService;
        // SAFETY: plain calls on the shared main-app service object.
        unsafe { SMAppService::mainAppService().registerAndReturnError() }
            .map_err(|e| format!("launch at login: {}", e.localizedDescription()))
    }

    fn unregister(&self) -> Result<(), String> {
        use objc2_service_management::SMAppService;
        // SAFETY: as in `register`.
        unsafe { SMAppService::mainAppService().unregisterAndReturnError() }
            .map_err(|e| format!("launch at login: {}", e.localizedDescription()))
    }

    fn status(&self) -> LoginStatus {
        use objc2_service_management::{SMAppService, SMAppServiceStatus};
        // SAFETY: as in `register`.
        match unsafe { SMAppService::mainAppService().status() } {
            SMAppServiceStatus::Enabled => LoginStatus::Enabled,
            SMAppServiceStatus::RequiresApproval => LoginStatus::RequiresApproval,
            SMAppServiceStatus::NotFound => LoginStatus::NotFound,
            _ => LoginStatus::NotRegistered,
        }
    }
}

/// What the user reads when macOS wants the login item allowed first.
pub const NEEDS_APPROVAL: &str =
    "macOS asks you to allow Audio Suite first: System Settings > General > Login Items. Then turn this on again.";

/// "Launch at login" over a [`LoginService`].
pub struct SystemLoginItem {
    service: Box<dyn LoginService>,
}

impl SystemLoginItem {
    pub fn with(service: Box<dyn LoginService>) -> Self {
        Self { service }
    }

    /// The service for this process: the bundle when it runs from one
    /// (macOS), else a LaunchAgent for the binary. `None` when neither
    /// applies (no executable path, no home directory, not macOS).
    pub fn for_current_exe() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        Self::for_exe(&exe, std::env::var_os("HOME").map(PathBuf::from).as_deref())
    }

    /// As [`SystemLoginItem::for_current_exe`] for `exe` and `home`.
    pub fn for_exe(exe: &Path, home: Option<&Path>) -> Option<Self> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        #[cfg(target_os = "macos")]
        if bundle_of(exe).is_some() {
            return Some(Self::with(Box::new(MainAppService)));
        }
        let agents = home?.join("Library/LaunchAgents");
        Some(Self::with(Box::new(LaunchAgentFile::new(&agents, AGENT_LABEL, exe))))
    }

    /// A login item that cannot be turned on (no executable path, no home
    /// directory, not macOS).
    pub fn unavailable() -> Self {
        Self::with(Box::new(Unavailable))
    }

    pub fn status(&self) -> LoginStatus {
        self.service.status()
    }
}

struct Unavailable;

impl LoginService for Unavailable {
    fn register(&self) -> Result<(), String> {
        Err("Launch at login is not available on this system.".into())
    }
    fn unregister(&self) -> Result<(), String> {
        Ok(())
    }
    fn status(&self) -> LoginStatus {
        LoginStatus::NotRegistered
    }
}

impl LoginItem for SystemLoginItem {
    fn is_enabled(&self) -> Option<bool> {
        Some(self.service.status() == LoginStatus::Enabled)
    }

    fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        if enabled {
            if self.service.status() != LoginStatus::Enabled {
                self.service.register()?;
            }
            match self.service.status() {
                LoginStatus::Enabled => Ok(()),
                LoginStatus::RequiresApproval => Err(NEEDS_APPROVAL.into()),
                LoginStatus::NotFound => Err("launch at login: macOS cannot find this app; move it to Applications first.".into()),
                LoginStatus::NotRegistered => Err("launch at login: the login item did not register.".into()),
            }
        } else {
            match self.service.status() {
                LoginStatus::NotRegistered | LoginStatus::NotFound => Ok(()),
                LoginStatus::Enabled | LoginStatus::RequiresApproval => self.service.unregister(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A login service that only records calls.
    #[derive(Clone)]
    struct Fake {
        status: Arc<Mutex<LoginStatus>>,
        /// What a registration turns the status into.
        after_register: LoginStatus,
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Fake {
        fn new(status: LoginStatus, after_register: LoginStatus) -> Self {
            Self { status: Arc::new(Mutex::new(status)), after_register, calls: Arc::default() }
        }
        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl LoginService for Fake {
        fn register(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("register");
            *self.status.lock().unwrap() = self.after_register;
            Ok(())
        }
        fn unregister(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("unregister");
            *self.status.lock().unwrap() = LoginStatus::NotRegistered;
            Ok(())
        }
        fn status(&self) -> LoginStatus {
            *self.status.lock().unwrap()
        }
    }

    #[test]
    fn bundles_are_found_from_the_executable_path() {
        let exe = Path::new("/Applications/Audio Suite.app/Contents/MacOS/suite-desktop-gpui");
        assert_eq!(bundle_of(exe), Some(PathBuf::from("/Applications/Audio Suite.app")));
        assert_eq!(bundle_of(Path::new("/opt/build/target/debug/suite-desktop-gpui")), None);
        assert_eq!(bundle_of(Path::new("/opt/Tool.app/Contents/Resources/helper")), None);
        assert_eq!(bundle_of(Path::new("/opt/Contents/MacOS/tool")), None, "no .app around it");
        assert_eq!(bundle_of(Path::new("tool")), None);
    }

    #[test]
    fn the_agent_plist_starts_the_binary_in_the_background() {
        let plist = launch_agent_plist(AGENT_LABEL, Path::new("/opt/build/A&B <x>/suite-desktop-gpui"), &["--background"]);
        assert!(plist.contains("<string>dev.audiosuite.desktop-gpui</string>"));
        assert!(plist.contains("<string>/opt/build/A&amp;B &lt;x&gt;/suite-desktop-gpui</string>\n    <string>--background</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n  <true/>"));
        assert!(plist.contains("<key>KeepAlive</key>\n  <false/>"));
    }

    #[test]
    fn a_launch_agent_file_registers_and_unregisters() {
        let dir = std::env::temp_dir().join(format!("suite-login-agent-{}", std::process::id()));
        let agent = LaunchAgentFile::new(&dir.join("LaunchAgents"), AGENT_LABEL, Path::new("/opt/build/suite-desktop-gpui"));
        assert_eq!(agent.status(), LoginStatus::NotRegistered);
        agent.unregister().expect("removing a missing agent is fine");
        let mut item = SystemLoginItem::with(Box::new(LaunchAgentFile::new(
            &dir.join("LaunchAgents"),
            AGENT_LABEL,
            Path::new("/opt/build/suite-desktop-gpui"),
        )));
        item.set_enabled(true).unwrap();
        assert_eq!(agent.status(), LoginStatus::Enabled);
        assert!(agent.path().ends_with("LaunchAgents/dev.audiosuite.desktop-gpui.plist"));
        // A build that moved: the agent starts another path, so it is not ours.
        let moved = LaunchAgentFile::new(&dir.join("LaunchAgents"), AGENT_LABEL, Path::new("/opt/other/suite-desktop-gpui"));
        assert_eq!(moved.status(), LoginStatus::NotRegistered);
        item.set_enabled(false).unwrap();
        assert_eq!(agent.status(), LoginStatus::NotRegistered);
        assert!(!agent.path().exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enabling_registers_once_and_disabling_unregisters() {
        let fake = Fake::new(LoginStatus::NotRegistered, LoginStatus::Enabled);
        let mut item = SystemLoginItem::with(Box::new(fake.clone()));
        item.set_enabled(true).unwrap();
        item.set_enabled(true).unwrap();
        assert_eq!(fake.calls(), ["register"], "already enabled: no second registration");
        item.set_enabled(false).unwrap();
        item.set_enabled(false).unwrap();
        assert_eq!(fake.calls(), ["register", "unregister"], "already off: nothing to remove");
    }

    #[test]
    fn approval_needed_is_a_message_not_a_success() {
        let fake = Fake::new(LoginStatus::NotRegistered, LoginStatus::RequiresApproval);
        let mut item = SystemLoginItem::with(Box::new(fake.clone()));
        assert_eq!(item.set_enabled(true).unwrap_err(), NEEDS_APPROVAL);
        // Turning it off withdraws the pending registration.
        item.set_enabled(false).unwrap();
        assert_eq!(fake.calls(), ["register", "unregister"]);
        let missing = Fake::new(LoginStatus::NotFound, LoginStatus::NotFound);
        assert!(SystemLoginItem::with(Box::new(missing)).set_enabled(true).unwrap_err().contains("cannot find"));
    }

    #[test]
    fn an_unbundled_binary_gets_a_launch_agent_in_home() {
        let item = SystemLoginItem::for_exe(Path::new("/opt/build/suite-desktop-gpui"), Some(Path::new("/nonexistent-home")));
        if cfg!(target_os = "macos") {
            assert_eq!(item.expect("macOS has a login item").status(), LoginStatus::NotRegistered);
        } else {
            assert!(item.is_none());
        }
        assert!(SystemLoginItem::for_exe(Path::new("/opt/build/suite-desktop-gpui"), None).is_none(), "no home: no agent");
        let mut none = SystemLoginItem::unavailable();
        assert!(none.set_enabled(true).is_err());
        none.set_enabled(false).unwrap();
    }
}
