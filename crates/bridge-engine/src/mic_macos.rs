//! The macOS [`MicSystem`]: the driver's "iPhone Mic" device watched
//! through CoreAudio and the hidden feed device played through an IOProc
//! (`audio_io::macos_mic`).

use std::time::{Duration, Instant};

use audio_io::macos_mic::{device_id, is_running_somewhere, DeviceWatcher, FeedOutput, MIC_DEVICE_UID, MIC_FEED_DEVICE_UID};

use crate::mic_engine::MicReader;
use crate::sender_mic::MicSystem;

/// Re-read the device at least this often (a missed notification).
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Requested IO buffer (5.3 ms): the feeder writes a buffer ahead of the
/// device clock, so a small one keeps the mic path short (Swift).
const FEED_BUFFER_FRAMES: u32 = 256;

pub struct MacMicSystem {
    watcher: DeviceWatcher,
    last_read: Option<Instant>,
    device: Option<bool>,
    feed: Option<FeedOutput>,
}

impl Default for MacMicSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl MacMicSystem {
    pub fn new() -> Self {
        Self { watcher: DeviceWatcher::new(), last_read: None, device: None, feed: None }
    }
}

impl MicSystem for MacMicSystem {
    fn device(&mut self) -> Option<bool> {
        let due = self.last_read.map_or(true, |at| at.elapsed() >= POLL_INTERVAL);
        if self.watcher.take_changed() || due {
            self.last_read = Some(Instant::now());
            let id = device_id(MIC_DEVICE_UID);
            self.watcher.watch_running(id);
            self.device = id.map(|id| is_running_somewhere(id).unwrap_or(false));
        }
        self.device
    }

    fn start_feeder(&mut self, mut reader: MicReader) -> Result<(), String> {
        if self.feed.is_some() {
            return Ok(());
        }
        let render = Box::new(move |out: &mut [f32]| reader.read(out));
        self.feed = Some(FeedOutput::start(MIC_FEED_DEVICE_UID, FEED_BUFFER_FRAMES, render)?);
        Ok(())
    }

    fn stop_feeder(&mut self) {
        self.feed = None;
    }
}
