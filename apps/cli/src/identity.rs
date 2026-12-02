//! Persistent identities, kept in small `key=value` files in the OS config
//! directory: the receiver's 4-character service-name suffix and the
//! receiver id sent in `hello`, and the sender's source id. Also the default
//! device name (the computer name).

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use bridge_proto::selection::ReceiverService;

/// `<config dir>/audio-suite`: `~/Library/Application Support` on macOS,
/// `%APPDATA%` on Windows, `$XDG_CONFIG_HOME` or `~/.config` elsewhere.
pub fn config_dir() -> Option<PathBuf> {
    let env = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        env("HOME").map(|home| home.join("Library").join("Application Support"))
    } else if cfg!(windows) {
        env("APPDATA")
    } else {
        env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|home| home.join(".config")))
    }?;
    Some(base.join("audio-suite"))
}

/// A random 64-bit word from the std hasher's per-process random keys and
/// the time (enough for a name suffix and an id; not for secrets).
fn random_u64() -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    hasher.write_u128(nanos);
    hasher.write_u32(std::process::id());
    hasher.finish()
}

fn make_receiver_id() -> String {
    let (a, b) = (random_u64(), random_u64());
    let hex = format!("{a:016X}{b:016X}");
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// The persisted identity of this receiver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub suffix: String,
    pub receiver_id: String,
    /// Where it is stored (`None`: no config directory, not persisted).
    pub path: Option<PathBuf>,
}

impl Identity {
    /// Loads `receiver.conf`, creating or repairing it as needed.
    pub fn load_or_create() -> io::Result<Self> {
        let path = config_dir().map(|dir| dir.join("receiver.conf"));
        let text = path.as_ref().and_then(|p| fs::read_to_string(p).ok()).unwrap_or_default();
        let value = |key: &str| {
            text.lines()
                .filter_map(|line| line.split_once('='))
                .find(|(k, _)| k.trim() == key)
                .map(|(_, v)| v.trim().to_owned())
        };
        let mut changed = false;
        let suffix = match value("suffix") {
            Some(suffix) if ReceiverService::is_valid_suffix(&suffix) => suffix,
            _ => {
                changed = true;
                let mut generator = random_u64;
                ReceiverService::make_suffix(&mut generator)
            }
        };
        let receiver_id = match value("receiver_id") {
            Some(id) if !id.is_empty() => id,
            _ => {
                changed = true;
                make_receiver_id()
            }
        };
        if changed {
            if let Some(path) = &path {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                fs::write(path, format!("suffix={suffix}\nreceiver_id={receiver_id}\n"))?;
            }
        }
        Ok(Self { suffix, receiver_id, path })
    }
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// The machine's user-visible name: the macOS computer name, the Windows
/// computer name, else the host name (without a `.local` style domain).
pub fn device_name() -> String {
    let short = |name: String| name.split('.').next().unwrap_or_default().trim().to_owned();
    let name = if cfg!(target_os = "macos") {
        command_output("scutil", &["--get", "ComputerName"])
    } else if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else {
        fs::read_to_string("/etc/hostname").ok().map(short)
    };
    name.filter(|name| !name.trim().is_empty())
        .or_else(|| command_output("hostname", &[]).map(short))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Computer".to_owned())
}

/// The sender's persisted source id (`sender.conf`), the TXT `id` and the
/// seed of the datagram source tag. Phones key a Mac by it, so it must not
/// change between runs.
pub fn load_or_create_source_id() -> io::Result<(String, Option<PathBuf>)> {
    let path = config_dir().map(|dir| dir.join("sender.conf"));
    let text = path.as_ref().and_then(|p| fs::read_to_string(p).ok()).unwrap_or_default();
    let stored = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(k, _)| k.trim() == "source_id")
        .map(|(_, v)| v.trim().to_owned())
        .filter(|id| !id.is_empty());
    if let Some(id) = stored {
        return Ok((id, path));
    }
    let id = make_receiver_id();
    if let Some(path) = &path {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(path, format!("source_id={id}\n"))?;
    }
    Ok((id, path))
}
