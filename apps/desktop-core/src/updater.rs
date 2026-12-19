//! One-click updates from GitHub Releases.
//!
//! A check reads the releases of the repository, takes the newest
//! `audio-suite-v<x.y.z>` release (no drafts, no pre-releases) that carries
//! a `…-macos-<arch>.zip` with its `.sha256`, and compares its version with
//! the running one. "Update" downloads the zip and its checksum, checks
//! the checksum, unpacks the app and checks it (a valid signature by the
//! same team as the running app, the same bundle identifier, the expected
//! version), then starts a small detached shell script and quits. The
//! script waits for the app to exit, swaps the bundles in place (the old
//! one comes back if the swap fails) and opens the new version.
//!
//! Network and tools go through [`Fetch`] and [`Tools`]: `/usr/bin/curl`
//! with the system's TLS trust and `codesign`/`ditto`/`shasum` in the
//! shipped app, fakes in the tests. Nothing here adds a TLS stack.

use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;

/// Where the releases are listed.
pub const FEED: &str = "https://api.github.com/repos/jash90/audio-suite/releases";
/// The tag of a Mac app release: `audio-suite-v0.4.0`.
pub const TAG_PREFIX: &str = "audio-suite-v";
/// The app's bundle identifier; an update must carry the same one.
pub const BUNDLE_ID: &str = "dev.audiosuite.desktop";
/// How often a running app looks again.
pub const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// A version `major.minor.patch`; anything else is not a release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    pub fn parse(text: &str) -> Option<Version> {
        let mut parts = text.trim().split('.');
        let mut next = || parts.next().and_then(|p| p.parse::<u64>().ok());
        let version = Version(next()?, next()?, next()?);
        parts.next().is_none().then_some(version)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// A newer release, with what an update needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The release page ("What's new").
    pub page: String,
    pub zip_url: String,
    pub sha_url: String,
}

#[derive(Deserialize)]
struct FeedRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<FeedAsset>,
}

#[derive(Deserialize)]
struct FeedAsset {
    name: String,
    browser_download_url: String,
}

/// The newest release in `feed` (the GitHub releases JSON) that is newer
/// than `current` and has a zip for `arch` with its checksum.
pub fn pick(feed: &str, current: Version, arch: &str) -> Result<Option<Release>, String> {
    let releases: Vec<FeedRelease> = serde_json::from_str(feed).map_err(|e| format!("the release list did not read: {e}"))?;
    let zip_end = format!("-macos-{arch}.zip");
    let best = releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let version = Version::parse(r.tag_name.strip_prefix(TAG_PREFIX)?)?;
            let zip = r.assets.iter().find(|a| a.name.ends_with(&zip_end))?;
            let sha_name = format!("{}.sha256", zip.name);
            let sha = r.assets.iter().find(|a| a.name == sha_name)?;
            Some(Release { version, page: r.html_url.clone(), zip_url: zip.browser_download_url.clone(), sha_url: sha.browser_download_url.clone() })
        })
        .max_by_key(|r| r.version);
    Ok(best.filter(|r| r.version > current))
}

/// The machine's architecture as the release names it.
pub fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    }
}

/// Network access: `/usr/bin/curl` in the app.
pub trait Fetch: Send + Sync {
    /// The body of `url`.
    fn get(&self, url: &str) -> Result<Vec<u8>, String>;
    /// Saves `url` to `to`.
    fn download(&self, url: &str, to: &Path) -> Result<(), String>;
}

/// `/usr/bin/curl`: the system's TLS and proxy settings, no extra stack.
pub struct Curl;

impl Curl {
    fn command(url: &str) -> Process {
        let mut c = Process::new("/usr/bin/curl");
        c.args(["--fail", "--silent", "--show-error", "--location", "--max-time", "600", "--user-agent", "AudioSuite-updater"]);
        c.arg(url);
        c
    }
}

impl Fetch for Curl {
    fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        let mut c = Self::command(url);
        c.args(["--header", "Accept: application/vnd.github+json"]);
        let out = c.output().map_err(|e| format!("curl did not start: {e}"))?;
        if !out.status.success() {
            return Err(format!("could not reach GitHub: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(out.stdout)
    }

    fn download(&self, url: &str, to: &Path) -> Result<(), String> {
        let mut c = Self::command(url);
        c.arg("--output").arg(to);
        let out = c.output().map_err(|e| format!("curl did not start: {e}"))?;
        if !out.status.success() {
            return Err(format!("the download failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(())
    }
}

/// The command-line tools an update uses: `program` with `args`, its
/// standard output and error together on success.
pub trait Tools: Send + Sync {
    fn run(&self, program: &str, args: &[&str]) -> Result<String, String>;
}

pub struct SystemTools;

impl Tools for SystemTools {
    fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
        let out = Process::new(program).args(args).output().map_err(|e| format!("{program} did not start: {e}"))?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        if out.status.success() {
            Ok(text)
        } else {
            Err(format!("{program} failed: {}", text.trim()))
        }
    }
}

/// The team that signed `bundle` (`TeamIdentifier=` of `codesign -dv`).
pub fn team_of(tools: &dyn Tools, bundle: &Path) -> Result<String, String> {
    let out = tools.run("/usr/bin/codesign", &["-dv", "--verbose=2", &bundle.to_string_lossy()])?;
    out.lines()
        .find_map(|l| l.strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != "not set")
        .map(str::to_owned)
        .ok_or_else(|| format!("{} has no signing team", bundle.display()))
}

/// The checksum in a `.sha256` file: its first word.
pub fn expected_sha(text: &str) -> Option<String> {
    let word = text.split_whitespace().next()?.to_ascii_lowercase();
    (word.len() == 64 && word.chars().all(|c| c.is_ascii_hexdigit())).then_some(word)
}

/// The code requirement an update must meet: a certificate chain to Apple
/// whose leaf belongs to `team`. (A signature's own `TeamIdentifier` is
/// written by whoever signed it; the requirement is checked against the
/// certificates.)
pub fn requirement(team: &str) -> String {
    format!("=anchor apple generic and certificate leaf[subject.OU] = \"{team}\"")
}

/// Checks the unpacked `app` before it replaces the running one.
pub fn verify_app(tools: &dyn Tools, app: &Path, team: &str, version: Version) -> Result<(), String> {
    let path = app.to_string_lossy();
    let requirement = requirement(team);
    tools
        .run("/usr/bin/codesign", &["--verify", "--deep", "--strict", "-R", &requirement, &path])
        .map_err(|e| format!("the download is not signed by Audio Suite's developer: {e}"))?;
    let signed_by = team_of(tools, app)?;
    if signed_by != team {
        return Err(format!("the download is signed by {signed_by}, not by {team}"));
    }
    let plist = app.join("Contents/Info.plist");
    let plist = plist.to_string_lossy();
    let id = tools.run("/usr/libexec/PlistBuddy", &["-c", "Print :CFBundleIdentifier", &plist])?;
    if id.trim() != BUNDLE_ID {
        return Err(format!("the download is {}, not Audio Suite", id.trim()));
    }
    let shipped = tools.run("/usr/libexec/PlistBuddy", &["-c", "Print :CFBundleShortVersionString", &plist])?;
    if Version::parse(&shipped) != Some(version) {
        return Err(format!("the download is version {}, not {version}", shipped.trim()));
    }
    Ok(())
}

/// The script that swaps the bundles once the app (`pid`) has quit, then
/// opens the new one. Arguments: pid, the installed bundle, the new one.
pub const SWAP_SCRIPT: &str = r#"#!/bin/sh
# Audio Suite update: wait for the app to quit, swap the bundles, open it.
pid="$1"; target="$2"; new="$3"
dir=$(dirname "$target")
staged="$dir/.Audio Suite update.app"
old="$dir/.Audio Suite previous.app"
i=0
while kill -0 "$pid" 2>/dev/null; do
    i=$((i + 1))
    [ "$i" -gt 300 ] && exit 1
    sleep 0.2
done
rm -rf "$staged" "$old"
/usr/bin/ditto "$new" "$staged" || { rm -rf "$staged"; open "$target"; exit 1; }
if mv "$target" "$old" && mv "$staged" "$target"; then
    rm -rf "$old"
else
    [ -d "$old" ] && [ ! -d "$target" ] && mv "$old" "$target"
    rm -rf "$staged"
fi
/usr/bin/xattr -dr com.apple.quarantine "$target" 2>/dev/null
open "$target"
"#;

/// What the update line says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateState {
    /// Not checked yet, or this build cannot update itself (not an app
    /// bundle: a development run).
    #[default]
    Unknown,
    Checking,
    UpToDate,
    Available(Release),
    /// Downloading and checking the new version.
    Installing(Version),
    /// The swap is set up: the app quits and comes back new.
    Restarting(Version),
    /// The last check did not get an answer (offline, GitHub down): said
    /// on the update line only, never as an alert.
    CheckFailed(String),
    /// The install stopped; the running version stays.
    Failed(String),
}

/// The update state for the window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateView {
    /// The running version.
    pub current: String,
    pub state: UpdateState,
    /// This build can update itself (it runs from a signed app bundle).
    pub supported: bool,
}

struct Inner {
    state: UpdateState,
    last_check: Option<Instant>,
}

/// Checks and installs updates; every method may block (network, tools).
pub struct Updater {
    current: Version,
    current_text: String,
    /// The running app's bundle; `None`: not a bundle, no updates.
    bundle: Option<PathBuf>,
    cache: PathBuf,
    feed: String,
    fetch: Box<dyn Fetch>,
    tools: Box<dyn Tools>,
    inner: Mutex<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Updater {
    /// `current`: the running version (`CARGO_PKG_VERSION` of the app).
    pub fn new(current: &str, bundle: Option<PathBuf>, cache: PathBuf, fetch: Box<dyn Fetch>, tools: Box<dyn Tools>) -> Self {
        Self {
            current: Version::parse(current).unwrap_or(Version(0, 0, 0)),
            current_text: current.to_owned(),
            bundle,
            cache,
            // A local file or another URL for tests of the whole flow.
            feed: std::env::var("AUDIO_SUITE_UPDATE_FEED").unwrap_or_else(|_| FEED.to_owned()),
            fetch,
            tools,
            inner: Mutex::new(Inner { state: UpdateState::Unknown, last_check: None }),
        }
    }

    /// The app's own updater: the bundle it runs from, curl, the tools.
    pub fn system(current: &str) -> Self {
        let bundle = std::env::current_exe().ok().and_then(|exe| crate::login_item::bundle_of(&exe));
        let cache = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Library/Caches/dev.audiosuite.desktop/update"))
            .unwrap_or_else(|| std::env::temp_dir().join("audio-suite-update"));
        Self::new(current, bundle, cache, Box::new(Curl), Box::new(SystemTools))
    }

    pub fn view(&self) -> UpdateView {
        UpdateView { current: self.current_text.clone(), state: lock(&self.inner).state.clone(), supported: self.bundle.is_some() }
    }

    /// A check is due: never checked, or the last one is a day old. Not
    /// while one runs or an install is under way.
    pub fn check_due(&self) -> bool {
        if self.bundle.is_none() {
            return false;
        }
        let inner = lock(&self.inner);
        match inner.state {
            UpdateState::Checking | UpdateState::Installing(_) | UpdateState::Restarting(_) => false,
            _ => inner.last_check.is_none_or(|at| at.elapsed() >= CHECK_EVERY),
        }
    }

    /// Looks for a newer release (blocks on the network).
    pub fn check(&self) -> Result<UpdateView, String> {
        if self.bundle.is_none() {
            return Err("This build of Audio Suite does not run from an app bundle, so it cannot update itself.".into());
        }
        {
            let mut inner = lock(&self.inner);
            if matches!(inner.state, UpdateState::Installing(_) | UpdateState::Restarting(_)) {
                return Ok(self.view_of(&inner));
            }
            inner.state = UpdateState::Checking;
            inner.last_check = Some(Instant::now());
        }
        let found = self.read_feed().and_then(|feed| pick(&feed, self.current, arch()));
        let mut inner = lock(&self.inner);
        inner.state = match &found {
            Ok(Some(release)) => UpdateState::Available(release.clone()),
            Ok(None) => UpdateState::UpToDate,
            Err(e) => UpdateState::CheckFailed(e.clone()),
        };
        log::info!("update check: {:?}", inner.state);
        found.map(|_| self.view_of(&inner))
    }

    fn view_of(&self, inner: &Inner) -> UpdateView {
        UpdateView { current: self.current_text.clone(), state: inner.state.clone(), supported: self.bundle.is_some() }
    }

    fn read_feed(&self) -> Result<String, String> {
        let bytes = if self.feed.starts_with('/') {
            std::fs::read(&self.feed).map_err(|e| format!("{}: {e}", self.feed))?
        } else {
            self.fetch.get(&self.feed)?
        };
        String::from_utf8(bytes).map_err(|_| "the release list is not text".to_owned())
    }

    /// Downloads, checks and stages the available release, then starts the
    /// swap script for `pid` (the running app). On `Ok` the caller quits.
    pub fn install(&self, pid: u32) -> Result<Version, String> {
        let release = {
            let mut inner = lock(&self.inner);
            let UpdateState::Available(release) = &inner.state else {
                return Err("No update is waiting.".into());
            };
            let release = release.clone();
            inner.state = UpdateState::Installing(release.version);
            release
        };
        let result = self.prepare(&release).and_then(|app| self.start_swap(pid, &app));
        let mut inner = lock(&self.inner);
        inner.state = match &result {
            Ok(()) => UpdateState::Restarting(release.version),
            Err(e) => {
                log::warn!("update to {} failed: {e}", release.version);
                UpdateState::Failed(e.clone())
            }
        };
        result.map(|_| release.version)
    }

    /// The checked, unpacked app of `release`.
    fn prepare(&self, release: &Release) -> Result<PathBuf, String> {
        let bundle = self.bundle.as_ref().ok_or("not an app bundle")?;
        let team = team_of(self.tools.as_ref(), bundle)?;
        let dir = self.cache.join(release.version.to_string());
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let zip = dir.join("update.zip");
        self.fetch.download(&release.zip_url, &zip)?;
        let sha_text = String::from_utf8_lossy(&self.fetch.get(&release.sha_url)?).into_owned();
        let expected = expected_sha(&sha_text).ok_or("the checksum file did not read")?;
        let actual = self.tools.run("/usr/bin/shasum", &["-a", "256", &zip.to_string_lossy()])?;
        if expected_sha(&actual).as_deref() != Some(expected.as_str()) {
            return Err("the download's checksum does not match".into());
        }
        let unpacked = dir.join("app");
        self.tools.run("/usr/bin/ditto", &["-x", "-k", &zip.to_string_lossy(), &unpacked.to_string_lossy()])?;
        let app = std::fs::read_dir(&unpacked)
            .map_err(|e| format!("{}: {e}", unpacked.display()))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x == "app"))
            .ok_or("the download holds no app")?;
        verify_app(self.tools.as_ref(), &app, &team, release.version)?;
        Ok(app)
    }

    fn start_swap(&self, pid: u32, app: &Path) -> Result<(), String> {
        let bundle = self.bundle.as_ref().ok_or("not an app bundle")?;
        let folder = bundle.parent().ok_or("the app has no folder")?;
        if !writable(folder) {
            return Err(format!("{} cannot be written to; install the new version from the release page", folder.display()));
        }
        let script = self.cache.join("swap.sh");
        std::fs::write(&script, SWAP_SCRIPT).map_err(|e| format!("{}: {e}", script.display()))?;
        spawn_detached(&script, &[&pid.to_string(), &bundle.to_string_lossy(), &app.to_string_lossy()])
    }
}

fn writable(folder: &Path) -> bool {
    let probe = folder.join(format!(".audio-suite-write-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Starts `/bin/sh script args` in its own process group, so it outlives
/// the app.
#[cfg(not(unix))]
fn spawn_detached(_: &Path, _: &[&str]) -> Result<(), String> {
    Err("updates install on macOS only".into())
}

/// Starts `/bin/sh script args` in its own process group, so it outlives
/// the app.
#[cfg(unix)]
fn spawn_detached(script: &Path, args: &[&str]) -> Result<(), String> {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;
    Process::new("/bin/sh")
        .arg(script)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("the update could not start: {e}"))
}

// The tools, the bundle layout and the swap script are macOS's.
#[cfg(all(test, target_os = "macos"))]
mod tests;
