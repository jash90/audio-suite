//! Writes datagrams encoded by the Rust port, with the fields they must
//! decode to, for `tools/swift-golden verify` (Rust → Swift direction).
//!
//! Usage: cargo run -p bridge-core --example dump_rust_datagrams -- <out.json>

use bridge_core::{
    source_tag, AudioCodec, AudioDatagram, AudioFormat, AudioPacket, AudioPacketFlags, RedundancyPacker, StreamProfile,
};
use serde_json::{json, Value};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn describe(name: &str, d: &AudioDatagram) -> Value {
    json!({
        "name": name,
        "codec": d.codec as u8,
        "flags": d.flags.0,
        "sequence": d.sequence,
        "sampleTime": d.sample_time,
        "source": d.source,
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

fn main() {
    let out = std::env::args().nth(1).expect("usage: dump_rust_datagrams <out.json>");
    let spf = AudioFormat::SAMPLES_PER_FRAME as u64;
    let mut datagrams = Vec::new();

    // Hand-built datagrams.
    let reference = AudioPacket::new(AudioCodec::Opus, 0xCAFE_F00D, 0x0102_0304_0506_0708, vec![1, 2, 3])
        .with_flags(AudioPacketFlags::DISCONTINUITY);
    datagrams.push(describe("rust-reference", &AudioDatagram::with_primary(&reference, &[], 0)));
    let frames: Vec<AudioPacket> = (0..5u32)
        .map(|i| AudioPacket::new(AudioCodec::Opus, 70 + i, (70 + i as u64) * spf, vec![i as u8; 100 + i as usize]))
        .collect();
    datagrams.push(describe(
        "rust-lan-4-copies",
        &AudioDatagram::with_primary(&frames[4], &[frames[3].clone(), frames[2].clone(), frames[1].clone(), frames[0].clone()], source_tag("rust")),
    ));
    let mut wan = AudioPacket::new(AudioCodec::Opus, 800, 800 * spf, vec![0x55; 200]);
    wan.frame_slots = 4;
    let mut copy = AudioPacket::new(AudioCodec::Opus, 796, 796 * spf, vec![0x66; 200]);
    copy.frame_slots = 4;
    copy.copy_payload = Some(vec![0x77; 50]);
    datagrams.push(describe(
        "rust-wan-lowrate",
        &AudioDatagram::with_primaries(&[wan], &[copy], 9, StreamProfile::Wan),
    ));

    // Everything the packer emits for a LAN → PCM → WAN run.
    let mut packer = RedundancyPacker::default();
    packer.source_tag = source_tag("rust-packer");
    let mut seq = u32::MAX - 3;
    let mut sample = 0u64;
    let mut emitted = Vec::new();
    for i in 0..8u8 {
        emitted.extend(packer.pack(AudioPacket::new(AudioCodec::Opus, seq, sample, vec![i; 120])));
        seq = seq.wrapping_add(1);
        sample += spf;
    }
    for i in 0..4u8 {
        emitted.extend(packer.pack(AudioPacket::new(AudioCodec::Pcm16, seq, sample, vec![i; 960])));
        seq = seq.wrapping_add(1);
        sample += spf;
    }
    emitted.extend(packer.set_profile(StreamProfile::Wan));
    for i in 0..4u8 {
        let mut f = AudioPacket::new(AudioCodec::Opus, seq, sample, vec![i; 240]);
        f.frame_slots = 4;
        f.copy_payload = Some(vec![0xF0 | i; 60]);
        emitted.extend(packer.pack(f));
        seq = seq.wrapping_add(4);
        sample += 4 * spf;
    }
    for (i, bytes) in emitted.iter().enumerate() {
        let d = AudioDatagram::decode(bytes).expect("packer output decodes");
        datagrams.push(describe(&format!("rust-packer-{i}"), &d));
    }

    let count = datagrams.len();
    std::fs::write(&out, serde_json::to_string(&json!({ "datagrams": datagrams })).unwrap()).unwrap();
    println!("wrote {out}: {count} Rust-encoded datagrams");
}
