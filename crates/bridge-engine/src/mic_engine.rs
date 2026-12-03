//! The Mac half of "Talk through iPhone" on the audio path: port of the
//! Swift sender's `MicEngine` (Apps/Sender-macOS/Mic/MicFeeder.swift).
//!
//! - [`MicEngine::ingest`] runs on the UDP sender's receive threads: a mic
//!   datagram from the phone being streamed to goes into the mic jitter
//!   buffer, but only while the Mac asked for the mic ([`MicEngine::begin`]
//!   .. [`MicEngine::end`]).
//! - [`MicEngine::make_reader`] builds the realtime reader the feeder's IO
//!   callback pulls from (`MicFrameReader` over the jitter buffer, with the
//!   Opus voice decoder). The reader is owned by that callback; the engine
//!   keeps only its shared controls (fade, reset, level).
//! - The rest (status, counters) is read by the control thread.
//!
//! Times are the sender's clock seconds, passed in, so the live window is
//! testable.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use bridge_core::{AudioCodec, JitterBuffer, PlayoutSlot, StreamProfile};
use bridge_opus::VoiceDecoder;
use bridge_proto::mic::{
    mic_jitter_config, MicDatagram, MicDatagramFlags, MicFormat, MicFrameReader, MicReaderControl, MicVoiceDecoder,
};
use bridge_proto::quality::ProfileFollower;

/// The jitter buffer's realtime pop, as the reader's source.
pub type MicSource = Box<dyn FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot + Send>;
/// The jitter buffer's playout depth and target, as the reader's probe.
pub type MicDepthProbe = Box<dyn FnMut() -> (usize, usize) + Send>;
/// The reader the feeder's IO callback owns.
pub type MicReader = MicFrameReader<MicSource, MicDepthProbe>;

/// Clock seconds as f64 bits; NaN = none.
const NONE: u64 = 0x7FF8_0000_0000_0001;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// `bridge_opus::VoiceDecoder` as the mic reader's decoder.
pub struct OpusMicDecoder(VoiceDecoder);

impl OpusMicDecoder {
    /// A boxed decoder for the reader (`None` when libopus fails: Opus
    /// frames then count as decode errors).
    pub fn boxed() -> Option<Box<dyn MicVoiceDecoder>> {
        VoiceDecoder::new().ok().map(|decoder| Box::new(Self(decoder)) as Box<dyn MicVoiceDecoder>)
    }
}

impl MicVoiceDecoder for OpusMicDecoder {
    fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> usize {
        self.0.decode(packet, out).unwrap_or(0)
    }

    fn conceal(&mut self, out: &mut [f32]) -> usize {
        self.0.conceal(out).unwrap_or(0)
    }

    fn reset(&mut self) {
        self.0.reset();
    }
}

/// Counters of the mic path since the engine was created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MicCounts {
    /// Mic datagrams buffered.
    pub datagrams: u64,
    /// Mic datagrams refused (undecodable, wrong sizes).
    pub malformed: u64,
}

pub struct MicEngine {
    jitter: Arc<JitterBuffer>,
    /// Datagrams are buffered only while the Mac asked for the mic.
    accepting: AtomicBool,
    datagrams: AtomicU64,
    malformed: AtomicU64,
    last_arrival: AtomicU64,
    muted: AtomicBool,
    profile: AtomicU8,
    /// Two receive threads (IPv4, IPv6) may ingest.
    follower: Mutex<ProfileFollower>,
    /// The controls of the reader the feeder runs (`None`: no reader).
    reader: Mutex<Option<Arc<MicReaderControl>>>,
}

impl Default for MicEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl MicEngine {
    pub fn new() -> Self {
        Self {
            jitter: Arc::new(JitterBuffer::new(mic_jitter_config(StreamProfile::Lan))),
            accepting: AtomicBool::new(false),
            datagrams: AtomicU64::new(0),
            malformed: AtomicU64::new(0),
            last_arrival: AtomicU64::new(NONE),
            muted: AtomicBool::new(false),
            profile: AtomicU8::new(StreamProfile::Lan as u8),
            follower: Mutex::new(ProfileFollower::new()),
            reader: Mutex::new(None),
        }
    }

    // MARK: - Control thread

    /// A fresh run: stale audio dropped, the reader silent until frames
    /// come, datagrams accepted.
    pub fn begin(&self) {
        self.jitter.reset();
        lock(&self.follower).reset();
        if let Some(control) = lock(&self.reader).as_ref() {
            control.set_fade_out(false);
            control.request_reset();
        }
        self.last_arrival.store(NONE, Ordering::Relaxed);
        self.accepting.store(true, Ordering::Relaxed);
    }

    /// Datagrams refused from now on; the reader fades to silence.
    pub fn end(&self) {
        self.accepting.store(false, Ordering::Relaxed);
        if let Some(control) = lock(&self.reader).as_ref() {
            control.set_fade_out(true);
        }
    }

    pub fn is_accepting(&self) -> bool {
        self.accepting.load(Ordering::Relaxed)
    }

    /// A reader over the jitter buffer for the feeder's IO callback,
    /// starting silent. Allocates (decoder, buffers): call it before the
    /// stream starts, never in the callback. Replaces the previous reader's
    /// controls ([`Self::reader_stopped`] when the feeder stops).
    pub fn make_reader(&self, decoder: Option<Box<dyn MicVoiceDecoder>>) -> MicReader {
        let (pop, probe) = (Arc::clone(&self.jitter), Arc::clone(&self.jitter));
        let source: MicSource = Box::new(move |payload, skipped| pop.pop_into(payload, skipped));
        let depth: MicDepthProbe = Box::new(move || probe.playout_depth());
        let reader = MicFrameReader::new(source, depth, decoder);
        reader.set_fade_out(!self.is_accepting());
        *lock(&self.reader) = Some(reader.control());
        reader
    }

    /// The feeder stopped: no level to show.
    pub fn reader_stopped(&self) {
        *lock(&self.reader) = None;
    }

    /// Seconds since the last mic datagram (`None`: none this run).
    pub fn packet_age(&self, now: f64) -> Option<f64> {
        let last = f64::from_bits(self.last_arrival.load(Ordering::Relaxed));
        (!last.is_nan()).then(|| (now - last).max(0.0))
    }

    /// The phone's mute, from the last datagram.
    pub fn phone_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn profile(&self) -> StreamProfile {
        if self.profile.load(Ordering::Relaxed) == StreamProfile::Wan as u8 {
            StreamProfile::Wan
        } else {
            StreamProfile::Lan
        }
    }

    pub fn counts(&self) -> MicCounts {
        MicCounts {
            datagrams: self.datagrams.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
        }
    }

    /// The level of what the call hears (decaying RMS, 0...1; 0 without a
    /// running reader).
    pub fn level(&self) -> f32 {
        lock(&self.reader).as_ref().map_or(0.0, |control| control.output_level())
    }

    // MARK: - Receive threads

    /// One datagram from the phone's flow that is a mic datagram.
    pub fn ingest(&self, data: &[u8], now: f64) {
        if !self.is_accepting() {
            return;
        }
        let Ok(datagram) = MicDatagram::decode(data) else {
            self.malformed.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let valid_sizes = datagram.entries.iter().all(|entry| match datagram.codec {
            AudioCodec::Opus => (1..=JitterBuffer::MAX_FRAME_PAYLOAD_BYTES).contains(&entry.payload.len()),
            AudioCodec::Pcm16 => entry.payload.len() == MicFormat::PCM16_FRAME_BYTES,
        });
        if !valid_sizes || datagram.samples_per_frame != MicFormat::SAMPLES_PER_FRAME {
            self.malformed.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let changed = {
            let mut follower = lock(&self.follower);
            if datagram.flags.contains(MicDatagramFlags::DISCONTINUITY) {
                follower.reset();
            }
            follower.observe(datagram.profile, datagram.sequence)
        };
        if let Some(profile) = changed {
            self.jitter.retune(mic_jitter_config(profile));
            self.profile.store(profile as u8, Ordering::Relaxed);
        }
        for packet in datagram.packets() {
            self.jitter.insert(&packet, now);
        }
        self.muted.store(datagram.flags.contains(MicDatagramFlags::MUTED), Ordering::Relaxed);
        self.datagrams.fetch_add(1, Ordering::Relaxed);
        self.last_arrival.store(now.to_bits(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::{AudioPacket, AudioPacketFlags};
    use bridge_proto::mic::MicPacker;

    /// PCM16 mic datagrams of a constant `value` (LAN packer: one per frame).
    fn pcm_datagrams(packer: &mut MicPacker, first: u32, count: u32, value: i16, muted: bool) -> Vec<Vec<u8>> {
        let payload: Vec<u8> = (0..MicFormat::SAMPLES_PER_FRAME).flat_map(|_| value.to_le_bytes()).collect();
        (first..first + count)
            .flat_map(|sequence| {
                let flags = if sequence == 0 { AudioPacketFlags::DISCONTINUITY } else { AudioPacketFlags::NONE };
                let frame = AudioPacket::new(
                    AudioCodec::Pcm16,
                    sequence,
                    sequence as u64 * MicFormat::SAMPLES_PER_FRAME as u64,
                    payload.clone(),
                )
                .with_flags(flags);
                packer.pack(frame, muted)
            })
            .collect()
    }

    #[test]
    fn datagrams_are_buffered_only_between_begin_and_end() {
        let engine = MicEngine::new();
        let mut packer = MicPacker::new();
        let datagrams = pcm_datagrams(&mut packer, 0, 10, 1000, false);
        engine.ingest(&datagrams[0], 1.0);
        assert_eq!(engine.counts().datagrams, 0, "not asked for the mic yet");
        assert_eq!(engine.packet_age(1.0), None);
        engine.begin();
        for (i, datagram) in datagrams.iter().enumerate() {
            engine.ingest(datagram, 2.0 + i as f64 * 0.01);
        }
        assert_eq!(engine.counts().datagrams, 10);
        assert_eq!(engine.packet_age(2.5), Some(2.5 - 2.09));
        engine.end();
        engine.ingest(&pcm_datagrams(&mut packer, 10, 1, 1000, false)[0], 3.0);
        assert_eq!(engine.counts().datagrams, 10, "refused after end");
        // A new run forgets the last arrival.
        engine.begin();
        assert_eq!(engine.packet_age(4.0), None);
    }

    #[test]
    fn malformed_and_wrong_sized_datagrams_are_counted_not_buffered() {
        let engine = MicEngine::new();
        engine.begin();
        engine.ingest(b"MABA garbage", 1.0);
        // A PCM16 frame of the wrong size.
        let short = MicDatagram::new(
            AudioCodec::Pcm16,
            MicDatagramFlags::NONE,
            1,
            480,
            vec![bridge_core::DatagramEntry::new(0, vec![0; 100])],
        );
        engine.ingest(&short.encoded(), 1.0);
        // Wrong samples per frame.
        let mut odd = MicDatagram::new(
            AudioCodec::Opus,
            MicDatagramFlags::NONE,
            1,
            480,
            vec![bridge_core::DatagramEntry::new(0, vec![1; 40])],
        );
        odd.samples_per_frame = 240;
        engine.ingest(&odd.encoded(), 1.0);
        assert_eq!(engine.counts(), MicCounts { datagrams: 0, malformed: 3 });
        assert_eq!(engine.packet_age(1.0), None);
    }

    #[test]
    fn the_muted_flag_follows_the_last_datagram() {
        let engine = MicEngine::new();
        let mut packer = MicPacker::new();
        engine.begin();
        engine.ingest(&pcm_datagrams(&mut packer, 0, 1, 0, true)[0], 1.0);
        assert!(engine.phone_muted());
        engine.ingest(&pcm_datagrams(&mut packer, 1, 1, 0, false)[0], 1.01);
        assert!(!engine.phone_muted());
    }

    #[test]
    fn the_profile_follows_the_newest_datagram_and_retunes_the_buffer() {
        let engine = MicEngine::new();
        engine.begin();
        let wan = |sequence: u32| {
            let mut datagram = MicDatagram::new(
                AudioCodec::Opus,
                MicDatagramFlags::NONE,
                sequence,
                480,
                vec![bridge_core::DatagramEntry::new(0, vec![7; 40])],
            );
            datagram.profile = StreamProfile::Wan;
            datagram.encoded()
        };
        engine.ingest(&wan(5), 1.0);
        assert_eq!(engine.profile(), StreamProfile::Wan);
        assert_eq!(engine.jitter.playout_depth().1, mic_jitter_config(StreamProfile::Wan).min_target_frames);
        // A reordered straggler of the old profile does not flip it back.
        let mut lan = MicDatagram::new(
            AudioCodec::Opus,
            MicDatagramFlags::NONE,
            3,
            480,
            vec![bridge_core::DatagramEntry::new(0, vec![7; 40])],
        );
        lan.profile = StreamProfile::Lan;
        engine.ingest(&lan.encoded(), 1.01);
        assert_eq!(engine.profile(), StreamProfile::Wan);
    }

    #[test]
    fn the_reader_plays_the_buffered_pcm_and_fades_out_after_end() {
        let engine = MicEngine::new();
        let mut packer = MicPacker::new();
        engine.begin();
        let mut reader = engine.make_reader(None);
        for (i, datagram) in pcm_datagrams(&mut packer, 0, 30, 16_384, false).iter().enumerate() {
            engine.ingest(datagram, 1.0 + i as f64 * 0.01);
        }
        let mut out = vec![0f32; 480];
        let mut peak = 0f32;
        for _ in 0..20 {
            reader.read(&mut out);
            peak = out.iter().fold(peak, |p, v| p.max(v.abs()));
        }
        assert!((peak - 0.5).abs() < 1e-3, "the PCM value 16384 plays as 0.5, peak {peak}");
        assert!(engine.level() > 0.1);
        engine.end();
        for _ in 0..2 {
            reader.read(&mut out);
        }
        assert!(out.iter().all(|v| *v == 0.0), "faded out after end");
        engine.reader_stopped();
        assert_eq!(engine.level(), 0.0);
    }
}
