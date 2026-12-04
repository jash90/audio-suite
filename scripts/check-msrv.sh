#!/usr/bin/env bash
# Checks that the declared `rust-version` floors are true: `cargo check` with exactly that toolchain,
# with the committed Cargo.lock (--locked), so a dependency bump that raises a floor fails here
# instead of on a contributor's machine. The policy is in docs/msrv.md.
#
# Usage: check-msrv.sh [core|desktop]   (default: core)
#   core     the workspace floor (root Cargo.toml) for every crate that builds on all desktop
#            platforms, then suite-ffi at its own floor. Runs on Linux, macOS or Windows.
#   desktop  suite-desktop (Tauri) and suite-desktop-gpui at their floors. macOS only.
set -euo pipefail
cd "$(dirname "$0")/.."
group="${1:-core}"

# The `rust-version = "X.Y"` line of a manifest; fails when it is missing or inherited.
floor() { sed -n 's/^rust-version = "\([0-9.]*\)".*/\1/p' "$1" | head -1; }

check() { # check <manifest> <cargo check arguments...>
  local manifest="$1" version; shift
  version="$(floor "$manifest")"
  [[ -n "$version" ]] || { echo "no literal rust-version in $manifest" >&2; exit 1; }
  echo "== $manifest: rust $version: cargo check $*"
  rustup toolchain install "$version" --profile minimal --no-self-update
  cargo "+$version" check --locked --all-targets "$@"
}

case "$group" in
  core)
    check Cargo.toml --workspace --exclude suite-ffi --exclude suite-desktop --exclude suite-desktop-gpui
    check crates/suite-ffi/Cargo.toml -p suite-ffi
    ;;
  desktop)
    check apps/desktop/Cargo.toml -p suite-desktop
    check apps/desktop-gpui/Cargo.toml -p suite-desktop-gpui
    ;;
  *) echo "usage: $0 [core|desktop]" >&2; exit 2 ;;
esac
