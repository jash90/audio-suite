//! Arbitrary bytes into `ControlFrameDecoder`, in fuzzer-chosen chunks; every
//! complete payload goes through `ControlMessage::decode`, and every decoded
//! message is re-encoded and decoded again. Nothing may panic.

#![no_main]

use bridge_proto::control::ControlMessage;
use bridge_proto::framing::ControlFrameDecoder;
use bridge_proto::media::MediaRemoteAdapterStream;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&split, rest)) = data.split_first() else { return };
    let chunk = usize::from(split).max(1);
    let mut decoder = ControlFrameDecoder::new();
    for piece in rest.chunks(chunk) {
        let Ok(payloads) = decoder.append(piece) else { break };
        for payload in payloads {
            if let Ok(message) = ControlMessage::decode(&payload) {
                let again = ControlMessage::decode(&message.payload());
                assert_eq!(again.as_ref().ok(), Some(&message), "re-encoded message must decode to itself");
            }
        }
    }
    let _ = decoder.pending_bytes();
    // The adapter line parser sees the same bytes.
    let mut stream = MediaRemoteAdapterStream::new();
    for line in rest.split(|&b| b == b'\n') {
        let _ = stream.consume(line);
    }
});
