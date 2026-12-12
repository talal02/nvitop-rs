//! nvitop-rs: a Rust port of nvitop (https://github.com/XuehaiPan/nvitop), GPL-3.0.
mod fmt;
mod host;
mod nvml;
mod term;
mod ui;

use fmt::*;
use nvml::{Dev, Nvml};
use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Gpu {
    pub idx: u32,
    pub name: String,
    pub bus: String,
    pub model: String, // WDDM/TCC on Windows, persistence mode elsewhere
    pub display: String,
    pub pstate: String,
    pub ecc: String,
    pub compute: String,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    pub gpu_util: Option<u32>,
    pub mem_util: Option<u32>,
    pub sm_clk: Option<u32>,
    pub mem_clk: Option<u32>,
    pub fan: Option<u32>,
    pub temp: Option<u32>,
    pub power: Option<u32>,
    pub limit: Option<u32>,
}

pub struct Proc {
    pub dev: u32,
    pub pid: u32,
    pub ty: &'static str,
    pub mem: Option<u64>,
    pub sm: Option<u32>,
    pub mem_util: Option<u32>,
    pub user: String,
    pub cpu: f64,
    pub mem_pct: f64,
    pub secs: Option<u64>,
    pub command: String,
    pub noperm: bool,
    pub gone: bool,
}

pub struct Frame {
    pub gpus: Vec<Gpu>,
    pub procs: Vec<Proc>,
    pub cpu: f64,
    pub mem_pct: f64,
    pub mem_used: u64,
    pub swap_pct: f64,
    pub uptime: u64,
}

pub struct Ctx {
    pub driver: String,
    pub cuda: String,
    pub user: String,
    pub hostname: String,
}

/// Static fields (name, bus id, driver model) are read once; "slow" ones (fan, temperature, P-state, ...) every
/// few seconds like nvitop's 5 s cache; only memory, utilisation, clocks and power are queried on every tick.
fn snapshot(nv: &Nvml, idx: u32, h: Dev, old: Option<&Gpu>, slow: bool) -> Gpu {
    let first = old.is_none();
    let mut g = old.cloned().unwrap_or_else(|| {
        let name = nv.name(h).unwrap_or_else(|| NA.into());
        let model = if cfg!(windows) {
            match nv.driver_model(h) {
                Some(0) => "WDDM",
                Some(1) => "TCC",
                Some(2) => "MCDM",
                _ => NA,
            }
        } else {
            match nv.persistence(h) {
                Some(0) => "Off",
                Some(1) => "On",
                _ => NA,
            }
        };
        Gpu {
            idx,
            name: cut_string(name.strip_prefix("NVIDIA ").unwrap_or(&name), 19, "..", true),
            bus: nv.bus_id(h).unwrap_or_else(|| NA.into()),
            model: model.into(),
            display: NA.into(),
            pstate: NA.into(),
            ecc: NA.into(),
            compute: NA.into(),
            mem_used: None,
            mem_total: None,
            gpu_util: None,
            mem_util: None,
            sm_clk: None,
            mem_clk: None,
            fan: None,
            temp: None,
            power: None,
            limit: None,
        }
    });
    if first || slow {
        g.display = match nv.display_active(h) {
            Some(0) => "Off",
            Some(1) => "On",
            _ => NA,
        }
        .into();
        g.pstate = nv.pstate(h).map_or(NA.into(), |p| format!("P{p}"));
        g.ecc = nv.ecc_uncorrected_volatile(h).map_or(NA.into(), |e| e.to_string());
        g.compute = match nv.compute_mode(h) {
            Some(0) => "Default",
            Some(1) => "E. Thread",
            Some(2) => "Prohibited",
            Some(3) => "E. Process",
            _ => NA,
        }
        .into();
        g.fan = nv.fan(h);
        g.temp = nv.temp(h);
        g.limit = nv.power_limit(h);
    }
    let mem = nv.memory(h);
    let rates = nv.rates(h);
    g.mem_used = mem.map(|m| m.used);
    g.mem_total = mem.map(|m| m.total);
    g.gpu_util = rates.map(|r| r.gpu);
    g.mem_util = rates.map(|r| r.memory);
    g.sm_clk = nv.clock(h, 1);
    g.mem_clk = nv.clock(h, 2);
    g.power = nv.power(h);
    g
}

/// Everything one refresh needs. GPU stats, NVML process lists and host process info are independent
/// slow syscalls, so the GPU snapshot runs on its own thread while the main thread does the process side.
/// `prev` is the previous frame's GPUs (for the caches); `slow` says whether to refresh the slow-changing fields now.
fn collect(nv: &Nvml, devs: &[(u32, Dev)], hs: &mut host::Host, cpu: f64, prev: &[Gpu], slow: bool) -> Frame {
    std::thread::scope(|s| {
        let gpus_job = s.spawn(|| devs.iter().enumerate().map(|(k, &(i, h))| snapshot(nv, i, h, prev.get(k), slow)).collect::<Vec<Gpu>>());
        let procs = gather_procs(nv, devs, hs);
        let (mem_used, mem_pct, swap_pct, uptime) = hs.memory();
        Frame { gpus: gpus_job.join().expect("gpu snapshot thread"), procs, cpu, mem_pct, mem_used, swap_pct, uptime }
    })
}

fn gather_procs(nv: &Nvml, devs: &[(u32, Dev)], hs: &mut host::Host) -> Vec<Proc> {
    // (dev, pid, type flags, gpu mem, sm util, mem util)
    let mut raw: Vec<(u32, u32, u8, Option<u64>, Option<u32>, Option<u32>)> = Vec::new();
    for &(di, h) in devs {
        let start = raw.len();
        let mut found_na = false;
        for (flag, list) in [(1u8, nv.compute_procs(h)), (2u8, nv.graphics_procs(h))] {
            for p in list {
                let mem = (p.used != u64::MAX).then_some(p.used);
                found_na |= mem.is_none();
                match raw[start..].iter_mut().find(|e| e.1 == p.pid) {
                    Some(e) => e.2 |= flag,
                    None => raw.push((di, p.pid, flag, mem, None, None)),
                }
            }
        }
        if raw.len() > start {
            let since = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as u64)
                .saturating_sub(1_000_000);
            let mut samples = nv.proc_util(h, since);
            samples.sort_by_key(|s| s.ts);
            for s in &samples {
                if let Some(e) = raw[start..].iter_mut().find(|e| e.1 == s.pid) {
                    e.4 = Some(s.sm);
                    e.5 = Some(s.mem);
                }
            }
            if !found_na {
                for e in &mut raw[start..] {
                    if !samples.iter().any(|s| s.pid == e.1) {
                        (e.4, e.5) = (Some(0), Some(0));
                    }
                }
            }
        }
    }
    let pids: Vec<u32> = raw.iter().map(|e| e.1).collect();
    hs.refresh(&pids);
    let mut procs: Vec<Proc> = raw
        .into_iter()
        .map(|(dev, pid, flags, mem, sm, mem_util)| {
            let info = hs.process(pid);
            Proc {
                dev,
                pid,
                ty: match flags {
                    3 => "X",
                    1 => "C",
                    2 => "G",
                    _ => NA,
                },
                mem,
                sm,
                mem_util,
                user: info.as_ref().map_or(NA.into(), |i| i.user.clone()),
                cpu: info.as_ref().map_or(0.0, |i| i.cpu),
                mem_pct: info.as_ref().map_or(0.0, |i| i.mem_pct),
                secs: info.as_ref().and_then(|i| i.secs),
                command: info.as_ref().map_or("No Such Process".into(), |i| i.command.clone()),
                noperm: info.as_ref().is_some_and(|i| i.noperm),
                gone: info.is_none(),
            }
        })
        .collect();
    procs.sort_by(|a, b| (a.dev, a.gone, &a.user, a.pid).cmp(&(b.dev, b.gone, &b.user, b.pid)));
    procs
}

struct Args {
    once: bool,
    monitor: bool,
    interval: f64,
    ascii: bool,
    force_color: bool,
    width: Option<usize>,
    bench: Option<u32>,
}

fn parse_args() -> Args {
    let mut a = Args { once: false, monitor: false, interval: 1.0, ascii: false, force_color: false, width: None, bench: None };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-1" | "--once" => a.once = true,
            "-m" | "--monitor" => a.monitor = true,
            "-U" | "--no-unicode" | "--ascii" => a.ascii = true,
            "--force-color" => a.force_color = true,
            "--bench" => a.bench = it.next().and_then(|v| v.parse().ok()), // refresh N frames without drawing; prints ms/frame
            "--width" => a.width = it.next().and_then(|v| v.parse().ok()), // force the panel width (testing aid)
            "--interval" => a.interval = it.next().and_then(|v| v.parse().ok()).filter(|v: &f64| *v > 0.0).unwrap_or(1.0),
            "-V" | "--version" => {
                println!("nvitop-rs {} (port of nvitop 1.7.2)", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("usage: nvitop-rs [-1|--once | -m|--monitor] [--interval SEC] [-U|--no-unicode] [--force-color]");
                println!("  -1, --once       print one frame and exit (default when stdout is not a terminal)");
                println!("  -m, --monitor    live view; press q to quit (default on a terminal)");
                std::process::exit(0);
            }
            other => {
                eprintln!("nvitop-rs: unknown option {other}");
                std::process::exit(2);
            }
        }
    }
    a
}

fn main() {
    let t0 = Instant::now();
    let args = parse_args();
    let tty = std::io::stdout().is_terminal();
    term::init_output();
    let cpu0 = host::cpu_sample();
    // Building the host side (user list, hostname) overlaps with the ~40 ms NVML driver initialisation.
    let host_job = std::thread::spawn(|| (host::Host::new(), host::hostname()));
    let nv = match Nvml::init() {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nvitop-rs: {e}");
            std::process::exit(1);
        }
    };
    let monitor = args.monitor || (!args.once && tty);
    let (devs, mut hs, ctx, frame) = std::thread::scope(|s| {
        // nvmlSystemGetCudaDriverVersion alone takes ~20 ms (it loads the CUDA driver): keep it off the critical path.
        let versions = s.spawn(|| (nv.driver_version(), nv.cuda_version()));
        let devs: Vec<(u32, Dev)> = (0..nv.device_count()).filter_map(|i| nv.device(i).map(|h| (i, h))).collect();
        let (mut hs, hostname) = host_job.join().expect("host thread");
        // The live monitor takes its own first frame; one-shot mode needs it now.
        let frame = (!monitor).then(|| collect(&nv, &devs, &mut hs, 0.0, &[], true));
        let (driver, cuda) = versions.join().expect("version thread");
        let ctx = Ctx {
            driver: driver.unwrap_or_else(|| NA.into()),
            cuda: cuda.unwrap_or_else(|| NA.into()),
            user: host::username(),
            hostname,
        };
        (devs, hs, ctx, frame)
    });

    if let Some(n) = args.bench {
        let t = Instant::now();
        let mut prev: Vec<Gpu> = Vec::new();
        for k in 0..n {
            let f = collect(&nv, &devs, &mut hs, 0.0, &prev, k % 5 == 0);
            std::hint::black_box(ui::render(&f, &ctx, 120, false, &ui::UiState::default()));
            prev = f.gpus;
        }
        eprintln!("{:.2} ms/frame", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
        return;
    }
    if monitor {
        ui::monitor(&nv, &devs, &ctx, &mut hs, args.interval, args.ascii, cpu0);
        return;
    }
    let mut frame = frame.expect("one-shot frame");
    // Give the CPU meter a short window to measure over (normally already elapsed by the work above).
    if let Some(rest) = Duration::from_millis(30).checked_sub(t0.elapsed()) {
        std::thread::sleep(rest);
    }
    frame.cpu = host::cpu_percent(cpu0, host::cpu_sample());
    let width = if let Some(w) = args.width { w.max(79) } else if tty { term::size().map_or(79, |(w, _)| (w as usize).clamp(79, 140)) } else { 79 };
    let color = tty || args.force_color;
    let lines = ui::render(&frame, &ctx, width, color, &ui::UiState::default()).0;
    let lines = if args.ascii { lines.iter().map(|l| ascii(l)).collect() } else { lines };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", lines.join("\n"));
    let _ = out.flush();
    // Skip nvmlShutdown / destructors: the OS reclaims everything and shutdown costs milliseconds.
    std::process::exit(0);
}
