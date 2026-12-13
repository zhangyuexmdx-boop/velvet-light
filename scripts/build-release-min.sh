#!/usr/bin/env bash
set -euo pipefail

TARGET="${1:-x86_64-pc-windows-msvc}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"
case "$TARGET" in
  x86_64-pc-windows-msvc) ARCH=x64 ;;
  aarch64-pc-windows-msvc) ARCH=arm64 ;;
  *) echo 'Unsupported release target' >&2; exit 2 ;;
esac
# The optional size experiment is separate from the pinned stable release.
: "${VELT_NIGHTLY:?Select an installed nightly-YYYY-MM-DD toolchain with rust-src}"
[[ "$VELT_NIGHTLY" =~ ^nightly-[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]
OUT="$(python -c 'from pathlib import Path; import os; print(Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve().as_posix())')"
TAG="$(python -c 'import tomllib; print("v"+tomllib.load(open("Cargo.toml","rb"))["workspace"]["package"]["version"])')"

export RUSTFLAGS="-Zunstable-options -Cpanic=immediate-abort -Zlocation-detail=none -Zfmt-debug=none -Cllvm-args=-enable-ipra --cfg windows_slim_errors -Clink-arg=/OPT:REF -Clink-arg=/OPT:ICF -Clink-arg=/DEBUG:NONE -Clink-arg=/NOCOFFGRPINFO"

build=(cargo "+$VELT_NIGHTLY" build --release --locked --target "$TARGET" --target-dir "$OUT"
  -Z build-std=std,panic_abort -Z build-std-features=optimize_for_size)
"${build[@]}" -p velt-app
DIR="$OUT/$TARGET/release"
