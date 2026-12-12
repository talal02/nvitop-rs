<h1 align="center">nvitop-rs</h1>

<p align="center">
  <b>The interactive NVIDIA GPU process viewer, rewritten in Rust.</b><br>
  A port of <a href="https://github.com/XuehaiPan/nvitop">nvitop</a> in one small native binary: no Python, nothing to install.
</p>

<p align="center">
  <a href="https://github.com/talal02/nvitop-rs/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/talal02/nvitop-rs/actions/workflows/ci.yml/badge.svg"></a>
  <img alt="License: GPL-3.0" src="https://img.shields.io/badge/license-GPL--3.0-blue">
  <img alt="Platforms: Windows and Linux" src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux-informational">
</p>

![The live monitor with two GPUs, MIG instances, history graphs and processes](docs/monitor.png)

## Why

| | | nvitop (Python) | **nvitop-rs** | |
|---|---|---|---|---|
| print one frame (`-1`) | Windows | 1888 ms | **144 ms** | 13x faster |
| | Linux | 331 ms | **123 ms** | 2.7x faster |
| CPU while monitoring (1 s refresh) | Windows | 17.0 % of a core | **1.0 %** | ~17x lighter |
| | Linux | 0.80 % | **0.17 %** | ~5x lighter |
| memory while monitoring | Windows | 63.8 MiB | **31.0 MiB** | half |
| | Linux | 45.6 MiB | **23.0 MiB** | half |
| install | | Python + packages | **one file under 1 MB** | no third-party crates |

<sub>One laptop with a GTX 1650, against nvitop 1.7.2; Linux is Ubuntu on WSL2, where most of a one-shot run is the NVIDIA driver starting up. Times include process start.</sub>

## Features

- **Everything on one screen:** devices, host CPU / memory / swap, and every GPU process, in full or compact layout
- **Live history graphs** for CPU, memory, swap and GPU load
- **Process tools:** tree view, environment viewer, per-process metrics, tag several and interrupt / terminate / kill from a confirmation dialog
- **Keyboard and mouse:** select, scroll, sort by any column
- **Multi-GPU, MIG, NVLink and unified memory** (DGX Spark) aware
- **`nvisel`:** pick free GPUs and print `CUDA_VISIBLE_DEVICES`
- **Prometheus exporter** with `nvitop-exporter`'s metric names, plus its [Grafana dashboard](grafana/)
- **Rust library API** for your own tools

![The signal dialog, with --colorful bars](docs/dialog.png)

![The process tree view](docs/tree.png)

<sub>Screenshots use demo data from the bundled mock driver.</sub>

## Quick start

Download a binary for Windows or Linux (x86_64, arm64) from [Releases](https://github.com/talal02/nvitop-rs/releases) (Linux: Ubuntu 20.04 or newer, or any distro with glibc 2.31+; `chmod +x` it first), or build it:

```bash
git clone https://github.com/talal02/nvitop-rs
cd nvitop-rs
cargo build --release      # binary: target/release/nvitop-rs
```

Only the NVIDIA driver is needed at run time.

```bash
nvitop-rs                          # live monitor (q to quit)
nvitop-rs -1                       # print once and exit
nvitop-rs -m compact               # compact live view
nvitop-rs -o 0 1 -c -u             # GPUs 0 and 1, my compute processes only
nvitop-rs --colorful --light       # gradient bars; light terminal background

nvitop-rs nvisel -n 2 -f 8GiB      # 2 GPUs with at least 8 GiB free
nvitop-rs exporter -p 8000         # http://127.0.0.1:8000/metrics
```

As a library:

```rust
use nvitop_rs::api::{Session, SelectOpts, select_devices};

let mut session = Session::new(None)?;
let frame = session.snapshot();
for gpu in &frame.gpus {
    println!("{}: {:?}% busy", gpu.name, gpu.gpu_util);
}
let ids = select_devices(&frame, None, &SelectOpts { min_free_memory: Some(8 << 30), ..Default::default() });
println!("CUDA_VISIBLE_DEVICES={}", ids.join(","));
```

## Keys

| Key | Action |
|---|---|
| `↑` `↓` `Home` `End` | select a process |
| `Space` | tag it |
| `I` `T` `K` | interrupt / terminate / kill (asks first; click or arrows to choose) |
| `Enter` `e` `t` | metrics / environment / tree view |
| `o` + letter | sort: `n` GPU, `p` PID, `u` user, `g` GPU-MEM, `s` SM, `b` GMBW, `c` CPU, `m` MEM, `t` time (capital reverses) |
| `,` `.` `/` | change sort column / reverse |
| `a` `f` `c` | auto / full / compact layout |
| `h` `q` | help / quit |
| `Alt`+`h` `j` `k` `l` | arrows (`Alt`+`J` `K`: page down / up) |

## Environment variables

| Variable | Effect |
|---|---|
| `NVITOP_MONITOR_MODE` | defaults for the monitor, comma separated: `auto` `full` `compact`, `readonly`, `plain`, `colorful`, `dark`, `light` |
| `NVITOP_GPU_UTILIZATION_THRESHOLDS` | `10,75`: where a GPU turns from light to moderate to heavy |
| `NVITOP_MEMORY_UTILIZATION_THRESHOLDS` | `10,80`: the same for GPU memory |
| `NO_COLOR` / `FORCE_COLOR` | colour of the one-shot output |

## How it stays fast

- NVML is loaded straight from the installed driver; host data comes from Win32 calls or `/proc`, with no third-party crates
- driver start-up, GPU stats and process info are gathered in parallel
- only the processes on a GPU are queried, through cached handles
- slow-changing readings are cached, and only changed lines are redrawn

## Testing

```bash
cargo test --release
tests/smoke.sh       # Linux: end-to-end against a mock driver, no GPU needed
```

Screen layout, `nvisel` results and exporter series were compared side by side with the original nvitop.

## Notes

NVLink, MIG and unified memory are tested against the mock driver, not on real hardware. Exporter TLS and Python
bindings are not included, and there is no macOS build (NVIDIA ships no driver there). On Windows there is no `SIGINT`
and the exporter reports no network or disk I/O; protected processes show `N/A`.

## Credits and license

Based on [nvitop](https://github.com/XuehaiPan/nvitop) by Xuehai Pan. Licensed under [GPL-3.0](COPYING).
