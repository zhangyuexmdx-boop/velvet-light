<div align="center">
  <img src="assets/velt-icon.svg" width="84" height="84" alt="Velvet Light" />
  <h1>Velvet Light</h1>
  <p>A lean, native Windows task manager replacement written in Rust.</p>
  <p>
    <img src="https://img.shields.io/badge/version-1.0.0-4c3f75?style=flat-square" alt="1.0.0" />
    <img src="https://img.shields.io/badge/license-MIT-4b5563?style=flat-square" alt="MIT License" />
    <img src="https://img.shields.io/badge/platform-Windows%2010%20(1703%2B)%20%2F%2011-5b6b9a?style=flat-square" alt="Windows 10 (1703+) / 11" />
    <img src="https://img.shields.io/badge/binary-~1%20MB-4e7f6b?style=flat-square" alt="~1 MB" />
  </p>
</div>

## Screenshots

<p align="center">
  <img src="docs/showcase/performance.png" width="49%" alt="Performance telemetry" />
  <img src="docs/showcase/models.png" width="49%" alt="Local AI model management" />
</p>
<p align="center">
  <img src="docs/showcase/settings-memory.png" width="49%" alt="Settings and memory cleanup" />
  <img src="docs/showcase/settings-monitor.png" width="49%" alt="Monitoring and automation settings" />
</p>

## Overview

Velvet Light is a self-contained task manager for Windows. It renders with Direct2D through a
single small executable, uses a light amethyst-mist palette, and keeps the surface deliberately
narrow: live process control, hardware telemetry, local AI runtime monitoring, startup items, and
one settings page.

## Features

- **Processes** — flat list with live CPU, memory, disk, network and GPU columns; end a task,
  change priority, trim a working set, open the file location, or copy process details.
- **Performance** — CPU, memory, disk, network and GPU cards with live sparklines and per-core CPU
  history.
- **Models** — discovers local AI runtimes and loaded models, estimates VRAM per model, lists
  related projects, and unloads models or stops runtimes without leaving the app.
- **Startup** — enable or disable registry Run entries and startup-folder items non-destructively.
- **Settings** — floating desktop pill and its metrics, sampling and alert thresholds, full-screen
  behavior, memory cleanup, launch at login, default view, always-on-top, hover freeze, and
  hardware acceleration.
- **Task Manager takeover** — first launch offers a one-time elevation prompt that redirects
  `taskmgr.exe` to Velvet Light; a Settings switch can turn it off again.
- **English and Chinese** — English is the default; the language button in the top-right header
  switches the interface instantly and the choice is saved.

## Task Manager takeover

On first launch Velvet Light asks Windows for administrator approval once. Accepting installs an
Image File Execution Options redirect that points `taskmgr.exe` at the executable you just ran, so
there is no separate setup step. Declining or cancelling leaves the registry untouched; the
**Settings → System integration → Take over Task Manager** switch can enable or disable it later,
each time with a UAC prompt.

The redirect survives restarts and Windows updates because it lives in the registry. The command
line equivalents are:

```bat
"C:\Program Files\Velvet Light\VelvetLight.exe" --enable-taskmgr
"C:\Program Files\Velvet Light\VelvetLight.exe" --disable-taskmgr
```

## Install

There is no installer and no auto-updater. Copy `VelvetLight.exe` anywhere and run it; enable
**Launch at login** from Settings if needed. Windows 10 version 1703 or newer and Windows 11 are
supported on x64.

## Build

Requires a current stable Rust toolchain on Windows.

```bash
cargo build --locked --release -p velt-app
cargo test --workspace -- --test-threads=1
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

The release binary is written to `target/release/velt.exe`.

## Measured performance

Same machine and session, three alternating rounds with the window open and idle. File cache was
warm; the native Task Manager was measured by temporarily removing the IFEO redirect and restoring
it immediately afterwards. Values are medians.

| Metric | Windows Task Manager | Velvet Light 1.0.0 | Difference |
| :--- | ---: | ---: | ---: |
| Executable size | 5.23 MB | 1.21 MB | 77% smaller |
| Launch to visible window | 681 ms | 94 ms | 7.2× faster |
| Idle working set (6 s) | 155.1 MB | 82.6 MB | 47% lower |
| Idle private memory (6 s) | 137.1 MB | 104.3 MB | 24% lower |
| Idle CPU, 6 s mean on 36 logical cores | 0.09% | 0.01% | 89% lower |

Read together, the table is one story: the same job at a fraction of the cost. The binary is under
a quarter of Task Manager's size (1.21 MB vs 5.23 MB), the window is up in 94 ms instead of 681 ms
(7.2×), and while idle it holds about half the working set (82.6 MB vs 155.1 MB) with roughly a
ninth of the CPU (0.01% vs 0.09% on 36 logical cores). Private memory is also 24% lower (104.3 MB
vs 137.1 MB).

These numbers describe the measured idle state on this machine; launch timing uses a warm file
cache rather than a cold boot.

## Scope

Velvet Light does not include an installer, updater, system tray icon, global hotkeys, dark theme,
service control, file-lock inspection, or port tooling. It sends no telemetry; local AI monitoring
talks only to loopback endpoints already running on the machine.

## Origin

Velvet Light builds on the original [Velt](https://github.com/XingLingQAQ/Velt) project by
XingLingQAQ, which established the native Direct2D task-manager foundation. The upstream project is
MIT licensed; this release keeps that license and narrows the product to processes, performance,
local AI model monitoring, startup items and a single settings page.

## License

[MIT](LICENSE)
