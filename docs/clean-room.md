# Clean-room record

This file records how the clean-room parts of the suite were written: what
they contain, every source used, and which sources were deliberately not
consulted. Each milestone has its own section. Tags follow
[architecture.md](architecture.md): **[Certain]** read or run during the
work, **[Likely]** general knowledge recalled and not reopened,
**[Derived]** worked out here from first principles.

## M8: `crates/peer-link` (peer handoff)

Branch `m8-peer-link`, from `main` at `3d67947`.

### Rules followed

- Not opened, read, grepped or searched: `docs/feature-matrix.md`; any
  repository, code or documentation of other device-switching tools
  (including any GPL-licensed one); web searches for such code.
- One incidental contact, recorded for completeness: during orientation a
  `wc -l docs/*.md` printed the line count of `docs/feature-matrix.md`
  (154 lines). Nothing else of that file was shown. After that, `docs/` was
  not globbed or grepped recursively.
- No wire compatibility with any existing tool: `peer-link` is a new
  protocol (user decision).

### What was implemented and on what basis

| Item | Where | Basis |
|---|---|---|
| Frame layer (u32 BE length + payload) | reuses `bridge-proto::framing` | this repo [Certain] |
| Record layer: ChaCha20-Poly1305, per-direction key and IV, sequence-number nonce XOR IV | `src/session.rs` | RFC 8439 (AEAD); RFC 8446 section 5.3 (nonce construction) [Likely, recalled]; `chacha20poly1305` 0.10 crate API [Certain] |
| Key derivation for confirmation, pairing key, session keys | `src/pairing.rs`, `src/session.rs` | RFC 5869 HKDF [Likely, recalled]; `hkdf` 0.12 crate API [Certain] |
| Pairing PAKE | `src/pairing.rs` | SPAKE2, Abdalla and Pointcheval 2005, and RFC 9382 (key confirmation recommendation) [Likely, recalled]; `spake2` 0.4.0 crate source and README [Certain] |
| Constant-time MAC check | `src/pairing.rs` | `hmac` 0.12 `verify_slice` [Certain] |
| One-time code, single use, expiry | `src/pairing.rs` | [Derived] from the one-guess-per-run property the `spake2` README states |
| Handoff state machine, timeouts, rollback, tie-break | `src/handoff.rs` | [Derived], written out in `docs/m8-spec.md` section 6 |
| Device control trait and IOBluetooth adapter | `src/device.rs`, `src/macos/bluetooth.rs` | Apple IOBluetooth public headers as mirrored, with Apple's doc comments, in `objc2-io-bluetooth` 0.3.2 (`IOBluetoothDevice.rs`, `IOBluetoothDevicePair.rs`) [Certain] |
| Device kind from Class of Device major class | `src/device.rs` | Bluetooth SIG Assigned Numbers, Baseband (Class of Device) [Likely, recalled] |
| HID reconnect behaviour (reasoning only, no code) | `docs/m8-spec.md` 2.3 | Bluetooth SIG HID Profile 1.1, SDP attributes `HIDReconnectInitiate`, `HIDVirtualCable` [Likely, recalled] |
| Keychain store | `src/macos/keychain.rs` | Apple Security framework (generic password items) through `security-framework` 3.7.0 crate source (`passwords.rs`, `item.rs`) [Certain] |
| Bonjour advertise/browse | CLI over `discovery` crate | this repo [Certain]; RFC 6763 (DNS-SD) [Likely]; RFC 6335 15-character service name limit [Likely, recalled; name length counted] |

### Sources

1. `spake2` 0.4.0 (RustCrypto PAKEs), crate source and README, read from the
   local cargo registry. [Certain] The README claims compatibility with its
   author's Python implementation, does not claim RFC 9382 conformance, and
   warns that the crate has never been independently audited.
2. `objc2-io-bluetooth` 0.3.2, generated bindings with Apple's header doc
   comments for `IOBluetoothDevice` and `IOBluetoothDevicePair`. [Certain]
3. `security-framework` 3.7.0, `src/passwords.rs`, `src/item.rs`. [Certain]
4. `chacha20poly1305` 0.10, `hkdf` 0.12, `hmac` 0.12, `sha2` 0.10 crate
   APIs. [Certain]
5. Apple Support, "If you can't connect your Magic Keyboard, Magic Mouse or
   Magic Trackpad to your Mac" (support.apple.com/102498), and "Connect
   accessories to your MacBook Air" (Mac User Guide): pairing a Magic
   accessory with its cable, switching it off and on. Seen as search-result
   summaries on support.apple.com only. [Certain that they say this]
6. RFC 8439, RFC 8446 section 5.3, RFC 5869, RFC 9382, RFC 6335, RFC 6763;
   Bluetooth SIG HID Profile 1.1 and Assigned Numbers. Recalled, not
   reopened. [Likely]
7. This repository: `docs/architecture.md`, `docs/protocol.md` (not used
   for content), `docs/reports/m1-report.md` (format),
   `crates/bridge-proto/src/framing.rs`, `crates/discovery`, `apps/cli`.
   [Certain]
