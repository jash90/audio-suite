#!/usr/bin/env bash
# Runs the native GPUI window (suite-desktop-gpui) for development.
#
# Usage: run-desktop-gpui.sh [--live] [--background] [-- cargo args]
#   default       the demo backend: no audio device, no network, no files written
#   --live        the real engine and settings (quit the Audio Suite tray app first:
#                 both would claim the same Bonjour name, ports and settings file)
#   --background  start in the menu bar only; open the window from the tray icon
#
# GPUI needs Rust 1.100 or newer, more than the workspace MSRV (see
# apps/desktop-gpui/Cargo.toml); RUSTUP_TOOLCHAIN picks another toolchain.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "$(uname)" != Darwin ]]; then
  echo "suite-desktop-gpui runs on macOS only" >&2
  exit 1
fi
mode=(--demo)
app_args=()
cargo_args=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --live) mode=() ;;
    --background) app_args+=(--background) ;;
    --) shift; cargo_args=("$@"); break ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done
if ! rustc --version | awk '{split($2, v, "."); exit !(v[1] > 1 || v[2] >= 100)}'; then
  echo "suite-desktop-gpui needs Rust 1.100 or newer; rustc is $(rustc --version | awk '{print $2}')." >&2
  echo "Run 'rustup update stable', or set RUSTUP_TOOLCHAIN to a newer installed toolchain." >&2
  exit 1
fi
exec cargo run -p suite-desktop-gpui "${cargo_args[@]}" -- "${mode[@]}" "${app_args[@]}"
