//! Runs a [`Mixer`] on a thread of its own: a fast poll every [`POLL_INTERVAL`] (starts IO
//! when a tapped app begins to play) and a full refresh every [`REFRESH_EVERY`] polls (new
//! and quit apps, output device changes). Commands from the UI lock the same mixer.

use crate::mixer::{AudioSystem, Mixer};
use crate::settings::AppSettingsStore;
use crate::view::AppsView;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Interval of the fast poll. A tapped app that starts playing waits at most this long (plus
/// the IO start) for its processed audio.
pub const POLL_INTERVAL: Duration = Duration::from_millis(40);
/// Full refresh every this many polls (about once a second).
pub const REFRESH_EVERY: u32 = 25;

struct Shared<S: AudioSystem, St: AppSettingsStore> {
    mixer: Mutex<Mixer<S, St>>,
    stop: Mutex<bool>,
    wake: Condvar,
    origin: Instant,
}

impl<S: AudioSystem, St: AppSettingsStore> Shared<S, St> {
    fn mixer(&self) -> MutexGuard<'_, Mixer<S, St>> {
        self.mixer.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// A mixer and its worker thread. Dropping it stops the thread and releases every tap.
pub struct AppAudioService<S, St>
where
    S: AudioSystem + Send + 'static,
    S::Tap: Send,
    St: AppSettingsStore + Send + 'static,
{
    shared: Arc<Shared<S, St>>,
    thread: Option<JoinHandle<()>>,
}

impl<S, St> AppAudioService<S, St>
where
    S: AudioSystem + Send + 'static,
    S::Tap: Send,
    St: AppSettingsStore + Send + 'static,
{
    /// Starts the worker over `mixer` (the first refresh runs on the worker).
    pub fn start(mixer: Mixer<S, St>) -> Result<Self, String> {
        let shared =
            Arc::new(Shared { mixer: Mutex::new(mixer), stop: Mutex::new(false), wake: Condvar::new(), origin: Instant::now() });
        let worker = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("app-audio".into())
            .spawn(move || run(&worker))
            .map_err(|e| format!("per-app audio thread: {e}"))?;
        Ok(Self { shared, thread: Some(thread) })
    }

    pub fn view(&self) -> AppsView {
        self.shared.mixer().view()
    }

    pub fn set_volume(&self, key: &str, volume: f32) -> Result<AppsView, String> {
        let now = self.shared.now();
        let mut mixer = self.shared.mixer();
        mixer.set_volume(key, volume, now)?;
        Ok(mixer.view())
    }

    pub fn set_muted(&self, key: &str, muted: bool) -> Result<AppsView, String> {
        let now = self.shared.now();
        let mut mixer = self.shared.mixer();
        mixer.set_muted(key, muted, now)?;
        Ok(mixer.view())
    }

    pub fn set_preset(&self, key: &str, preset: &str) -> Result<AppsView, String> {
        let now = self.shared.now();
        let mut mixer = self.shared.mixer();
        mixer.set_preset(key, preset, now)?;
        Ok(mixer.view())
    }

    pub fn reset(&self, key: &str) -> Result<AppsView, String> {
        let now = self.shared.now();
        let mut mixer = self.shared.mixer();
        mixer.reset(key, now)?;
        Ok(mixer.view())
    }

    pub fn retry(&self) -> AppsView {
        let now = self.shared.now();
        let mut mixer = self.shared.mixer();
        mixer.retry(now);
        mixer.view()
    }

    /// Stops the worker and releases every tap. Idempotent.
    pub fn shutdown(&mut self) {
        *self.shared.stop.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.shared.mixer().shutdown();
    }
}

impl<S, St> Drop for AppAudioService<S, St>
where
    S: AudioSystem + Send + 'static,
    S::Tap: Send,
    St: AppSettingsStore + Send + 'static,
{
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run<S: AudioSystem, St: AppSettingsStore>(shared: &Shared<S, St>) {
    let mut count: u32 = 0;
    loop {
        {
            let stop = shared.stop.lock().unwrap_or_else(|e| e.into_inner());
            let (stop, _) = shared.wake.wait_timeout_while(stop, POLL_INTERVAL, |stop| !*stop).unwrap_or_else(|e| e.into_inner());
            if *stop {
                return;
            }
        }
        let now = shared.now();
        let mut mixer = shared.mixer();
        if count.is_multiple_of(REFRESH_EVERY) {
            mixer.refresh(now);
        } else {
            mixer.poll(now);
        }
        count = count.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::TapChannel;
    use crate::mixer::{TapControl, TapRequest};
    use crate::model::{AudioProcess, ObjectId, OutputDevice, SystemSnapshot};
    use crate::settings::MemoryAppSettingsStore;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Default)]
    struct Counters {
        live: Arc<AtomicUsize>,
        snapshots: Arc<AtomicUsize>,
    }

    struct System(Counters);
    struct Tap(Arc<AtomicUsize>);

    impl TapControl for Tap {
        fn start(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&mut self) {}
        fn set_mute_original(&mut self, _: bool) -> Result<(), String> {
            Ok(())
        }
    }

    impl Drop for Tap {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl AudioSystem for System {
        type Tap = Tap;
        fn snapshot(&mut self) -> Result<SystemSnapshot, String> {
            self.0.snapshots.fetch_add(1, Ordering::SeqCst);
            Ok(SystemSnapshot {
                processes: vec![AudioProcess {
                    object_id: 5,
                    pid: 50,
                    bundle_id: Some("org.example.player".into()),
                    running_output: true,
                    ..AudioProcess::default()
                }],
                default_output: Some(1),
                devices: vec![OutputDevice {
                    id: 1,
                    uid: "out".into(),
                    name: "Out".into(),
                    sample_rate: 48_000.0,
                    input_streams: Some(0),
                }],
            })
        }
        fn running_output(&mut self, _: ObjectId) -> Option<bool> {
            Some(true)
        }
        fn create_tap(&mut self, _: &TapRequest, _: Arc<TapChannel>) -> Result<Tap, String> {
            self.0.live.fetch_add(1, Ordering::SeqCst);
            Ok(Tap(Arc::clone(&self.0.live)))
        }
    }

    #[test]
    fn the_worker_refreshes_and_shutdown_releases_taps() {
        let counters = Counters::default();
        let mixer = Mixer::new(System(counters.clone()), MemoryAppSettingsStore::default(), 1);
        let mut service = AppAudioService::start(mixer).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while counters.snapshots.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(counters.snapshots.load(Ordering::SeqCst) > 0, "the worker refreshed");
        let view = service.set_volume("org.example.player", 0.5).unwrap();
        assert_eq!(view.apps.len(), 1);
        assert_eq!(counters.live.load(Ordering::SeqCst), 1);
        assert!(service.set_preset("org.example.player", "nope").is_err());
        service.shutdown();
        assert_eq!(counters.live.load(Ordering::SeqCst), 0);
        service.shutdown();
        drop(service);
    }
}
