use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use super::*;

fn version(short: &str, build: &str) -> DriverVersion {
    DriverVersion::new(short, build)
}

/// A scratch directory under the target dir's temp, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("suite-driver-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Writes a minimal driver bundle (XML Info.plist + an executable file).
fn make_bundle(path: &Path, short: &str, build: &str) {
    fs::create_dir_all(path.join("Contents/MacOS")).unwrap();
    fs::write(path.join("Contents/MacOS/MacAudioBridge"), b"driver").unwrap();
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
         <key>CFBundleShortVersionString</key><string>{short}</string>\
         <key>CFBundleVersion</key><string>{build}</string></dict></plist>\n"
    );
    fs::write(path.join("Contents/Info.plist"), plist).unwrap();
}

// MARK: - The decision: missing / outdated / current

#[test]
fn a_missing_driver_is_installed() {
    assert_eq!(decide(&Installed::Absent, Some(&version("0.7.0", "7"))), DriverState::Missing);
}

#[test]
fn an_older_driver_is_outdated() {
    let bundled = version("0.7.0", "7");
    assert_eq!(decide(&Installed::Present(Some(version("0.5.0", "5"))), Some(&bundled)), DriverState::Outdated);
    // Same short version, lower build.
    assert_eq!(decide(&Installed::Present(Some(version("0.7.0", "6"))), Some(&bundled)), DriverState::Outdated);
    // Numbers, not text: 0.10 is newer than 0.9.
    assert_eq!(
        decide(&Installed::Present(Some(version("0.9.0", "9"))), Some(&version("0.10.0", "10"))),
        DriverState::Outdated
    );
}

#[test]
fn a_driver_of_unknown_version_is_outdated() {
    let bundled = version("0.7.0", "7");
    assert_eq!(decide(&Installed::Present(None), Some(&bundled)), DriverState::Outdated);
    assert_eq!(decide(&Installed::Present(Some(version("dev", "7"))), Some(&bundled)), DriverState::Outdated);
    // An unparsable bundled version still counts as current once installed.
    let odd = version("0.7.0-beta", "7");
    assert_eq!(decide(&Installed::Present(Some(odd.clone())), Some(&odd)), DriverState::Current);
    assert_eq!(decide(&Installed::Present(Some(version("0.7.0", "7"))), Some(&odd)), DriverState::Outdated);
}

#[test]
fn the_same_or_a_newer_driver_is_current_and_never_downgraded() {
    let bundled = version("0.7.0", "7");
    assert_eq!(decide(&Installed::Present(Some(version("0.7.0", "7"))), Some(&bundled)), DriverState::Current);
    // Trailing zeros do not matter.
    assert_eq!(decide(&Installed::Present(Some(version("0.7", "7.0"))), Some(&bundled)), DriverState::Current);
    assert_eq!(decide(&Installed::Present(Some(version("0.8.0", "1"))), Some(&bundled)), DriverState::Current);
    assert_eq!(decide(&Installed::Present(Some(version("0.7.0", "8"))), Some(&bundled)), DriverState::Current);
}

#[test]
fn without_a_bundled_driver_nothing_is_offered() {
    for installed in [Installed::Absent, Installed::Present(None), Installed::Present(Some(version("0.5.0", "5")))] {
        assert_eq!(decide(&installed, None), DriverState::NotBundled);
    }
}

// MARK: - Reading bundles

#[test]
fn versions_are_read_from_the_bundle_plist() {
    let scratch = Scratch::new("read");
    let bundle = scratch.0.join(BUNDLE_NAME);
    assert_eq!(DriverVersion::read(&bundle), None);
    make_bundle(&bundle, "0.7.0", "7");
    assert_eq!(DriverVersion::read(&bundle), Some(version("0.7.0", "7")));
    assert_eq!(version("0.7.0", "7").label(), "0.7.0 (7)");
    assert_eq!(Installed::read(&scratch.0), Installed::Present(Some(version("0.7.0", "7"))));
    fs::write(bundle.join("Contents/Info.plist"), b"not a plist").unwrap();
    assert_eq!(Installed::read(&scratch.0), Installed::Present(None));
    assert_eq!(Installed::read(&scratch.0.join("nowhere")), Installed::Absent);
}

#[test]
fn the_bundled_driver_is_found_in_the_app_resources() {
    let scratch = Scratch::new("bundled");
    let macos = scratch.0.join("Audio Suite.app/Contents/MacOS");
    fs::create_dir_all(&macos).unwrap();
    assert_eq!(bundled_in(&macos), None);
    let resources = scratch.0.join("Audio Suite.app/Contents/Resources").join(BUNDLE_NAME);
    fs::create_dir_all(resources.join("Contents")).unwrap();
    fs::write(resources.join("Contents/Info.plist"), b"x").unwrap();
    // Incomplete: no executable.
    assert_eq!(bundled_in(&macos), None);
    make_bundle(&resources, "0.7.0", "7");
    assert_eq!(bundled_in(&macos), Some(macos.join("../Resources").join(BUNDLE_NAME)));
}

// MARK: - Scripts and the prompt

#[test]
fn script_paths_are_quoted_for_the_shell_and_applescript() {
    assert_eq!(sh_quote("/a b/it's"), r"'/a b/it'\''s'");
    assert_eq!(applescript_string(r#"say "hi" \ bye"#), r#""say \"hi\" \\ bye""#);
    let script = install_script(
        Path::new("/Applications/Audio Suite.app/Contents/Resources/MacAudioBridge.driver"),
        Path::new(HAL_DIR),
        DRIVER_OWNER,
        RELOAD_COREAUDIO,
    )
    .unwrap();
    assert_eq!(
        script,
        "set -e; /bin/mkdir -p '/Library/Audio/Plug-Ins/HAL'; \
         /bin/rm -rf '/Library/Audio/Plug-Ins/HAL/.MacAudioBridge.driver-installing'; \
         /usr/bin/ditto '/Applications/Audio Suite.app/Contents/Resources/MacAudioBridge.driver' \
         '/Library/Audio/Plug-Ins/HAL/.MacAudioBridge.driver-installing'; \
         /usr/sbin/chown -R root:wheel '/Library/Audio/Plug-Ins/HAL/.MacAudioBridge.driver-installing'; \
         /bin/chmod -R go-w '/Library/Audio/Plug-Ins/HAL/.MacAudioBridge.driver-installing'; \
         /usr/bin/xattr -dr com.apple.quarantine '/Library/Audio/Plug-Ins/HAL/.MacAudioBridge.driver-installing' 2>/dev/null || true; \
         /bin/rm -rf '/Library/Audio/Plug-Ins/HAL/MacAudioBridge.driver'; \
         /bin/mv '/Library/Audio/Plug-Ins/HAL/.MacAudioBridge.driver-installing' '/Library/Audio/Plug-Ins/HAL/MacAudioBridge.driver'; \
         /usr/bin/killall coreaudiod || true"
    );
    assert_eq!(
        remove_script(Path::new(HAL_DIR), RELOAD_COREAUDIO).unwrap(),
        "set -e; /bin/rm -rf '/Library/Audio/Plug-Ins/HAL/MacAudioBridge.driver'; /usr/bin/killall coreaudiod || true"
    );
    assert_eq!(
        osascript_source("echo \"x\"", "Why"),
        r#"do shell script "echo \"x\"" with administrator privileges with prompt "Why""#
    );
}

#[test]
fn relative_or_multi_line_paths_are_refused() {
    assert!(install_script(Path::new("relative.driver"), Path::new(HAL_DIR), DRIVER_OWNER, "true").is_err());
    assert!(install_script(Path::new("/tmp/a\nrm -rf /"), Path::new(HAL_DIR), DRIVER_OWNER, "true").is_err());
    let source = Path::new("/Applications/Audio Suite.app/Contents/Resources/MacAudioBridge.driver");
    for owner in ["", "root; rm -rf /", "root:wheel $(x)"] {
        assert!(install_script(source, Path::new(HAL_DIR), owner, "true").is_err(), "{owner:?}");
    }
    assert!(remove_script(Path::new("HAL"), "true").is_err());
}

#[test]
fn a_cancelled_prompt_is_told_apart_from_a_failure() {
    assert_eq!(osascript_error("0:120: execution error: User canceled. (-128)\n"), AdminError::Cancelled);
    assert_eq!(
        osascript_error("0:120: execution error: ditto: No space left on device (1)\n"),
        AdminError::Failed("ditto: No space left on device (1)".into())
    );
    assert_eq!(osascript_error(""), AdminError::Failed("the administrator action failed".into()));
}

// MARK: - The manager, with a fake prompt

/// Records each run and answers as told; `execute` runs the script for
/// real with `/bin/sh` (as the user, on scratch directories, with a no-op
/// reload), so the real script is what moves the files.
struct FakeRunner {
    answer: Result<(), AdminError>,
    execute: bool,
    runs: RefCell<Vec<(String, String)>>,
}

impl FakeRunner {
    fn new(answer: Result<(), AdminError>, execute: bool) -> Self {
        Self { answer, execute, runs: RefCell::new(Vec::new()) }
    }
}

impl AdminRunner for FakeRunner {
    fn run(&self, script: &str, prompt: &str) -> Result<(), AdminError> {
        self.runs.borrow_mut().push((script.to_string(), prompt.to_string()));
        if self.answer.is_ok() && self.execute {
            let output = std::process::Command::new("/bin/sh").arg("-c").arg(script).output().unwrap();
            if !output.status.success() {
                return Err(AdminError::Failed(String::from_utf8_lossy(&output.stderr).trim().to_string()));
            }
        }
        self.answer.clone()
    }
}

fn current_owner() -> String {
    let id = |flag: &str| {
        let out = std::process::Command::new("/usr/bin/id").arg(flag).output().unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    format!("{}:{}", id("-u"), id("-g"))
}

fn manager(scratch: &Scratch, bundled: Option<(&str, &str)>, runner: FakeRunner) -> DriverManager<FakeRunner> {
    let hal_dir = scratch.0.join("HAL");
    let source = scratch.0.join("app/Contents/Resources").join(BUNDLE_NAME);
    if let Some((short, build)) = bundled {
        make_bundle(&source, short, build);
    }
    DriverManager {
        hal_dir,
        bundled: bundled.map(|_| source),
        reload: "true".into(),
        // The real chown, to the user running the tests (allowed unprivileged).
        owner: current_owner(),
        runner,
        supported: true,
    }
}

#[test]
fn the_status_names_both_versions_and_the_possible_actions() {
    let scratch = Scratch::new("status");
    let m = manager(&scratch, Some(("0.7.0", "7")), FakeRunner::new(Ok(()), false));
    assert_eq!(
        m.status(),
        DriverView {
            state: DriverState::Missing,
            installed: None,
            bundled: Some("0.7.0 (7)".into()),
            can_install: true,
            can_remove: false,
        }
    );
    make_bundle(&m.hal_dir.join(BUNDLE_NAME), "0.5.0", "5");
    let view = m.status();
    assert_eq!((view.state, view.installed.as_deref()), (DriverState::Outdated, Some("0.5.0 (5)")));
    assert!(view.can_install && view.can_remove);
    make_bundle(&m.hal_dir.join(BUNDLE_NAME), "0.7.0", "7");
    let view = m.status();
    assert_eq!(view.state, DriverState::Current);
    assert!(!view.can_install && view.can_remove);
}

#[test]
fn off_macos_nothing_is_reported_or_run() {
    let scratch = Scratch::new("unsupported");
    let mut m = manager(&scratch, Some(("0.7.0", "7")), FakeRunner::new(Ok(()), false));
    m.supported = false;
    assert_eq!(m.status().state, DriverState::Unsupported);
    assert!(m.install().is_err());
    assert!(m.runner.runs.borrow().is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn install_copies_the_bundled_driver_and_updates_an_old_one() {
    let scratch = Scratch::new("install");
    let m = manager(&scratch, Some(("0.7.0", "7")), FakeRunner::new(Ok(()), true));
    let view = m.install().unwrap();
    assert_eq!(view.state, DriverState::Current);
    assert_eq!(view.installed.as_deref(), Some("0.7.0 (7)"));
    // An update replaces the whole bundle: a stale file does not survive.
    make_bundle(&m.hal_dir.join(BUNDLE_NAME), "0.5.0", "5");
    fs::write(m.hal_dir.join(BUNDLE_NAME).join("Contents/stale"), b"old").unwrap();
    assert_eq!(m.status().state, DriverState::Outdated);
    assert_eq!(m.install().unwrap().state, DriverState::Current);
    assert!(!m.hal_dir.join(BUNDLE_NAME).join("Contents/stale").exists());
    // chmod go-w: nobody but the owner can write the installed code.
    use std::os::unix::fs::PermissionsExt;
    let binary = m.hal_dir.join(BUNDLE_NAME).join("Contents/MacOS/MacAudioBridge");
    fs::set_permissions(m.bundled.as_ref().unwrap().join("Contents/MacOS/MacAudioBridge"), fs::Permissions::from_mode(0o777)).unwrap();
    make_bundle(&m.hal_dir.join(BUNDLE_NAME), "0.5.0", "5");
    m.install().unwrap();
    assert_eq!(fs::metadata(&binary).unwrap().permissions().mode() & 0o022, 0);
    let runs = m.runner.runs.borrow();
    assert_eq!(runs.len(), 3);
    assert!(runs[0].1.contains("install its audio driver"), "{}", runs[0].1);
}

#[cfg(target_os = "macos")]
#[test]
fn remove_deletes_the_installed_driver() {
    let scratch = Scratch::new("remove");
    let m = manager(&scratch, Some(("0.7.0", "7")), FakeRunner::new(Ok(()), true));
    // Nothing installed: no prompt.
    assert_eq!(m.remove().unwrap().state, DriverState::Missing);
    assert!(m.runner.runs.borrow().is_empty());
    make_bundle(&m.hal_dir.join(BUNDLE_NAME), "0.7.0", "7");
    let view = m.remove().unwrap();
    assert_eq!((view.state, view.can_remove), (DriverState::Missing, false));
    assert!(!m.hal_dir.join(BUNDLE_NAME).exists());
    assert!(m.runner.runs.borrow()[0].1.contains("remove its audio driver"));
}

#[test]
fn a_current_driver_is_not_reinstalled() {
    let scratch = Scratch::new("current");
    let m = manager(&scratch, Some(("0.7.0", "7")), FakeRunner::new(Ok(()), false));
    make_bundle(&m.hal_dir.join(BUNDLE_NAME), "0.8.0", "8");
    assert_eq!(m.install().unwrap().state, DriverState::Current);
    assert!(m.runner.runs.borrow().is_empty(), "no prompt for a current driver");
}

#[test]
fn a_build_without_a_driver_offers_no_install() {
    let scratch = Scratch::new("unbundled");
    let m = manager(&scratch, None, FakeRunner::new(Ok(()), false));
    let view = m.status();
    assert_eq!((view.state, view.can_install, view.bundled), (DriverState::NotBundled, false, None));
    assert!(m.install().unwrap_err().contains("carries no audio driver"));
    assert!(m.runner.runs.borrow().is_empty());
}

#[test]
fn a_cancelled_prompt_changes_nothing_and_is_not_an_error() {
    let scratch = Scratch::new("cancel");
    let m = manager(&scratch, Some(("0.7.0", "7")), FakeRunner::new(Err(AdminError::Cancelled), false));
    assert_eq!(m.install().unwrap().state, DriverState::Missing);
    assert_eq!(m.runner.runs.borrow().len(), 1);
}

#[test]
fn a_failed_install_reports_why() {
    let scratch = Scratch::new("failed");
    let m = manager(&scratch, Some(("0.7.0", "7")), FakeRunner::new(Err(AdminError::Failed("disk full".into())), false));
    assert_eq!(m.install().unwrap_err(), "Could not install the audio driver: disk full");
    make_bundle(&m.hal_dir.join(BUNDLE_NAME), "0.7.0", "7");
    assert_eq!(m.remove().unwrap_err(), "Could not remove the audio driver: disk full");
}

#[cfg(target_os = "macos")]
#[test]
fn a_failed_copy_keeps_the_installed_driver() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new("failed-copy");
    let m = manager(&scratch, Some(("0.7.0", "7")), FakeRunner::new(Ok(()), true));
    make_bundle(&m.hal_dir.join(BUNDLE_NAME), "0.5.0", "5");
    // The copy cannot be written (as with a full disk): ditto fails.
    fs::set_permissions(&m.hal_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let result = m.install();
    fs::set_permissions(&m.hal_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let error = result.unwrap_err();
    assert!(error.starts_with("Could not install the audio driver"), "{error}");
    let view = m.status();
    assert_eq!((view.state, view.installed.as_deref()), (DriverState::Outdated, Some("0.5.0 (5)")));
    // The next install clears the half copy and succeeds.
    assert_eq!(m.install().unwrap().state, DriverState::Current);
    assert!(!m.hal_dir.join(STAGING_NAME).exists());
}
