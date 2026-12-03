//! The Mac Audio Bridge HAL driver (`MacAudioBridge.driver`): the virtual
//! output "iPhone (Mac Audio Bridge)" the sender captures, plus the
//! "iPhone Mic (Mac Audio Bridge)" input.
//!
//! The release app carries the built driver in `Contents/Resources`
//! (`scripts/release-macos-tray.sh`). This module compares it with the one
//! installed in `/Library/Audio/Plug-Ins/HAL` ([`decide`]) and installs,
//! updates or removes it with the standard macOS administrator prompt
//! (`osascript ... with administrator privileges`), gives the installed
//! bundle to root:wheel (not writable by the user), then reloads
//! `coreaudiod`. Nothing here runs on its own: the window asks for
//! [`DriverManager::status`] and the user starts an install or a removal.
//! A newer installed driver is never downgraded.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

/// The driver bundle's file name, in the app and in the HAL directory.
pub const BUNDLE_NAME: &str = "MacAudioBridge.driver";
/// Where Core Audio loads HAL plug-ins from.
pub const HAL_DIR: &str = "/Library/Audio/Plug-Ins/HAL";
/// Overrides the bundled driver (a development build has none).
pub const BUNDLE_ENV: &str = "AUDIO_SUITE_DRIVER_BUNDLE";
/// Restarts `coreaudiod`, which loads the new driver as it comes back
/// (`launchctl kickstart` of the daemon is blocked by SIP). It is not
/// running only in odd cases, which must not fail the install.
pub const RELOAD_COREAUDIO: &str = "/usr/bin/killall coreaudiod || true";
/// Owner of the installed bundle. `ditto` run as root keeps the source's
/// owner (the user who unpacked the app), which would leave code that
/// coreaudiod loads writable by that user.
pub const DRIVER_OWNER: &str = "root:wheel";

/// A driver's `CFBundleShortVersionString` and `CFBundleVersion`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverVersion {
    pub short: String,
    pub build: String,
}

impl DriverVersion {
    pub fn new(short: &str, build: &str) -> Self {
        Self { short: short.to_string(), build: build.to_string() }
    }

    /// "0.7.0 (7)".
    pub fn label(&self) -> String {
        format!("{} ({})", self.short, self.build)
    }

    /// Dotted numbers with trailing zeros dropped ("0.7" == "0.7.0");
    /// `None` when a part is not a number.
    fn numbers(text: &str) -> Option<Vec<u64>> {
        let mut parts = text
            .trim()
            .split('.')
            .map(|part| part.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()?;
        while parts.last() == Some(&0) {
            parts.pop();
        }
        Some(parts)
    }

    /// Orders two versions by the short version, then the build number;
    /// `None` when either does not parse.
    pub fn compare(&self, other: &Self) -> Option<Ordering> {
        let mine = (Self::numbers(&self.short)?, Self::numbers(&self.build)?);
        let theirs = (Self::numbers(&other.short)?, Self::numbers(&other.build)?);
        Some(mine.cmp(&theirs))
    }

    /// Reads `Contents/Info.plist` of a driver bundle (XML or binary).
    pub fn read(bundle: &Path) -> Option<Self> {
        let value = plist::Value::from_file(bundle.join("Contents/Info.plist")).ok()?;
        let dict = value.as_dictionary()?;
        let field = |key: &str| dict.get(key).and_then(plist::Value::as_string).map(str::to_string);
        Some(Self { short: field("CFBundleShortVersionString")?, build: field("CFBundleVersion")? })
    }
}

/// What is in the HAL directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installed {
    Absent,
    /// Installed; `None`: its version cannot be read.
    Present(Option<DriverVersion>),
}

impl Installed {
    pub fn read(hal_dir: &Path) -> Self {
        let bundle = hal_dir.join(BUNDLE_NAME);
        if bundle.exists() {
            Self::Present(DriverVersion::read(&bundle))
        } else {
            Self::Absent
        }
    }
}

/// The installed driver against the one this app carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DriverState {
    /// Not macOS: there is no driver.
    Unsupported,
    /// This build carries no driver (a development build): nothing to
    /// install from, only the installed one is reported.
    NotBundled,
    /// Not installed: the sender has no "iPhone (Mac Audio Bridge)" output.
    Missing,
    /// Installed, but older than the bundled one (or of an unreadable
    /// version).
    Outdated,
    /// Installed, the bundled version or newer.
    Current,
}

/// The decision, without any file system access.
pub fn decide(installed: &Installed, bundled: Option<&DriverVersion>) -> DriverState {
    let Some(bundled) = bundled else {
        return DriverState::NotBundled;
    };
    match installed {
        Installed::Absent => DriverState::Missing,
        // A driver of unknown version is replaced by a known one.
        Installed::Present(None) => DriverState::Outdated,
        // The very same version strings: current, even if they do not parse.
        Installed::Present(Some(version)) if version == bundled => DriverState::Current,
        Installed::Present(Some(version)) => match version.compare(bundled) {
            Some(Ordering::Less) | None => DriverState::Outdated,
            // Never downgrade a newer driver.
            Some(Ordering::Equal | Ordering::Greater) => DriverState::Current,
        },
    }
}

/// What the window shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverView {
    pub state: DriverState,
    /// The installed version ("unknown" when unreadable).
    pub installed: Option<String>,
    /// The version this app carries.
    pub bundled: Option<String>,
    /// Install (missing) or update (outdated) is possible.
    pub can_install: bool,
    /// An installed driver can be removed.
    pub can_remove: bool,
}

/// How an action that needs the administrator prompt ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminError {
    /// The user closed the prompt.
    Cancelled,
    Failed(String),
}

/// Runs a shell script as root after the administrator prompt.
pub trait AdminRunner {
    fn run(&self, script: &str, prompt: &str) -> Result<(), AdminError>;
}

/// `osascript -e 'do shell script "..." with administrator privileges'`:
/// the standard macOS password (or Touch ID) prompt.
pub struct Osascript;

impl AdminRunner for Osascript {
    fn run(&self, script: &str, prompt: &str) -> Result<(), AdminError> {
        let output = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(osascript_source(script, prompt))
            .output()
            .map_err(|error| AdminError::Failed(format!("osascript: {error}")))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(osascript_error(&String::from_utf8_lossy(&output.stderr)))
        }
    }
}

/// The AppleScript for [`Osascript`].
pub fn osascript_source(script: &str, prompt: &str) -> String {
    format!(
        "do shell script {} with administrator privileges with prompt {}",
        applescript_string(script),
        applescript_string(prompt)
    )
}

/// Maps osascript's stderr: error -128 is the user's Cancel.
pub fn osascript_error(stderr: &str) -> AdminError {
    if stderr.contains("(-128)") {
        AdminError::Cancelled
    } else {
        let message = stderr.trim();
        // "0:123: execution error: <message> (<code>)" -> "<message> (<code>)".
        let message = message.split_once("execution error: ").map_or(message, |(_, rest)| rest);
        AdminError::Failed(if message.is_empty() { "the administrator action failed".into() } else { message.into() })
    }
}

/// A double-quoted AppleScript string literal.
pub fn applescript_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A single-quoted POSIX shell word.
pub fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// A path for a script: UTF-8, absolute, one line.
fn script_path(path: &Path) -> Result<String, String> {
    let text = path.to_str().ok_or_else(|| format!("unusable path: {}", path.display()))?;
    if !path.is_absolute() || text.contains(['\n', '\r', '\0']) {
        return Err(format!("unusable path: {}", path.display()));
    }
    Ok(sh_quote(text))
}

/// Where an install stages the new bundle: in the HAL directory (same
/// volume, so the final `mv` is a rename), hidden and without the `.driver`
/// extension, so Core Audio never loads a half-copied bundle.
pub const STAGING_NAME: &str = ".MacAudioBridge.driver-installing";

/// Copies `source` next to the installed driver, hands the copy to `owner`
/// (only the owner can write it), and only then swaps it in and reloads
/// Core Audio. A failed copy (disk full, the app volume gone) stops the
/// script with the old driver still in place.
pub fn install_script(source: &Path, hal_dir: &Path, owner: &str, reload: &str) -> Result<String, String> {
    if owner.is_empty() || !owner.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-')) {
        return Err(format!("unusable owner: {owner}"));
    }
    let source = script_path(source)?;
    let dir = script_path(hal_dir)?;
    let target = script_path(&hal_dir.join(BUNDLE_NAME))?;
    let staging = script_path(&hal_dir.join(STAGING_NAME))?;
    Ok(format!(
        "set -e; /bin/mkdir -p {dir}; /bin/rm -rf {staging}; /usr/bin/ditto {source} {staging}; \
         /usr/sbin/chown -R {owner} {staging}; /bin/chmod -R go-w {staging}; \
         /usr/bin/xattr -dr com.apple.quarantine {staging} 2>/dev/null || true; \
         /bin/rm -rf {target}; /bin/mv {staging} {target}; {reload}"
    ))
}

/// Removes the installed driver, then reloads Core Audio.
pub fn remove_script(hal_dir: &Path, reload: &str) -> Result<String, String> {
    let target = script_path(&hal_dir.join(BUNDLE_NAME))?;
    Ok(format!("set -e; /bin/rm -rf {target}; {reload}"))
}

/// The bundled driver for an executable in `exe_dir`: `Contents/MacOS` ->
/// `Contents/Resources/MacAudioBridge.driver`, if it is a complete bundle.
pub fn bundled_in(exe_dir: &Path) -> Option<PathBuf> {
    let bundle = exe_dir.join("../Resources").join(BUNDLE_NAME);
    complete_bundle(&bundle).then_some(bundle)
}

fn complete_bundle(bundle: &Path) -> bool {
    bundle.join("Contents/Info.plist").is_file() && bundle.join("Contents/MacOS/MacAudioBridge").is_file()
}

/// The driver this app carries: [`BUNDLE_ENV`], else next to the executable.
pub fn find_bundled() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(BUNDLE_ENV).map(PathBuf::from) {
        return complete_bundle(&path).then_some(path);
    }
    let exe = std::env::current_exe().ok()?;
    bundled_in(exe.parent()?)
}

const INSTALL_PROMPT: &str = "Audio Suite wants to install its audio driver (Mac Audio Bridge). \
Sound on this Mac stops for a few seconds while Core Audio restarts.";
const REMOVE_PROMPT: &str = "Audio Suite wants to remove its audio driver (Mac Audio Bridge). \
Sound on this Mac stops for a few seconds while Core Audio restarts.";

/// The driver's state and the two actions.
pub struct DriverManager<R> {
    pub hal_dir: PathBuf,
    /// The driver bundle this app carries.
    pub bundled: Option<PathBuf>,
    /// The Core Audio reload appended to both scripts.
    pub reload: String,
    /// `user:group` the installed bundle is given ([`DRIVER_OWNER`]).
    pub owner: String,
    pub runner: R,
    /// False off macOS: everything reports [`DriverState::Unsupported`].
    pub supported: bool,
}

impl DriverManager<Osascript> {
    /// The real one: `/Library/Audio/Plug-Ins/HAL`, the bundled driver,
    /// the administrator prompt.
    pub fn system() -> Self {
        Self {
            hal_dir: PathBuf::from(HAL_DIR),
            bundled: find_bundled(),
            reload: RELOAD_COREAUDIO.to_string(),
            owner: DRIVER_OWNER.to_string(),
            runner: Osascript,
            supported: cfg!(target_os = "macos"),
        }
    }
}

impl<R: AdminRunner> DriverManager<R> {
    fn bundled_version(&self) -> Option<DriverVersion> {
        self.bundled.as_deref().and_then(DriverVersion::read)
    }

    pub fn status(&self) -> DriverView {
        if !self.supported {
            return DriverView {
                state: DriverState::Unsupported,
                installed: None,
                bundled: None,
                can_install: false,
                can_remove: false,
            };
        }
        let installed = Installed::read(&self.hal_dir);
        let bundled = self.bundled_version();
        let state = decide(&installed, bundled.as_ref());
        DriverView {
            state,
            installed: match &installed {
                Installed::Absent => None,
                Installed::Present(version) => {
                    Some(version.as_ref().map_or_else(|| "unknown".to_string(), DriverVersion::label))
                }
            },
            bundled: bundled.as_ref().map(DriverVersion::label),
            can_install: matches!(state, DriverState::Missing | DriverState::Outdated),
            can_remove: installed != Installed::Absent,
        }
    }

    /// Installs or updates the driver. A current driver is left alone; a
    /// cancelled prompt changes nothing and is not an error.
    pub fn install(&self) -> Result<DriverView, String> {
        let before = self.status();
        if !before.can_install {
            return match before.state {
                DriverState::Current => Ok(before),
                DriverState::Unsupported => Err("The audio driver exists only on macOS.".into()),
                _ => Err("This build of Audio Suite carries no audio driver.".into()),
            };
        }
        let source = self.bundled.as_deref().ok_or("This build of Audio Suite carries no audio driver.")?;
        let script = install_script(source, &self.hal_dir, &self.owner, &self.reload)?;
        match self.runner.run(&script, INSTALL_PROMPT) {
            Ok(()) | Err(AdminError::Cancelled) => {}
            Err(AdminError::Failed(message)) => return Err(format!("Could not install the audio driver: {message}")),
        }
        Ok(self.status())
    }

    /// Removes the installed driver; a cancelled prompt changes nothing.
    pub fn remove(&self) -> Result<DriverView, String> {
        let before = self.status();
        if !before.can_remove {
            return Ok(before);
        }
        let script = remove_script(&self.hal_dir, &self.reload)?;
        match self.runner.run(&script, REMOVE_PROMPT) {
            Ok(()) | Err(AdminError::Cancelled) => {}
            Err(AdminError::Failed(message)) => return Err(format!("Could not remove the audio driver: {message}")),
        }
        Ok(self.status())
    }
}

// The scripts use POSIX paths, which are not absolute on Windows; the
// driver exists only on macOS anyway.
#[cfg(all(test, unix))]
mod tests;
