//! Writes keepalives, mic datagrams and control messages encoded by the Rust
//! port, for `tools/swift-golden verify-proto` (Rust → Swift direction).
//!
//! Usage: cargo run -p bridge-proto --example dump_rust_proto -- <out.json>

#[path = "../tests/common/catalog.rs"]
mod catalog;

use bridge_core::{AudioCodec, AudioPacket, AudioPacketFlags, StreamProfile};
use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};
use bridge_proto::mic::{MicDatagram, MicFormat, MicPacker};
use serde_json::{json, Value};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn describe(name: &str, d: &MicDatagram) -> Value {
    json!({
        "name": name,
        "codec": d.codec as u8,
        "flags": d.flags.0,
        "sequence": d.sequence,
        "sampleTime": d.sample_time,
        "samplesPerFrame": d.samples_per_frame,
        "primaryCount": d.primary_count,
        "profile": d.profile as u8,
        "entries": d.entries.iter().map(|e| json!({
            "offset": e.offset,
            "payload": hex(&e.payload),
            "frameSlots": e.frame_slots,
            "lowRate": e.low_rate,
        })).collect::<Vec<_>>(),
        "hex": hex(&d.encoded()),
    })
}

fn frame(codec: AudioCodec, sequence: u32, bytes: usize, fill: u8, discontinuity: bool) -> AudioPacket {
    let packet = AudioPacket::new(codec, sequence, sequence as u64 * MicFormat::SAMPLES_PER_FRAME as u64, vec![fill; bytes]);
    if discontinuity {
        packet.with_flags(AudioPacketFlags::DISCONTINUITY)
    } else {
        packet
    }
}

fn main() {
    let out = std::env::args().nth(1).expect("usage: dump_rust_proto <out.json>");

    let keepalives: Vec<Value> = [("rust-plain", KeepaliveFlags::NONE), ("rust-expensive", KeepaliveFlags::EXPENSIVE_PATH)]
        .iter()
        .map(|(name, flags)| json!({ "name": name, "hex": hex(&ReceiverKeepalive::encode(*flags)), "flags": flags.0 }))
        .chain(std::iter::once(json!({ "name": "rust-15-bytes", "hex": hex(&[0x4D, 0x41, 0x42, 0x4B, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), "flags": null })))
        .collect();

    // Everything the Rust packer emits for LAN, WAN and a mixed run.
    let mut mic = Vec::new();
    for (name, profile) in [("rust-lan", StreamProfile::Lan), ("rust-wan", StreamProfile::Wan)] {
        let mut packer = MicPacker::new();
        packer.profile = profile;
        let mut frames: Vec<(AudioPacket, bool)> =
            (0..9u32).map(|i| (frame(AudioCodec::Opus, (u32::MAX - 3).wrapping_add(i), 50, i as u8, i == 0), i == 4)).collect();
        frames.push((frame(AudioCodec::Pcm16, 6, MicFormat::PCM16_FRAME_BYTES, 0x7F, false), false));
        frames.push((frame(AudioCodec::Opus, 7, 40, 0xEE, true), false));
        frames.push((frame(AudioCodec::Opus, 8, 40, 0xEF, false), false));
        for (index, (f, muted)) in frames.into_iter().enumerate() {
            for (k, bytes) in packer.pack(f, muted).iter().enumerate() {
                let decoded = MicDatagram::decode(bytes).expect("Rust decodes its own datagram");
                mic.push(describe(&format!("{name}-{index}-{k}"), &decoded));
            }
        }
    }

    let control: Vec<Value> = catalog::control_catalog()
        .iter()
        .map(|(name, message)| {
            json!({ "name": name, "payload": String::from_utf8(message.payload()).unwrap(), "hasFloat": false })
        })
        .collect();

    let dump = json!({ "keepalives": keepalives, "micDatagrams": mic, "control": control });
    std::fs::write(&out, serde_json::to_vec(&dump).unwrap()).unwrap();
    println!("wrote {out}: {} keepalives, {} mic datagrams, {} control messages", keepalives.len(), mic.len(), control.len());
}
