# nvitop-rs

A Rust port of [nvitop](https://github.com/XuehaiPan/nvitop) (GPL-3.0), the interactive NVIDIA GPU process viewer.
Layout, number formatting and colour thresholds are ported from nvitop 1.7.2; NVML is loaded at runtime from the
installed driver (`nvml.dll` / `libnvidia-ml.so.1`), so there is nothing to install besides the binary.

```powershell
nvitop-rs            # live monitor on a terminal (q / Esc / Ctrl-C to quit), one-shot when piped
nvitop-rs -1         # print one frame and exit
nvitop-rs -m --interval 2 -U     # live, 2 s refresh, ASCII borders
```

## Build

```powershell
cargo build --release      # -> target/release/nvitop-rs.exe (needs a Rust toolchain + a linker)
cargo test                 # formatting helpers, command-line splitting
```

## Results

Measured on Windows 11, GTX 1650 (WDDM), driver 592.82, Python nvitop 1.7.2. Wall time includes process start; 22 interleaved runs, median.

| | nvitop (Python) | nvitop-rs |
|---|---|---|
| `-1` one-shot | 1161 ms | **79 ms** (14.7x; `nvidia-smi` is ~110 ms) |
| live monitor, 1 s refresh | 9.5 % of a core, 61 MiB RSS | **0.6 %**, 29 MiB RSS |
| binary | Python + 20 packages | **498 KB**, no dependencies on Windows |

Run-to-run noise on a busy desktop is large (8x to 15x seen across sessions); the empty-process floor on this machine is ~25 ms.
Output matches Python nvitop line for line except live values, the version label and the `SM% GMBW%` header wording.

## Dependency audit

The first version used `sysinfo`, `crossterm`, `chrono` and `libloading` (about 36 crates in the Windows build, 600 KB, ~83 ms).
Each was replaced on Windows by a few dozen lines of direct Win32, with no loss of behaviour:

| Was | Now | Why it is safe |
|---|---|---|
| `sysinfo` | `host_win.rs`: `GetProcessTimes`, `K32GetProcessMemoryInfo`, `NtQueryInformationProcess` (command line), `OpenProcessToken` + `LookupAccountSidW` (owner), `GlobalMemoryStatusEx` | we only ever read a handful of PIDs, so the generic process-table crate was mostly overhead; one cached handle per PID now serves every field |
| `crossterm` | `term.rs`: console mode + `ReadConsoleInputW`, ANSI escapes for drawing | only raw mode, alt screen, size and 9 keys were used |
| `chrono` | `GetLocalTime` | one `%a %b %d %H:%M:%S %Y` line |
| `libloading` | 35-line `dlopen` shim in `nvml.rs` | only loads one library |

Linux / macOS keep `sysinfo`, `crossterm` and `chrono` (`host_unix.rs`, `term.rs`). That path type-checks but has not been run.

Tried and rejected: `nvmlInitWithFlags(NO_ATTACH)` looked 13 ms faster but makes NVML report zero devices.

## Why it is fast

- one small native binary, no interpreter / import time
- NVML init, the CUDA-version query (~20 ms alone), GPU stats and per-process host info run in parallel at startup
- only the PIDs NVML reports are queried (never the whole process table); known PIDs are polled through a cached
  process handle (two syscalls), the expensive command-line / owner lookup happens once per PID
- slow-changing NVML fields (fan, temperature, P-state, ...) refresh every 5 s, like nvitop's cache; the live view
  repaints only rows that changed

## Keys (live monitor)

`Up/Down/PageUp/PageDown/Home/End` select a process, `Esc` clears, `n p u g s b c m t` sort by ID/PID/USER/GPU-MEM/SM/GMBW/CPU/MEM/TIME,
`,` `.` cycle the order, `/` reverses, `T` terminate / `K` kill the selected process (asks `y` to confirm), `q` or Ctrl-C quits.
On Windows both `T` and `K` call TerminateProcess; elsewhere they send SIGTERM / SIGKILL.

## Not ported (yet)

Process tree view, filter keys, interrupt (`I`), compact mode, mouse, metrics/history graphs,
MIG devices, `nvisel`, the Python library API and the Prometheus exporter. Windows has no load average (shown as 0.00,
like psutil). Protected processes show `N/A` start time and `0.0` CPU/memory.

Hidden test flags: `--width N` (force panel width), `--bench N` (refresh N frames, print ms/frame).
