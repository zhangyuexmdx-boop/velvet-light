# Contributing to Velt

## Engineering Standards

Velt follows the Rust API Guidelines, the Rustonomicon `SAFETY` conventions, Clippy lints, and Effective Rust practices, tailored for lightweight Win32/Direct2D native development:

- **Architecture Boundaries**:
  - `velt-core`: Windows telemetry & process/service/network control (no UI or Win32 windowing).
  - `velt-state`: Pure Rust snapshot store, ring buffers, aggregation, and tree building (no Win32 calls).
  - `velt-win32`: Borderless Win32 window shell, Per-Monitor V2 DPI, IME, tray, and popup menus.
  - `velt-ui`: `taffy` Flexbox layout and Direct2D/DirectWrite `Painter` (hardware-first with software fallback).
  - `velt-app` / `velt-setup`: Desktop binary and standalone installer.
- **No Defensive Bloat**: Do not add speculative fallback layers, duplicate retry loops, or unused trait abstractions. Handle real Windows boundary conditions (`STATUS_INFO_LENGTH_MISMATCH`, `ERROR_ACCESS_DENIED`, exited PIDs, invalid UTF-16) directly and cleanly.
- **Zero Panics on Runtime Data**: Never `.unwrap()` or `.expect()` on Win32/NTSTATUS returns, UTF-16 decoding, or external kernel buffers. Use checked bounds and explicit `Result` or clean defaults.
- **Low Allocations**: Reuse scratch buffers across ticks and keep hot render paths free of per-frame heap allocations.

## Comment & Documentation Rules

- **Crate & Module Docs (`//!`)**: Every crate entry and key module starts with a concise `//!` summary of its responsibility and boundaries.
- **Public API Docs (`///`)**: Document public types and functions with what they do and any non-obvious invariants or failure boundaries. Do not add redundant comments to obvious private code.
- **Keep Comments Fresh**: Remove obsolete stage/migration notes rather than leaving stale context behind.

## `unsafe` Audit Checklist

Every `unsafe` block must be localized and immediately preceded by a concise `// SAFETY:` comment explaining **why** the operation is sound:

1. **Pointers & Slices**: Verify non-null, alignment, initialized length, and lifetime bounds (especially when casting raw kernel/Win32 buffers with `read_unaligned` or `from_raw_parts`).
2. **Win32 Handles & COM**: Confirm handles/interfaces are live, owned or borrowed on the expected thread, and released exactly once (`OwnedHandle` or paired `BeginPaint`/`EndPaint`, `BeginDraw`/`EndDraw`, `GWLP_USERDATA` cleanup in `WM_DESTROY`).
3. **Buffer Sizes**: Confirm `cbSize` / `buf_size` matches the actual allocation and handle `STATUS_INFO_LENGTH_MISMATCH` / `PDH_MORE_DATA` growth before reading.
4. **Callbacks (`extern "system"`)**: Confirm `lparam` user-data pointers outlive the synchronous Win32 call or are reclaimed only in `WM_DESTROY`.

## Local Pre-Commit Workflow

Run all checks locally before committing (and ensure zero warnings):

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -W clippy::undocumented_unsafe_blocks -D warnings
cargo test --workspace
```
