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

| | nvitop (Python) | **nvitop-rs** | |
|---|---|---|---|
| print one frame (`-1`) | 1321 ms | **91 ms** | 14.6x faster |
| CPU while monitoring (1 s refresh) | 11.0 % of a core | **0.86 %** | ~13x lighter |
| memory while monitoring | 60.8 MiB | **29.6 MiB** | half |
| install | Python + packages | **one ~740 KB file** | zero dependencies on Windows |

<sub>Windows 11, GTX 1650, driver 592.82, against nvitop 1.7.2. Times include process start.</sub>

## Features

- **Everything on one screen:** devices, host CPU / memory / swap, and every GPU process, in full or compact layout
- **Live history graphs** for CPU, memory, swap and GPU load
- **Process tools:** tree view, environment viewer, per-process metrics, tag several and interrupt / terminate / kill
- **Keyboard and mouse:** select, scroll, sort by any column
- **Multi-GPU and MIG** aware
- **`nvisel`:** pick free GPUs and print `CUDA_VISIBLE_DEVICES`
- **Prometheus exporter** with `nvitop-exporter`'s metric names
- **Rust library API** for your own tools

![The process tree view](docs/tree.png)

<sub>Screenshots use demo data from the bundled mock driver.</sub>

## Quick start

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
| `I` `T` `K` | interrupt / terminate / kill (asks first) |
| `Enter` `e` `t` | metrics / environment / tree view |
| `o` + letter | sort: `n` GPU, `p` PID, `u` user, `g` GPU-MEM, `s` SM, `b` GMBW, `c` CPU, `m` MEM, `t` time (capital reverses) |
| `,` `.` `/` | change sort column / reverse |
| `a` `f` `c` | auto / full / compact layout |
| `h` `q` | help / quit |

## How it stays fast

- NVML is loaded straight from the installed driver; Windows host data comes from direct Win32 calls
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

NVLink metrics, exporter TLS and Python bindings are not included. On Windows there is no `SIGINT` and the exporter
reports no network or disk I/O; protected processes show `N/A`.

## Credits and license

Based on [nvitop](https://github.com/XuehaiPan/nvitop) by Xuehai Pan. Licensed under [GPL-3.0](COPYING).
