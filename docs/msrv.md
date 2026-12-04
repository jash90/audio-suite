# Minimum supported Rust version (MSRV)

The floor is declared per crate in `rust-version` and is enforced in CI: the `msrv` job runs
`scripts/check-msrv.sh core` on Linux, macOS and Windows (each OS has platform-only code that
compiles there alone) and `desktop` on macOS. The script reads the floors from the manifests and
runs `cargo +<floor> check --locked --all-targets` with exactly that toolchain. `--locked` matters:
the floor is true for the committed `Cargo.lock`, and a dependency bump that raises it fails the
job. Everything else in CI uses the latest stable.

| Floor | Crates | Why |
| --- | --- | --- |
| 1.89 | the workspace default (`[workspace.package]` in the root `Cargo.toml`): every crate except the three below | `uuid` 1.29 asks for 1.89. `bt-idle` pulls it in through `zbus` on Linux only; on macOS and Windows nothing asks for more than 1.88 (`time` 0.3.55, `plist` 1.10) |
| 1.91 | `suite-ffi` | UniFFI 0.33 pulls `cargo-platform` 0.3.3 into its proc macros (1.91) |
| 1.92 | `suite-desktop` (Tauri) | `tao`, `muda`, `wry`, `tauri-build` ask for 1.92 |
| 1.100 | `suite-desktop-gpui` | `gpui-pre-macros` 0.3.15 calls `str::trim_prefix` (`derive_inspector_reflection.rs`), an API of the library feature `trim_prefix_suffix` ([rust-lang/rust#142312](https://github.com/rust-lang/rust/issues/142312)): unstable through 1.99 (`E0658`), stable from 1.100 |

The workspace used to claim 1.80. That was no longer true: `deranged` 0.5 needs Cargo's
`edition2024` (1.85), and the rest of the lockfile climbed to 1.89 from there. The floors above are
the lowest toolchains for which `cargo check --locked --all-targets` of each group passes today.
(The "1.97" in [reports/m5-gpui-report.md](reports/m5-gpui-report.md) is too low: 1.97.0 and
1.99.0 fail with the error named in the table.)

## Changing a floor

- A dependency update that needs a newer toolchain: raise the `rust-version` of the crates that
  need it in the same change, and update the table. Do not pin the dependency back to hide it
  unless that is cheap.
- The floors are a promise to people building from source, not a goal: nothing should lower a
  dependency version just to keep an old floor.
- Run `scripts/check-msrv.sh core` (any host) or `scripts/check-msrv.sh desktop` (macOS) before
  pushing; it installs the needed toolchains with rustup, minimal profile.
