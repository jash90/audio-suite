//! Bounded JSON-lines log file (Swift `RollingJSONLWriter`).
//!
//! The caller encodes each line; only the bytes cross to the writer thread,
//! which does all file access. Past `max_bytes` the oldest half of the lines
//! is dropped and the file is rewritten atomically. The parent directory is
//! created on demand.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;

/// Appends lines on a background thread. Dropping it writes what is
/// queued, then joins the thread.
pub struct RollingJsonlWriter {
    path: PathBuf,
    sender: Option<Sender<Vec<u8>>>,
    thread: Option<JoinHandle<()>>,
}

impl RollingJsonlWriter {
    pub const DEFAULT_MAX_BYTES: u64 = 2 * 1024 * 1024;

    pub fn new(path: impl Into<PathBuf>, max_bytes: u64) -> io::Result<Self> {
        let path = path.into();
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let file = path.clone();
        let thread = std::thread::Builder::new().name("jsonl-writer".into()).spawn(move || {
            for line in receiver {
                // A full disk or a vanished directory loses this line only.
                let _ = write_line(&file, &line, max_bytes);
            }
        })?;
        Ok(Self { path, sender: Some(sender), thread: Some(thread) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one pre-encoded JSON line (a trailing newline is added).
    pub fn append(&self, line: Vec<u8>) {
        if let Some(sender) = &self.sender {
            let _ = sender.send(line);
        }
    }
}

impl Drop for RollingJsonlWriter {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn write_line(path: &Path, line: &[u8], max_bytes: u64) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut data = Vec::with_capacity(line.len() + 1);
    data.extend_from_slice(line);
    data.push(b'\n');
    file.write_all(&data)?;
    drop(file);
    trim_if_needed(path, max_bytes)
}

/// Past `max_bytes`, keeps the newest `max(lines / 2, 1)` lines.
fn trim_if_needed(path: &Path, max_bytes: u64) -> io::Result<()> {
    if fs::metadata(path)?.len() <= max_bytes {
        return Ok(());
    }
    let contents = fs::read_to_string(path)?;
    let lines: Vec<&str> = contents.split('\n').filter(|l| !l.is_empty()).collect();
    let kept = (lines.len() / 2).max(1);
    let mut out = lines[lines.len() - kept..].join("\n");
    out.push('\n');
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    fs::write(&temporary, out)?;
    fs::rename(&temporary, path)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// A unique nested path under the temp directory, removed on drop.
    pub(crate) struct TempPath {
        pub root: PathBuf,
        pub file: PathBuf,
    }

    impl TempPath {
        pub fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let unique = NEXT.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!("{tag}-{}-{nanos}-{unique}", std::process::id()));
            let file = root.join("nested/stats.jsonl");
            Self { root, file }
        }
    }

    impl Drop for TempPath {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// Polls the file until the condition holds (the writer is async).
    pub(crate) fn wait_until(path: &Path, condition: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(contents) = fs::read_to_string(path) {
                if condition(&contents) {
                    return contents;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {}", path.display());
    }

    /// Swift: "Creates the directory and appends one JSON line per call"
    #[test]
    fn appends_lines_and_creates_directory() {
        let temp = TempPath::new("RollingJsonlWriterTests");
        let writer = RollingJsonlWriter::new(&temp.file, 1024 * 1024).unwrap();

        writer.append(b"{\"n\":1}".to_vec());
        writer.append(b"{\"n\":2}".to_vec());
        let contents = wait_until(&temp.file, |c| c.split('\n').filter(|l| !l.is_empty()).count() == 2);

        let lines: Vec<&str> = contents.split('\n').collect();
        assert_eq!(lines[0], "{\"n\":1}");
        assert_eq!(lines[1], "{\"n\":2}");
    }

    /// Swift: "Past the byte cap the oldest half of the lines is dropped"
    #[test]
    fn trims_oldest_half_past_cap() {
        let temp = TempPath::new("RollingJsonlWriterTests");
        // Each line is 12 bytes ("line-000001\n"); the cap fits ~10 lines.
        let writer = RollingJsonlWriter::new(&temp.file, 130).unwrap();

        for index in 0..100 {
            writer.append(format!("line-{index:06}").into_bytes());
        }
        // Every append is followed by its trim on the same thread, so once
        // the last line has landed the final trim has run too.
        let contents = wait_until(&temp.file, |c| {
            c.ends_with("line-000099\n") && c.split('\n').filter(|l| !l.is_empty()).count() < 100
        });

        let lines: Vec<&str> = contents.split('\n').filter(|l| !l.is_empty()).collect();
        // Trimmed to roughly the cap, keeping the newest lines: the first
        // survivor is exactly as old as the dropped count says.
        assert!(!lines.is_empty());
        assert!(lines.len() < 100);
        assert_eq!(lines[0], format!("line-{:06}", 100 - lines.len()));
        assert_eq!(*lines.last().unwrap(), "line-000099");
        assert!(contents.len() <= 130 + 64);
    }
}
