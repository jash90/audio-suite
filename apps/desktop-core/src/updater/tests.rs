use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use super::*;

fn feed(releases: &[(&str, bool, bool, &[&str])]) -> String {
    let list: Vec<serde_json::Value> = releases
        .iter()
        .map(|(tag, draft, pre, assets)| {
            serde_json::json!({
                "tag_name": tag,
                "draft": draft,
                "prerelease": pre,
                "html_url": format!("https://example.test/{tag}"),
                "assets": assets.iter().map(|name| serde_json::json!({
                    "name": name,
                    "browser_download_url": format!("https://example.test/{tag}/{name}"),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    serde_json::to_string(&list).unwrap()
}

const ZIP: &[&str] = &["AudioSuite-gpui-X-macos-arm64.dmg", "AudioSuite-gpui-X-macos-arm64.zip", "AudioSuite-gpui-X-macos-arm64.zip.sha256"];

#[test]
fn versions_compare_by_number_and_only_plain_ones_count() {
    assert!(Version::parse("0.10.0") > Version::parse("0.9.9"));
    assert_eq!(Version::parse("1.2.3"), Some(Version(1, 2, 3)));
    assert_eq!(Version::parse("1.2"), None);
    assert_eq!(Version::parse("1.2.3-beta"), None);
    assert_eq!(Version::parse("1.2.3.4"), None);
}

#[test]
fn the_newest_release_with_a_zip_for_this_mac_wins() {
    let json = feed(&[
        ("audio-suite-v0.5.0", true, false, ZIP),              // a draft
        ("audio-suite-v0.4.2", false, true, ZIP),              // a pre-release
        ("audio-suite-v0.4.1", false, false, &["only.dmg"]),   // no zip
        ("audio-suite-v0.4.0", false, false, ZIP),
        ("bridge-v9.0.0", false, false, ZIP),                  // another product
        ("audio-suite-v0.3.1", false, false, ZIP),
    ]);
    let found = pick(&json, Version(0, 3, 1), "arm64").unwrap().expect("0.4.0");
    assert_eq!(found.version, Version(0, 4, 0));
    assert!(found.zip_url.ends_with("-macos-arm64.zip"));
    assert!(found.sha_url.ends_with("-macos-arm64.zip.sha256"));
    assert_eq!(found.page, "https://example.test/audio-suite-v0.4.0");
    assert_eq!(pick(&json, Version(0, 4, 0), "arm64").unwrap(), None, "up to date");
    assert_eq!(pick(&json, Version(0, 3, 1), "x86_64").unwrap(), None, "no zip for Intel");
    let no_sha = feed(&[("audio-suite-v0.4.0", false, false, &["A-macos-arm64.zip"])]);
    assert_eq!(pick(&no_sha, Version(0, 3, 1), "arm64").unwrap(), None, "a zip without its checksum is not offered");
    assert!(pick("not json", Version(0, 3, 1), "arm64").is_err());
}

#[test]
fn a_checksum_file_reads_its_first_word() {
    let sha = "a".repeat(64);
    assert_eq!(expected_sha(&format!("{sha}  AudioSuite.zip\n")), Some(sha.clone()));
    assert_eq!(expected_sha(&sha.to_uppercase()), Some(sha));
    assert_eq!(expected_sha("nope"), None);
}

/// Tools that answer from a table keyed by the program and its first
/// argument, and record what ran.
#[derive(Default)]
struct FakeTools {
    answers: HashMap<String, Result<String, String>>,
    ran: Mutex<Vec<String>>,
}

impl FakeTools {
    fn answer(mut self, key: &str, out: Result<&str, &str>) -> Self {
        self.answers.insert(key.to_owned(), out.map(str::to_owned).map_err(str::to_owned));
        self
    }
}

impl Tools for FakeTools {
    fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
        let name = program.rsplit('/').next().unwrap();
        let key = match name {
            "PlistBuddy" => format!("{name} {}", args[1]),
            "ditto" => {
                // Unpack: make the app folder the zip would hold.
                std::fs::create_dir_all(Path::new(args[3]).join("Audio Suite.app")).unwrap();
                format!("{name} {}", args[0])
            }
            "codesign" if args[0] == "-dv" && args[2].contains("/update/") => "codesign -dv new".to_owned(),
            "codesign" if args[0] == "--verify" => {
                // The requirement names the running app's team.
                assert_eq!(args[3], "-R");
                let team = self.answers.get("codesign -dv").and_then(|a| a.clone().ok()).unwrap_or_default();
                let team = team.lines().find_map(|l| l.strip_prefix("TeamIdentifier=")).unwrap_or_default().to_owned();
                assert_eq!(args[4], requirement(&team), "anchored to Apple and the team");
                "codesign --verify".to_owned()
            }
            _ => format!("{name} {}", args[0]),
        };
        self.ran.lock().unwrap().push(key.clone());
        self.answers.get(&key).cloned().unwrap_or(Ok(String::new()))
    }
}

fn good_tools() -> FakeTools {
    FakeTools::default()
        .answer("codesign -dv", Ok("Identifier=dev.audiosuite.desktop\nTeamIdentifier=TEAM123\n"))
        .answer("codesign -dv new", Ok("TeamIdentifier=TEAM123\n"))
        .answer("PlistBuddy Print :CFBundleIdentifier", Ok("dev.audiosuite.desktop\n"))
        .answer("PlistBuddy Print :CFBundleShortVersionString", Ok("0.4.0\n"))
        .answer("shasum -a", Ok(&format!("{}  update.zip\n", "b".repeat(64))))
}

struct FakeFetch {
    feed: String,
    sha: String,
}

impl Fetch for FakeFetch {
    fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        Ok(if url.ends_with(".sha256") { self.sha.clone() } else { self.feed.clone() }.into_bytes())
    }
    fn download(&self, _: &str, to: &Path) -> Result<(), String> {
        std::fs::write(to, b"zip").map_err(|e| e.to_string())
    }
}

fn updater(dir: &Path, tools: FakeTools, sha: &str) -> Updater {
    let json = feed(&[("audio-suite-v0.4.0", false, false, ZIP)]);
    let bundle = dir.join("Applications/Audio Suite.app");
    std::fs::create_dir_all(&bundle).unwrap();
    let mut u = Updater::new("0.3.1", Some(bundle), dir.join("cache/update"), Box::new(FakeFetch { feed: json, sha: sha.to_owned() }), Box::new(tools));
    u.feed = "https://example.test/releases".into();
    u
}

#[test]
fn a_check_finds_the_update_and_a_bundleless_build_never_checks() {
    let dir = tempfile::tempdir().unwrap();
    let u = updater(dir.path(), good_tools(), "");
    assert!(u.check_due());
    let view = u.check().unwrap();
    assert!(matches!(view.state, UpdateState::Available(ref r) if r.version == Version(0, 4, 0)));
    assert!(!u.check_due(), "checked a moment ago");

    let bare = Updater::new("0.3.1", None, dir.path().join("c"), Box::new(Curl), Box::new(SystemTools));
    assert!(!bare.check_due());
    assert!(bare.check().is_err());
    assert!(!bare.view().supported);
}

#[test]
fn a_wrong_checksum_team_or_version_stops_the_install() {
    let sha = format!("{}  x.zip", "b".repeat(64));
    for (tools, why) in [
        (good_tools().answer("shasum -a", Ok(&format!("{}  update.zip", "c".repeat(64)))), "checksum"),
        (good_tools().answer("codesign -dv new", Ok("TeamIdentifier=OTHER99\n")), "signed by OTHER99"),
        (good_tools().answer("codesign --verify", Err("invalid")), "not signed by Audio Suite"),
        (good_tools().answer("PlistBuddy Print :CFBundleShortVersionString", Ok("0.3.9")), "version 0.3.9"),
        (good_tools().answer("PlistBuddy Print :CFBundleIdentifier", Ok("com.other.app")), "not Audio Suite"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let u = updater(dir.path(), tools, &sha);
        u.check().unwrap();
        let error = u.install(1).unwrap_err();
        assert!(error.contains(why), "{why}: {error}");
        assert!(matches!(u.view().state, UpdateState::Failed(_)), "{why}");
        assert!(!dir.path().join("cache/update/swap.sh").exists(), "{why}: nothing was started");
    }
}

#[test]
fn install_needs_an_available_update() {
    let dir = tempfile::tempdir().unwrap();
    let u = updater(dir.path(), good_tools(), "");
    assert!(u.install(1).is_err(), "nothing checked yet");
}

/// The swap script on real folders: the new bundle replaces the old one in
/// place once the process is gone; nothing is left beside it.
#[test]
fn the_swap_script_replaces_the_bundle_after_the_app_quits() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("Apps/Audio Suite.app");
    let new = dir.path().join("cache/Audio Suite.app");
    for (bundle, text) in [(&target, "old"), (&new, "new")] {
        std::fs::create_dir_all(bundle.join("Contents")).unwrap();
        std::fs::write(bundle.join("Contents/version"), text).unwrap();
    }
    let script = dir.path().join("swap.sh");
    std::fs::write(&script, SWAP_SCRIPT.replace("open \"$target\"", "true")).unwrap();
    // A process that is already gone.
    let mut gone = Process::new("/usr/bin/true").spawn().unwrap();
    let pid = gone.id();
    gone.wait().unwrap();
    let status = Process::new("/bin/sh").arg(&script).arg(pid.to_string()).arg(&target).arg(&new).status().unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read_to_string(target.join("Contents/version")).unwrap(), "new");
    let left: Vec<_> = std::fs::read_dir(dir.path().join("Apps")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, vec![std::ffi::OsString::from("Audio Suite.app")], "no staged or previous copy left");
}

/// The real tools on a real signed app: `AUDIO_SUITE_TEST_APP=<path to a
/// signed Audio Suite.app> cargo test -p suite-desktop-core updater -- --ignored`.
/// A local feed points at a zip of it (`file://`); the check finds it, the
/// download, checksum and signature checks pass; an ad-hoc re-signed copy
/// fails the Apple requirement. Nothing is swapped or launched.
#[test]
#[ignore]
fn a_real_signed_app_passes_and_an_ad_hoc_copy_does_not() {
    let Some(app) = std::env::var_os("AUDIO_SUITE_TEST_APP").map(std::path::PathBuf::from) else { return };
    let dir = tempfile::tempdir().unwrap();
    let tools = SystemTools;
    let version = tools.run("/usr/libexec/PlistBuddy", &["-c", "Print :CFBundleShortVersionString", &app.join("Contents/Info.plist").to_string_lossy()]).unwrap();
    let version = Version::parse(&version).unwrap();
    let serve = |bundle: &Path, name: &str| -> String {
        let zip = dir.path().join(format!("{name}-macos-{}.zip", arch()));
        tools.run("/usr/bin/ditto", &["-c", "-k", "--keepParent", &bundle.to_string_lossy(), &zip.to_string_lossy()]).unwrap();
        let sha = tools.run("/usr/bin/shasum", &["-a", "256", &zip.to_string_lossy()]).unwrap();
        std::fs::write(format!("{}.sha256", zip.display()), sha).unwrap();
        let url = format!("file://{}", zip.display());
        serde_json::json!([{
            "tag_name": format!("{TAG_PREFIX}{version}"), "draft": false, "prerelease": false, "html_url": "https://example.test",
            "assets": [
                {"name": format!("{name}-macos-{}.zip", arch()), "browser_download_url": url},
                {"name": format!("{name}-macos-{}.zip.sha256", arch()), "browser_download_url": format!("{url}.sha256")},
            ]
        }])
        .to_string()
    };
    let run = |feed_json: String, label: &str| -> Result<PathBuf, String> {
        let feed = dir.path().join(format!("{label}.json"));
        std::fs::write(&feed, feed_json).unwrap();
        let mut u = Updater::new("0.0.1", Some(app.clone()), dir.path().join(format!("cache-{label}")), Box::new(Curl), Box::new(SystemTools));
        u.feed = feed.to_string_lossy().into_owned();
        let view = u.check()?;
        let UpdateState::Available(release) = view.state else { return Err(format!("{label}: nothing found")) };
        u.prepare(&release)
    };
    let staged = run(serve(&app, "good"), "good").expect("the signed app passes every check");
    assert!(staged.join("Contents/Info.plist").exists());

    let copy = dir.path().join("adhoc/Audio Suite.app");
    tools.run("/usr/bin/ditto", &[&app.to_string_lossy(), &copy.to_string_lossy()]).unwrap();
    tools.run("/usr/bin/codesign", &["--force", "--deep", "--sign", "-", &copy.to_string_lossy()]).unwrap();
    let error = run(serve(&copy, "adhoc"), "adhoc").unwrap_err();
    assert!(error.contains("not signed by Audio Suite") || error.contains("signing team") || error.contains("signed by"), "{error}");
}
