//! Frames on the TCP stream: the `bridge-proto` length-prefixed framing
//! (`docs/m8-spec.md`, section 4.1) with a tighter payload limit.

use bridge_proto::framing::{encode_frame, ControlFrameDecoder};

use crate::Error;

/// Largest record `peer-link` accepts or sends.
pub const MAX_RECORD_BYTES: usize = 16 * 1024;

/// One wire frame around a record.
pub fn frame(record: &[u8]) -> Vec<u8> {
    encode_frame(record)
}

/// Splits the byte stream into records. After an error the connection
/// must be closed (the `bridge-proto` decoder keeps failing, and records
/// completed in the same call are dropped).
#[derive(Default)]
pub struct FrameDecoder {
    inner: ControlFrameDecoder,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
        let records = self.inner.append(bytes).map_err(|_| Error::Malformed("bad frame length"))?;
        if records.iter().any(|r| r.len() > MAX_RECORD_BYTES) {
            return Err(Error::Malformed("record too large"));
        }
        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_split_across_reads() {
        let mut wire = frame(b"one");
        wire.extend(frame(b"two"));
        let mut d = FrameDecoder::new();
        assert!(d.push(&wire[..5]).unwrap().is_empty());
        assert_eq!(d.push(&wire[5..]).unwrap(), vec![b"one".to_vec(), b"two".to_vec()]);
    }

    #[test]
    fn oversized_and_empty_frames_are_fatal() {
        let mut d = FrameDecoder::new();
        assert!(d.push(&frame(&vec![0u8; MAX_RECORD_BYTES + 1])).is_err());
        let mut d = FrameDecoder::new();
        assert!(d.push(&[0, 0, 0, 0]).is_err());
        let mut d = FrameDecoder::new();
        assert!(d.push(&[0xff, 0xff, 0xff, 0xff]).is_err());
    }
}
