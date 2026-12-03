//! Live telemetry for meters and timelines: the output level (read several
//! times a second, outside the snapshot) with meter ballistics, and a short
//! history of the 1 Hz stream numbers. GPUI-free and unit-tested; looks draw
//! from [`LevelVm`] and [`History`].
//!
//! What the core does not know is left out rather than invented: the
//! sender has no loss or late-packet counts (the phone does not report
//! them back), and there is no spectrum.

use std::collections::VecDeque;

use crate::core::view_model::Snapshot;

/// The bottom of a level meter, dBFS.
pub const LEVEL_FLOOR_DB: f32 = -60.0;
/// How far back the history reaches, seconds.
pub const HISTORY_SECONDS: f64 = 12.0;

/// A peak (0 ..= 1) in dBFS, [`LEVEL_FLOOR_DB`] for silence.
pub fn peak_db(peak: f32) -> f32 {
    if peak.is_finite() && peak > 0.0 {
        (20.0 * peak.log10()).clamp(LEVEL_FLOOR_DB, 0.0)
    } else {
        LEVEL_FLOOR_DB
    }
}

/// A level in dBFS as a meter's fill, 0 ..= 1.
pub fn db_fraction(db: f32) -> f32 {
    ((db - LEVEL_FLOOR_DB) / -LEVEL_FLOOR_DB).clamp(0.0, 1.0)
}

/// How a meter moves: up at once, down at a fixed rate (a peak meter's
/// "fall-back"), with a peak marker that holds for a moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ballistics {
    db: f32,
    peak_db: f32,
    /// Seconds the peak marker still holds.
    hold: f32,
}

impl Default for Ballistics {
    fn default() -> Self {
        Self { db: LEVEL_FLOOR_DB, peak_db: LEVEL_FLOOR_DB, hold: 0.0 }
    }
}

impl Ballistics {
    /// How fast the reading falls, dB per second.
    pub const FALL_DB_PER_SECOND: f32 = 30.0;
    /// How long the peak marker holds before it falls too, seconds.
    pub const PEAK_HOLD: f32 = 1.2;

    /// Moves toward `target_db` over `dt` seconds. With `instant` (Reduce
    /// Motion) the reading jumps there and the peak marker follows it.
    pub fn step(&mut self, target_db: f32, dt: f32, instant: bool) {
        let target = target_db.clamp(LEVEL_FLOOR_DB, 0.0);
        let dt = dt.max(0.0);
        if instant {
            *self = Self { db: target, peak_db: target, hold: 0.0 };
            return;
        }
        let fall = Self::FALL_DB_PER_SECOND * dt;
        self.db = if target >= self.db { target } else { (self.db - fall).max(target) };
        if self.db >= self.peak_db {
            self.peak_db = self.db;
            self.hold = Self::PEAK_HOLD;
        } else if self.hold > 0.0 {
            self.hold = (self.hold - dt).max(0.0);
        } else {
            self.peak_db = (self.peak_db - fall).max(self.db);
        }
    }

    pub fn db(&self) -> f32 {
        self.db
    }

    pub fn peak_db(&self) -> f32 {
        self.peak_db
    }

    /// Back to silence (the stream stopped).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// One channel of a meter, as a look draws it.
#[derive(Clone, Debug, PartialEq)]
pub struct ChannelVm {
    pub db: f32,
    /// 0 ..= 1.
    pub fraction: f32,
    /// The held peak, 0 ..= 1.
    pub peak_fraction: f32,
    /// "−12 dB", for the accessible value.
    pub text: String,
}

/// The output meter: both channels, and whether anything plays.
#[derive(Clone, Debug, PartialEq)]
pub struct LevelVm {
    pub left: ChannelVm,
    pub right: ChannelVm,
    /// Something above the floor.
    pub active: bool,
}

fn channel_vm(b: &Ballistics) -> ChannelVm {
    let db = b.db().round();
    let text = if b.db() <= LEVEL_FLOOR_DB { "silent".to_owned() } else { format!("{db:.0} dB").replace('-', "−") };
    ChannelVm { db, fraction: db_fraction(b.db()), peak_fraction: db_fraction(b.peak_db()), text }
}

/// Both channels' ballistics, fed with the peaks the backend reports.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Levels {
    channels: [Ballistics; 2],
}

impl Levels {
    /// Feeds `[left, right]` peaks (0 ..= 1) read `dt` seconds after the
    /// previous ones.
    pub fn update(&mut self, peaks: [f32; 2], dt: f32, instant: bool) {
        for (channel, peak) in self.channels.iter_mut().zip(peaks) {
            channel.step(peak_db(peak), dt, instant);
        }
    }

    pub fn reset(&mut self) {
        self.channels.iter_mut().for_each(Ballistics::reset);
    }

    /// Nothing left to animate: both readings and peak markers at the floor.
    pub fn at_rest(&self) -> bool {
        self.channels.iter().all(|c| c.db() <= LEVEL_FLOOR_DB && c.peak_db() <= LEVEL_FLOOR_DB)
    }

    pub fn vm(&self) -> LevelVm {
        LevelVm {
            left: channel_vm(&self.channels[0]),
            right: channel_vm(&self.channels[1]),
            active: self.channels.iter().any(|c| c.db() > LEVEL_FLOOR_DB),
        }
    }
}

/// The stream at one poll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HistoryPoint {
    /// Seconds since the app model started.
    pub at: f64,
    pub packets_per_second: f32,
    pub kilobits_per_second: f32,
    /// Datagrams went out.
    pub sending: bool,
    /// The sender reported audible audio.
    pub audible: bool,
}

/// One cell of a timeline strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cell {
    /// Nothing recorded (before the history starts, or not sending).
    Idle,
    /// Packets went out, carrying silence.
    Silent,
    /// Packets went out with audio.
    Sent,
}

/// The last [`HISTORY_SECONDS`] of stream numbers, one point per poll.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    points: VecDeque<HistoryPoint>,
}

impl History {
    /// Points closer together than this replace the previous one (a
    /// command's snapshot right after a poll).
    const MIN_SPACING: f64 = 0.5;

    /// Records the stream numbers of `snapshot`, taken at `at`.
    pub fn push(&mut self, at: f64, snapshot: &Snapshot) {
        let sender = &snapshot.ui.sender;
        let sending = snapshot.sending() && sender.packets_per_second > 0.0;
        let point = HistoryPoint {
            at,
            packets_per_second: if sending { sender.packets_per_second as f32 } else { 0.0 },
            kilobits_per_second: if sending { (sender.kilobytes_per_second * 8.0) as f32 } else { 0.0 },
            sending,
            audible: sending && sender.audio_playing,
        };
        if self.points.back().is_some_and(|last| at - last.at < Self::MIN_SPACING) {
            self.points.pop_back();
        }
        self.points.push_back(point);
        while self.points.front().is_some_and(|first| first.at < at - HISTORY_SECONDS) {
            self.points.pop_front();
        }
    }

    pub fn points(&self) -> impl Iterator<Item = &HistoryPoint> {
        self.points.iter()
    }

    pub fn latest(&self) -> Option<&HistoryPoint> {
        self.points.back()
    }

    /// `count` cells over the last [`HISTORY_SECONDS`] before `now`, oldest
    /// first. A cell shows the newest point at or before its middle.
    pub fn cells(&self, now: f64, count: usize) -> Vec<Cell> {
        let step = HISTORY_SECONDS / count.max(1) as f64;
        (0..count)
            .map(|i| {
                let t = now - HISTORY_SECONDS + step * (i as f64 + 0.5);
                match self.points.iter().rev().find(|p| p.at <= t + 1e-9) {
                    Some(p) if p.at > t - 2.0 && p.audible => Cell::Sent,
                    Some(p) if p.at > t - 2.0 && p.sending => Cell::Silent,
                    _ => Cell::Idle,
                }
            })
            .collect()
    }

    /// The highest bitrate in the history (scales a graph), kbit/s.
    pub fn peak_kilobits(&self) -> f32 {
        self.points.iter().map(|p| p.kilobits_per_second).fold(0.0, f32::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;

    #[test]
    fn peaks_map_to_dbfs_and_a_fill() {
        assert_eq!(peak_db(1.0), 0.0);
        assert_eq!(peak_db(0.1), -20.0);
        assert_eq!(peak_db(0.0), LEVEL_FLOOR_DB);
        assert_eq!(peak_db(f32::NAN), LEVEL_FLOOR_DB);
        assert_eq!(peak_db(1e-9), LEVEL_FLOOR_DB);
        assert_eq!(db_fraction(-30.0), 0.5);
        assert_eq!(db_fraction(-90.0), 0.0);
        assert_eq!(db_fraction(3.0), 1.0);
    }

    #[test]
    fn the_meter_rises_at_once_and_falls_slowly_with_a_held_peak() {
        let mut b = Ballistics::default();
        b.step(-6.0, 0.05, false);
        assert_eq!((b.db(), b.peak_db()), (-6.0, -6.0));
        b.step(-60.0, 0.1, false);
        assert_eq!(b.db(), -9.0, "falls 30 dB/s");
        assert_eq!(b.peak_db(), -6.0, "the peak holds");
        for _ in 0..12 {
            b.step(-60.0, 0.1, false);
        }
        assert!(b.peak_db() < -6.0, "then falls too");
        assert!(b.peak_db() >= b.db());
        b.step(-20.0, 0.1, true);
        assert_eq!((b.db(), b.peak_db()), (-20.0, -20.0), "Reduce Motion: no ballistics");
        b.reset();
        assert_eq!(b, Ballistics::default());
    }

    #[test]
    fn levels_describe_both_channels() {
        let mut levels = Levels::default();
        assert!(levels.at_rest());
        let vm = levels.vm();
        assert!(!vm.active);
        assert_eq!(vm.left.text, "silent");
        levels.update([0.5, 0.1], 0.07, false);
        let vm = levels.vm();
        assert!(vm.active);
        assert_eq!(vm.left.db, -6.0);
        assert_eq!(vm.right.text, "−20 dB");
        assert!((vm.right.fraction - (40.0 / 60.0)).abs() < 1e-4);
        assert!(!levels.at_rest());
        levels.reset();
        assert!(levels.at_rest());
    }

    #[test]
    fn the_history_keeps_twelve_seconds_and_replaces_close_points() {
        let mut s = rich_snapshot();
        s.ui.sender.audio_playing = true;
        let mut h = History::default();
        for i in 0..20 {
            h.push(f64::from(i), &s);
        }
        let first = h.points().next().unwrap().at;
        assert_eq!(first, 7.0, "only the last 12 s");
        assert_eq!(h.points().count(), 13);
        h.push(19.2, &s);
        assert_eq!(h.points().count(), 12, "a point 0.2 s later replaces the last one; 7 s ages out");
        assert_eq!(h.latest().unwrap().at, 19.2);
        assert_eq!(h.points().nth(10).unwrap().at, 18.0);
        assert_eq!(h.latest().unwrap().kilobits_per_second, 192.0);
        assert_eq!(h.peak_kilobits(), 192.0);
    }

    #[test]
    fn cells_show_audio_silence_and_gaps() {
        let mut playing = rich_snapshot();
        playing.ui.sender.audio_playing = true;
        let silent = rich_snapshot();
        let mut stopped = rich_snapshot();
        stopped.ui.sender.running = false;
        let mut h = History::default();
        // 0..4 s playing, 4..8 s silent, 8..12 s stopped.
        for i in 0..12 {
            let s = match i {
                0..=3 => &playing,
                4..=7 => &silent,
                _ => &stopped,
            };
            h.push(f64::from(i), s);
        }
        let cells = h.cells(12.0, 12);
        assert_eq!(&cells[..4], &[Cell::Sent; 4]);
        assert_eq!(&cells[4..8], &[Cell::Silent; 4]);
        assert_eq!(&cells[8..], &[Cell::Idle; 4]);
        // Nothing recorded yet: all idle; a stale history ages out.
        assert!(History::default().cells(5.0, 24).iter().all(|c| *c == Cell::Idle));
        assert!(h.cells(40.0, 12).iter().all(|c| *c == Cell::Idle));
    }
}
