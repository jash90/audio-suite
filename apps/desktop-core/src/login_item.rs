//! "Launch at login" without the Tauri autostart plugin (the native window).
//!
//! Two ways, chosen by where the binary runs from ([`bundle_of`]):
//! - inside an `.app` bundle: the bundle's login agent
//!   (`SMAppService.agent(plistName:)` with [`LOGIN_AGENT_PLIST`], macOS 13+),
//!   which starts the bundled binary with `--background`, so a login launch
//!   stays in the menu bar. macOS lists it under System Settings > General >
//!   Login Items;
//! - an unbundled binary (a development build): a LaunchAgent plist in
//!   `~/Library/LaunchAgents` that starts it with `--background`.
//!
//! Earlier builds registered the bundle itself (`SMAppService.mainApp`),
//! which starts without `--background` and so opens the window.
//! [`SystemLoginItem::migrate`] moves such a registration to the agent.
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

/// The login agent inside the bundle (`Contents/Library/LaunchAgents`;
/// source: `apps/desktop-gpui/bundle/`), copied there by
/// `scripts/release-macos-tray.sh --gpui`.
pub const LOGIN_AGENT_PLIST: &str = "dev.audiosuite.desktop.login.plist";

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

/// The bundle's login agent ([`LOGIN_AGENT_PLIST`]): starts the bundled
/// binary with `--background`.
#[cfg(target_os = "macos")]
pub struct BundledAgent;

#[cfg(target_os = "macos")]
fn agent_service() -> objc2::rc::Retained<objc2_service_management::SMAppService> {
    use objc2_foundation::NSString;
    use objc2_service_management::SMAppService;
    // SAFETY: a plain constructor; macOS looks the plist up in the bundle
    // when the service is registered or asked for its status.
    unsafe { SMAppService::agentServiceWithPlistName(&NSString::from_str(LOGIN_AGENT_PLIST)) }
}

#[cfg(target_os = "macos")]
fn status_of(status: objc2_service_management::SMAppServiceStatus) -> LoginStatus {
    use objc2_service_management::SMAppServiceStatus;
    match status {
        SMAppServiceStatus::Enabled => LoginStatus::Enabled,
        SMAppServiceStatus::RequiresApproval => LoginStatus::RequiresApproval,
        SMAppServiceStatus::NotFound => LoginStatus::NotFound,
        _ => LoginStatus::NotRegistered,
    }
}

#[cfg(target_os = "macos")]
impl LoginService for BundledAgent {
    fn register(&self) -> Result<(), String> {
        // SAFETY: a plain call on the agent's service object.
        unsafe { agent_service().registerAndReturnError() }
            .map_err(|e| format!("launch at login: {}", e.localizedDescription()))
    }

    fn unregister(&self) -> Result<(), String> {
        // SAFETY: as in `register`.
        unsafe { agent_service().unregisterAndReturnError() }
            .map_err(|e| format!("launch at login: {}", e.localizedDescription()))
    }

    fn status(&self) -> LoginStatus {
        // SAFETY: as in `register`.
        status_of(unsafe { agent_service().status() })
    }
}

/// The bundle itself as a login item (`SMAppService.mainAppService`), as
/// earlier builds registered it. Only read and withdrawn now
/// ([`SystemLoginItem::migrate`]).
#[cfg(target_os = "macos")]
pub struct LegacyMainApp;

#[cfg(target_os = "macos")]
impl LoginService for LegacyMainApp {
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
            .map_err(|e| format!("launch at login: could not remove the old login item: {}", e.localizedDescription()))
    }

    fn status(&self) -> LoginStatus {
        use objc2_service_management::SMAppService;
        // SAFETY: as in `register`.
        status_of(unsafe { SMAppService::mainAppService().status() })
    }
}

/// Opens System Settings > General > Login Items
/// (`SMAppService.openSystemSettingsLoginItems`).
#[cfg(target_os = "macos")]
pub struct SettingsOpener;

#[cfg(target_os = "macos")]
impl OpenLoginItems for SettingsOpener {
    fn open(&self) -> Result<(), String> {
        use objc2_service_management::SMAppService;
        // SAFETY: a class method without arguments (macOS 13+).
        unsafe { SMAppService::openSystemSettingsLoginItems() };
        Ok(())
    }
}

/// Opens the Login Items pane of System Settings.
pub trait OpenLoginItems: Send {
    fn open(&self) -> Result<(), String>;
}

/// Where there is no Login Items pane to open.
struct NoSettings;

impl OpenLoginItems for NoSettings {
    fn open(&self) -> Result<(), String> {
        Err("Login Items settings are not available on this system.".into())
    }
}

/// What the user reads when macOS wants the login item allowed first.
/// Once allowed, the item is on: nothing has to be turned on again.
pub const NEEDS_APPROVAL: &str =
    "macOS asks you to allow Audio Suite first: System Settings > General > Login Items. It starts at login once allowed.";

/// "Launch at login" over a [`LoginService`].
pub struct SystemLoginItem {
    service: Box<dyn LoginService>,
    /// What earlier builds registered instead (the bundle itself); it is
    /// withdrawn whenever this app's item changes.
    legacy: Option<Box<dyn LoginService>>,
    settings: Box<dyn OpenLoginItems>,
}

impl SystemLoginItem {
    pub fn with(service: Box<dyn LoginService>) -> Self {
        Self { service, legacy: None, settings: Box::new(NoSettings) }
    }

    /// `legacy`: the login item an earlier build registered, to withdraw.
    pub fn with_legacy(mut self, legacy: Box<dyn LoginService>) -> Self {
        self.legacy = Some(legacy);
        self
    }

    /// How the Login Items pane opens ([`LoginItem::open_settings`]).
    pub fn with_settings(mut self, settings: Box<dyn OpenLoginItems>) -> Self {
        self.settings = settings;
        self
    }

    /// The service for this process: the bundle's login agent when it
    /// runs from a bundle (macOS), else a LaunchAgent for the binary.
    /// `None` when neither applies (no executable path, no home directory,
    /// not macOS).
    pub fn for_current_exe() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        Self::for_exe(&exe, std::env::var_os("HOME").map(PathBuf::from).as_deref())
    }

    /// As [`SystemLoginItem::for_current_exe`] for `exe` and `home`. Only
    /// builds the services; nothing is registered or read here.
    pub fn for_exe(exe: &Path, home: Option<&Path>) -> Option<Self> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        #[cfg(target_os = "macos")]
        if bundle_of(exe).is_some() {
            return Some(
                Self::with(Box::new(BundledAgent))
                    .with_legacy(Box::new(LegacyMainApp))
                    .with_settings(Box::new(SettingsOpener)),
            );
        }
        let agents = home?.join("Library/LaunchAgents");
        let item = Self::with(Box::new(LaunchAgentFile::new(&agents, AGENT_LABEL, exe)));
        #[cfg(target_os = "macos")]
        let item = item.with_settings(Box::new(SettingsOpener));
        Some(item)
    }

    /// A login item that cannot be turned on (no executable path, no home
    /// directory, not macOS).
    pub fn unavailable() -> Self {
        Self::with(Box::new(Unavailable))
    }

    pub fn status(&self) -> LoginStatus {
        self.service.status()
    }

    /// Moves an earlier build's login item (the bundle itself, which opens
    /// the window at login) to this app's item: when it is there, this
    /// app's item is registered and the old one withdrawn, so the user's
    /// choice stays. Run once at start, by the instance that keeps running
    /// (a registered agent may start a `--background` copy right away,
    /// which the single-instance guard ends). `Ok(true)`: an old item was
    /// moved.
    pub fn migrate(&mut self) -> Result<bool, String> {
        let Some(legacy) = &self.legacy else {
            return Ok(false);
        };
        if !registered(legacy.status()) {
            return Ok(false);
        }
        // The new item first: when it fails, the old one keeps starting
        // the app at login.
        self.register()?;
        legacy.unregister()?;
        Ok(true)
    }

    /// Registers this app's item unless it is already there. A refused
    /// registration that leaves the item waiting for approval is not an
    /// error here: the status says so.
    fn register(&self) -> Result<(), String> {
        if registered(self.service.status()) {
            return Ok(());
        }
        match self.service.register() {
            Ok(()) => Ok(()),
            Err(_) if self.service.status() == LoginStatus::RequiresApproval => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Withdraws an earlier build's item, if one is there.
    fn withdraw_legacy(&self) -> Result<(), String> {
        match &self.legacy {
            Some(legacy) if registered(legacy.status()) => legacy.unregister(),
            _ => Ok(()),
        }
    }
}

/// Registered with the system, allowed or not.
fn registered(status: LoginStatus) -> bool {
    matches!(status, LoginStatus::Enabled | LoginStatus::RequiresApproval)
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
    /// On while the item is registered, including while macOS waits for
    /// the user to allow it ([`LoginItem::needs_approval`] says so).
    fn is_enabled(&self) -> Option<bool> {
        Some(registered(self.service.status()))
    }

    fn needs_approval(&self) -> bool {
        self.service.status() == LoginStatus::RequiresApproval
    }

    fn open_settings(&self) -> Result<(), String> {
        self.settings.open()
    }

    fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
        if enabled {
            self.register()?;
            self.withdraw_legacy()?;
            match self.service.status() {
                LoginStatus::Enabled => Ok(()),
                LoginStatus::RequiresApproval => Err(NEEDS_APPROVAL.into()),
                LoginStatus::NotFound => {
                    Err("launch at login: macOS cannot find the login agent in this app; reinstall Audio Suite.".into())
                }
                LoginStatus::NotRegistered => Err("launch at login: the login item did not register.".into()),
            }
        } else {
            self.withdraw_legacy()?;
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
        name: &'static str,
        status: Arc<Mutex<LoginStatus>>,
        /// What a registration turns the status into.
        after_register: LoginStatus,
        /// The registration reports this error (after changing the status).
        register_error: Option<&'static str>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        fn new(status: LoginStatus, after_register: LoginStatus) -> Self {
            Self { name: "", status: Arc::new(Mutex::new(status)), after_register, register_error: None, calls: Arc::default() }
        }
        /// Another service writing to the same call log, its calls prefixed
        /// with `name`.
        fn beside(&self, name: &'static str, status: LoginStatus) -> Self {
            Self { name, calls: self.calls.clone(), ..Fake::new(status, LoginStatus::Enabled) }
        }
        fn failing(mut self, error: &'static str) -> Self {
            self.register_error = Some(error);
            self
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn log(&self, call: &str) {
            self.calls.lock().unwrap().push(format!("{}{call}", self.name));
        }
    }

    impl LoginService for Fake {
        fn register(&self) -> Result<(), String> {
            self.log("register");
            *self.status.lock().unwrap() = self.after_register;
            self.register_error.map_or(Ok(()), |e| Err(e.into()))
        }
        fn unregister(&self) -> Result<(), String> {
            self.log("unregister");
            *self.status.lock().unwrap() = LoginStatus::NotRegistered;
            Ok(())
        }
        fn status(&self) -> LoginStatus {
            *self.status.lock().unwrap()
        }
    }

    /// Counts how often the Login Items pane was asked for.
    #[derive(Clone, Default)]
    struct FakeOpener(Arc<Mutex<usize>>);

    impl OpenLoginItems for FakeOpener {
        fn open(&self) -> Result<(), String> {
            *self.0.lock().unwrap() += 1;
            Ok(())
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
    fn a_pending_item_shows_as_on_and_waiting() {
        let fake = Fake::new(LoginStatus::NotRegistered, LoginStatus::RequiresApproval);
        let mut item = SystemLoginItem::with(Box::new(fake.clone()));
        assert_eq!((item.is_enabled(), item.needs_approval()), (Some(false), false));
        assert!(item.set_enabled(true).is_err());
        assert_eq!((item.is_enabled(), item.needs_approval()), (Some(true), true), "registered, not yet allowed");
        // Asked again while it waits: no second registration, the same note.
        assert_eq!(item.set_enabled(true).unwrap_err(), NEEDS_APPROVAL);
        assert_eq!(fake.calls(), ["register"]);
        // Allowed in System Settings.
        *fake.status.lock().unwrap() = LoginStatus::Enabled;
        assert_eq!((item.is_enabled(), item.needs_approval()), (Some(true), false));
    }

    #[test]
    fn a_registration_refused_for_approval_is_the_approval_note() {
        // macOS may refuse the call itself and leave the item waiting.
        let fake = Fake::new(LoginStatus::NotRegistered, LoginStatus::RequiresApproval).failing("Operation not permitted");
        let mut item = SystemLoginItem::with(Box::new(fake));
        assert_eq!(item.set_enabled(true).unwrap_err(), NEEDS_APPROVAL);
        // Any other refusal is passed on as it is.
        let fake = Fake::new(LoginStatus::NotRegistered, LoginStatus::NotRegistered).failing("launch at login: denied");
        let mut item = SystemLoginItem::with(Box::new(fake));
        assert_eq!(item.set_enabled(true).unwrap_err(), "launch at login: denied");
    }

    #[test]
    fn an_old_main_app_item_moves_to_the_agent() {
        for old in [LoginStatus::Enabled, LoginStatus::RequiresApproval] {
            let agent = Fake::new(LoginStatus::NotRegistered, LoginStatus::Enabled);
            let legacy = agent.beside("legacy ", old);
            let mut item = SystemLoginItem::with(Box::new(agent.clone())).with_legacy(Box::new(legacy.clone()));
            assert_eq!(item.migrate(), Ok(true));
            assert_eq!(agent.calls(), ["register", "legacy unregister"], "the new item first, then the old one goes");
            assert_eq!((agent.status(), legacy.status()), (LoginStatus::Enabled, LoginStatus::NotRegistered));
            assert_eq!(item.migrate(), Ok(false), "once");
        }
        // Nothing registered before: nothing is turned on.
        let agent = Fake::new(LoginStatus::NotRegistered, LoginStatus::Enabled);
        let legacy = agent.beside("legacy ", LoginStatus::NotRegistered);
        let mut item = SystemLoginItem::with(Box::new(agent.clone())).with_legacy(Box::new(legacy));
        assert_eq!(item.migrate(), Ok(false));
        assert!(agent.calls().is_empty());
        // No legacy item (a development build's LaunchAgent).
        assert_eq!(SystemLoginItem::with(Box::new(Fake::new(LoginStatus::Enabled, LoginStatus::Enabled))).migrate(), Ok(false));
    }

    #[test]
    fn a_failed_move_keeps_the_old_item() {
        let agent = Fake::new(LoginStatus::NotRegistered, LoginStatus::NotRegistered).failing("launch at login: no agent");
        let legacy = agent.beside("legacy ", LoginStatus::Enabled);
        let mut item = SystemLoginItem::with(Box::new(agent.clone())).with_legacy(Box::new(legacy.clone()));
        assert_eq!(item.migrate(), Err("launch at login: no agent".into()));
        assert_eq!(agent.calls(), ["register"]);
        assert_eq!(legacy.status(), LoginStatus::Enabled, "still starts the app at login");
    }

    #[test]
    fn switching_either_way_withdraws_an_old_item() {
        let agent = Fake::new(LoginStatus::NotRegistered, LoginStatus::Enabled);
        let legacy = agent.beside("legacy ", LoginStatus::Enabled);
        let mut item = SystemLoginItem::with(Box::new(agent.clone())).with_legacy(Box::new(legacy.clone()));
        item.set_enabled(true).unwrap();
        assert_eq!(agent.calls(), ["register", "legacy unregister"]);
        *legacy.status.lock().unwrap() = LoginStatus::Enabled;
        item.set_enabled(false).unwrap();
        assert_eq!(agent.calls(), ["register", "legacy unregister", "legacy unregister", "unregister"]);
        assert_eq!((agent.status(), legacy.status()), (LoginStatus::NotRegistered, LoginStatus::NotRegistered));
    }

    #[test]
    fn the_login_items_pane_opens_through_the_opener() {
        let opener = FakeOpener::default();
        let fake = Fake::new(LoginStatus::RequiresApproval, LoginStatus::RequiresApproval);
        let item = SystemLoginItem::with(Box::new(fake)).with_settings(Box::new(opener.clone()));
        item.open_settings().unwrap();
        assert_eq!(*opener.0.lock().unwrap(), 1);
        assert!(SystemLoginItem::unavailable().open_settings().is_err(), "nothing to open");
    }

    #[test]
    fn the_bundled_agent_starts_the_app_in_the_background() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../desktop-gpui/bundle").join(LOGIN_AGENT_PLIST);
        let agent: plist::Dictionary = plist::from_file(&path).expect("the bundle's login agent");
        let text = |key: &str| agent.get(key).and_then(plist::Value::as_string).map(str::to_owned);
        assert_eq!(text("BundleProgram").as_deref(), Some("Contents/MacOS/suite-desktop-gpui"));
        assert_eq!(text("Label").as_deref(), Some(LOGIN_AGENT_PLIST.trim_end_matches(".plist")));
        let args: Vec<_> = agent["ProgramArguments"].as_array().unwrap().iter().filter_map(plist::Value::as_string).collect();
        assert_eq!(args, ["suite-desktop-gpui", "--background"]);
        assert_eq!(agent.get("RunAtLoad").and_then(plist::Value::as_boolean), Some(true));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_bundle_gets_its_login_agent_without_asking_the_system() {
        // Only built: no status read, nothing registered.
        let exe = Path::new("/Applications/Audio Suite.app/Contents/MacOS/suite-desktop-gpui");
        let item = SystemLoginItem::for_exe(exe, None).expect("a bundle needs no home directory");
        assert!(item.legacy.is_some(), "an earlier build's item is looked for");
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
