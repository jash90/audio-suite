# M1 report: bridge-proto

Branch `m1-bridge-proto`, HEAD `f5ad9aa` (local, not pushed).

## Gates (on f5ad9aa, clean tree)
- `cargo test --workspace`: 207 passed, 0 failed (70 before M1)
- `cargo clippy --workspace --all-targets -- -D warnings`: 0 warnings
- `scripts/compat-check.sh`: OK (Rust -> fixture and Swift `verify-proto` both ways)
- `scripts/check-targets.sh`: OK; the iOS `bridge-opus` step is skipped (no Xcode), not green
- `cargo fuzz run control_frames`, 600 s: 11.4M runs, 0 crashes, 0 artifacts

## Swift tests -> Rust (BridgeCore @6a854b2)
| Swift file | Swift tests | Rust counterpart |
|---|---|---|
| ControlProtocolTests | 11 | control_protocol.rs (21) |
| MediaControlTests | 14 | media_control.rs (17) |
| MicStreamTests | 13 | mic_stream.rs (16), control_protocol.rs mic_round_trips / mic_version_gating |
| InternetModeTests | 26 | internet_mode.rs (14), quality.rs (10), keepalive.rs, control_protocol.rs internet_fields_round_trip |
| ReceiverSelectionTests | 24 | receiver_selection.rs (25), trust.rs |
| SourceArbiterTests | 12 | source_arbiter.rs (12) |

Not ported: `VoiceOpusTests` (Opus voice CBR, needs libopus in bridge-proto; belongs with bridge-opus).
Out of scope by design: getifaddrs (`InterfaceAddresses`), running the tailscale CLI, system RNG for the name suffix.
New golden suite: swift_proto_compat.rs (9 tests) + `SwiftGolden verify-proto`.

## Golden coverage
36 control messages (all 15 types, floats included) byte-exact both ways; 11 rejections;
6 Swift + 3 Rust keepalives; 4 mic packer traces (22 datagrams) byte-exact + 19 Rust datagrams
decoded by Swift; ladders, encodings, profile presets bit-exact; 120 data-rate cases bit-exact.
Trust, naming, TXT and the state machines: ported unit tests only.

## docs/protocol.md vs Swift (fixed in the doc)
- Keepalive every 20 ms on LAN but 200 ms on WAN; decoder checks only length + magic.
- Mic datagram: plain u16 entry length (no slot/low-rate bits), reserved byte not checked,
  samples per frame only > 0, wrong stream id = malformedEntries, MUTED is datagram-only,
  PCM16 mono little-endian; the "not ported" note was stale.
- Control: nil nowPlaying omits the key (not null); decoder enforces version gating;
  setVolume clamps and rejects non-finite; non-finite float -> empty payload (fatal frame);
  JSON encoding rules (sorted keys, `\/`, Swift float text) were undocumented;
  `v` checked first; a fatal frame drops payloads already completed in the same append.
- Trust: fc00::/7 counts as LAN, IPv4-mapped by its IPv4 part, all of 127/8, 100.64/10
  includes carrier CGNAT, host names refused, brackets and zones handled.
- Discovery: empty device name -> "iPhone"; name is "<device> <suffix>", only the device part trimmed.

## Known minor divergences / unverified
- Unicode sort and lowercase may differ from Swift for non-ASCII names.
- Grapheme trimming of receiver names matches Swift `removeLast()` by design but is not golden-checked
  against Swift (ZWJ emoji / flags / combining marks).
- SourceArbiter keeps a BTreeMap, so iteration order is by key, not by insertion.

## Commits
d662e5b, 317d452, 08a42f6, b188011, aa32e36, 9a3a364, c807222, f5ad9aa
