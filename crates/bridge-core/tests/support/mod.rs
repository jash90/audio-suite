//! Shared helpers of the bridge-core integration tests.
#![allow(dead_code)]

pub mod stream_encoder;

use bridge_core::PlayoutDecoder;

/// `bridge_opus::Decoder` as the reader's `PlayoutDecoder`. A newtype because
/// neither the trait nor the type is local to the test crate; production code
/// needs the same few lines wherever both crates meet (bridge-engine).
pub struct OpusPlayoutDecoder(pub bridge_opus::Decoder);

impl OpusPlayoutDecoder {
    pub fn boxed() -> Option<Box<dyn PlayoutDecoder>> {
        Some(Box::new(Self(bridge_opus::Decoder::new().expect("libopus decoder"))))
    }
}

impl PlayoutDecoder for OpusPlayoutDecoder {
    fn decode(&mut self, packet: &[u8], out: &mut [f32], max_frames: usize) -> usize {
        self.0.decode_max(packet, out, max_frames).unwrap_or(0)
    }

    fn conceal(&mut self, out: &mut [f32]) -> usize {
        self.0.conceal(out).unwrap_or(0)
    }

    fn reset(&mut self) {
        self.0.reset();
    }
}

/// Decodes standard base64 (with padding), as written by Swift's
/// `base64EncodedString()`.
pub fn base64_decode(text: &str) -> Vec<u8> {
    fn value(c: u8) -> u32 {
        match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a' + 26) as u32,
            b'0'..=b'9' => (c - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("not base64: {c}"),
        }
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let pad = chunk.iter().filter(|&&c| c == b'=').count();
        let mut acc = 0u32;
        for &c in &chunk[..4 - pad] {
            acc = acc << 6 | value(c);
        }
        acc <<= 6 * pad as u32;
        let decoded = [(acc >> 16) as u8, (acc >> 8) as u8, acc as u8];
        out.extend_from_slice(&decoded[..3 - pad]);
    }
    out
}
