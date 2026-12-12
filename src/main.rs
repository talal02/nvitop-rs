//! nvitop-rs CLI: the monitor (`nvitop-rs`), device selection (`nvitop-rs nvisel`) and the Prometheus exporter (`nvitop-rs exporter`).
use nvitop_rs::api::Session;
use nvitop_rs::collect::{self, Ctx, Filters, Opts as CollectOpts};
use nvitop_rs::fmt::*;
use nvitop_rs::monitor::{self, Config};
use nvitop_rs::nvml::Nvml;
use nvitop_rs::select::{human2bytes, select_devices, SelectOpts};
use nvitop_rs::ui::{self, Mode};
use nvitop_rs::{exporter, host, term};
use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

const VERSION: &str = concat!("nvitop-rs ", env!("CARGO_PKG_VERSION"), " (port of nvitop 1.7.2)");

fn die(msg: &str) -> ! {
    eprintln!("nvitop-rs: {msg}");
    std::process::exit(2);
}

/// Values after a flag, up to the next one (`-p 1 2 3`).
fn many(it: &mut std::iter::Peekable<std::vec::IntoIter<String>>) -> Vec<String> {
    let mut v = Vec::new();
    while let Some(n) = it.peek() {
        if n.starts_with('-') && n.len() > 1 && n.parse::<f64>().is_err() {
            break;
        }
        v.push(it.next().unwrap());
    }
    v
}

fn one<T: std::str::FromStr>(it: &mut impl Iterator<Item = String>, flag: &str) -> T {
    it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| die(&format!("invalid or missing value for {flag}")))
}

fn nums<T: std::str::FromStr>(v: Vec<String>, flag: &str) -> Vec<T> {
    v.iter().map(|s| s.parse().unwrap_or_else(|_| die(&format!("invalid value {s:?} for {flag}")))).collect()
}

fn env_thresholds(name: &str) -> Option<(u32, u32)> {
    let v = std::env::var(name).ok()?;
    let (a, b) = v.split_once(',')?;
    let (a, b): (u32, u32) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (a > 0 && b < 100 && a < b).then_some((a, b))
}

const HELP: &str = "usage: nvitop-rs [-h] [-V] [-1 | -m [{auto,full,compact}]] [--interval SEC] [--readonly] [-U]
                 [--force-color] [--colorful] [--light]
                 [--gpu-util-thresh th1 th2] [--mem-util-thresh th1 th2]
                 [-o [IDX ...]] [-ov] [-c] [-C] [-g] [-G] [-u [USER ...]] [-p PID [PID ...]]
       nvitop-rs nvisel   [-i [CVD]] [-c N] [-C N] [-n N] [-f SIZE] [-t SIZE] [-G RATE] [-M RATE]
                          [--tolerance TOL] [-O {index,uuid}] [-s SEP | --newline | -0] [-S]
                          [--account-as-free [USER ...]]
       nvitop-rs exporter [-H HOSTNAME] [-B ADDR] [-p PORT] [--interval SEC]

  -1, --once            print one frame and exit (default when stdout is not a terminal)
  -m, --monitor [MODE]  live view (default on a terminal); MODE is auto, full or compact
  --interval SEC        refresh period of the live view (default 2, minimum 0.25)
  --readonly            disable the signal keys (I, T, K)
  -o/--only IDX...      show only these devices;  -ov/--only-visible: those in CUDA_VISIBLE_DEVICES
  -c/-C, -g/-G          only processes with compute / only compute / graphics / only graphics contexts
  -u [USER...]          only processes of these users (default: you);  -p PID...: only these PIDs
  --gpu-util-thresh, --mem-util-thresh   loading-intensity thresholds (default 10 75 / 10 80)
  --colorful            spectrum-like bar charts and graphs;  --light: readable highlights on light terminals
environment:
  NVITOP_MONITOR_MODE   comma list of auto|full|compact, readonly, colorful|plain, light|dark
  NVITOP_GPU_UTILIZATION_THRESHOLDS, NVITOP_MEMORY_UTILIZATION_THRESHOLDS   e.g. 10,75
  NO_COLOR, FORCE_COLOR  colour of the one-shot output
";

struct Args {
    once: bool,
    monitor: Option<Option<Mode>>,
    interval: f64,
    ascii: bool,
    force_color: bool,
    readonly: bool,
    colorful: bool,
    light: bool,
    only: Option<Vec<u32>>,
    only_visible: bool,
    filters: Filters,
    width: Option<usize>,
    bench: Option<u32>,
    gpu_th: (u32, u32),
    mem_th: (u32, u32),
}

fn parse_args(raw: Vec<String>) -> Args {
    let mut a = Args { once: false, monitor: None, interval: 2.0, ascii: false, force_color: false, readonly: false, colorful: false, light: false, only: None, only_visible: false, filters: Filters::default(), width: None, bench: None, gpu_th: env_thresholds("NVITOP_GPU_UTILIZATION_THRESHOLDS").unwrap_or((10, 75)), mem_th: env_thresholds("NVITOP_MEMORY_UTILIZATION_THRESHOLDS").unwrap_or((10, 80)) };
    let mut it = raw.into_iter().peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-1" | "--once" => a.once = true,
            "-m" | "--monitor" => {
                // without a mode word, NVITOP_MONITOR_MODE decides
                a.monitor = Some(match it.peek().map(String::as_str) {
                    Some("full") => Some(Mode::Full),
                    Some("compact") => Some(Mode::Compact),
                    Some("auto") => Some(Mode::Auto),
                    _ => None,
                });
                if matches!(it.peek().map(String::as_str), Some("full" | "compact" | "auto")) {
                    it.next();
                }
            }
            "-U" | "--no-unicode" | "--ascii" => a.ascii = true,
            "--force-color" => a.force_color = true,
            "--colorful" => a.colorful = true,
            "--light" => a.light = true,
            "--readonly" => a.readonly = true,
            "--interval" => a.interval = one::<f64>(&mut it, "--interval").max(0.25),
            "--gpu-util-thresh" | "--mem-util-thresh" => {
                let v: Vec<u32> = nums(many(&mut it), &arg);
                if v.len() != 2 || v[0] >= v[1] || v[1] > 100 {
                    die(&format!("{arg} takes two increasing percentages"));
                }
                if arg == "--gpu-util-thresh" { a.gpu_th = (v[0], v[1]) } else { a.mem_th = (v[0], v[1]) }
            }
            "-o" | "--only" => a.only = Some(nums(many(&mut it), &arg)),
            "-ov" | "--only-visible" => a.only_visible = true,
            "-c" | "--compute" => a.filters.compute = true,
            "-C" | "--only-compute" => a.filters.only_compute = true,
            "-g" | "--graphics" => a.filters.graphics = true,
            "-G" | "--only-graphics" => a.filters.only_graphics = true,
            "-u" | "--user" => {
                let mut u = many(&mut it);
                if u.is_empty() {
                    u.push(host::username());
                }
                a.filters.users = Some(u);
            }
            "-p" | "--pid" => a.filters.pids = Some(nums(many(&mut it), &arg)),
            "--bench" => a.bench = Some(one(&mut it, "--bench")), // refresh N frames without drawing; prints ms/frame
            "--width" => a.width = Some(one(&mut it, "--width")), // force the panel width (testing aid)
            "-V" | "--version" => {
                println!("{VERSION}");
                std::process::exit(0);
            }
            "-h" | "--help" => {
                print!("{HELP}");
                std::process::exit(0);
            }
            other => die(&format!("unknown option {other} (try --help)")),
        }
    }
    a
}

fn nvml_or_exit() -> Nvml {
    Nvml::init().unwrap_or_else(|e| {
        eprintln!("nvitop-rs: {e}");
        std::process::exit(1);
    })
}

fn main() {
    let mut raw: Vec<String> = std::env::args().skip(1).collect();
    match raw.first().map(String::as_str) {
        Some("nvisel") => return nvisel(raw.split_off(1)),
        Some("exporter") => return run_exporter(raw.split_off(1)),
        _ => {}
    }
    let t0 = Instant::now();
    let mut args = parse_args(raw);
    ui::set_thresholds(args.gpu_th, args.mem_th);
    // NVITOP_MONITOR_MODE supplies defaults; command-line flags win.
    let env_mode = std::env::var("NVITOP_MONITOR_MODE").unwrap_or_default().to_lowercase();
    let in_env = |w: &str| env_mode.split(',').any(|t| t.trim() == w);
    args.readonly |= in_env("readonly");
    let env_layout = match (in_env("auto"), in_env("full"), in_env("compact")) {
        (false, true, false) => Mode::Full,
        (false, false, true) => Mode::Compact,
        _ => Mode::Auto,
    };
    let tty = std::io::stdout().is_terminal();
    let color = args.force_color || std::env::var_os("FORCE_COLOR").is_some() || (tty && std::env::var_os("NO_COLOR").is_none());
    term::init_output();
    let cpu0 = host::cpu_sample();
    // Building the host side (user list, hostname) overlaps with the ~40 ms NVML driver initialisation.
    let host_job = std::thread::spawn(|| (host::Host::new(), host::hostname()));
    let nv = nvml_or_exit();
    let monitor = args.monitor.is_some() || (!args.once && tty && args.bench.is_none());
    let only: Option<Vec<u32>> = match (&args.only, args.only_visible) {
        (_, true) => Some(collect::cuda_visible(&nv, &std::env::var("CUDA_VISIBLE_DEVICES").unwrap_or_else(|_| (0..nv.device_count()).map(|i| i.to_string()).collect::<Vec<_>>().join(",")))),
        (o, false) => o.clone(),
    };
    let filters = args.filters.clone();
    let (devs, mut hs, ctx, frame) = std::thread::scope(|s| {
        // nvmlSystemGetCudaDriverVersion alone takes ~20 ms (it loads the CUDA driver): keep it off the critical path.
        let versions = s.spawn(|| (nv.driver_version(), nv.cuda_version()));
        let devs = collect::discover(&nv, only.as_deref());
        let (mut hs, hostname) = host_job.join().expect("host thread");
        // The live monitor takes its own first frame; one-shot mode needs it now.
        let frame = (!monitor).then(|| collect::collect(&nv, &devs, &mut hs, 0.0, &[], CollectOpts { slow: true, extras: false }, &filters));
        let (driver, cuda) = versions.join().expect("version thread");
        let ctx = Ctx { driver: driver.unwrap_or_else(|| NA.into()), cuda: cuda.unwrap_or_else(|| NA.into()), user: host::username(), hostname };
        (devs, hs, ctx, frame)
    });

    if let Some(n) = args.bench {
        let t = Instant::now();
        let mut prev = Vec::new();
        for k in 0..n {
            let f = collect::collect(&nv, &devs, &mut hs, 0.0, &prev, CollectOpts { slow: k % 5 == 0, extras: false }, &filters);
            std::hint::black_box(ui::render_once(&f, &ctx, 120, false));
            prev = f.gpus;
        }
        eprintln!("{:.2} ms/frame", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
        return;
    }
    if monitor {
        ui::set_theme(args.colorful || (in_env("colorful") && !in_env("plain")), args.light || (in_env("light") && !in_env("dark")));
        let mode = args.monitor.flatten().unwrap_or(env_layout);
        let cfg = Config { interval: args.interval, ascii: args.ascii, readonly: args.readonly, mode, filters };
        monitor::run(&nv, &devs, &ctx, &mut hs, cfg, cpu0);
        return;
    }
    let mut frame = frame.expect("one-shot frame");
    // Give the CPU meter a short window to measure over (normally already elapsed by the work above).
    if let Some(rest) = Duration::from_millis(30).checked_sub(t0.elapsed()) {
        std::thread::sleep(rest);
    }
    frame.cpu = host::cpu_percent(cpu0, host::cpu_sample());
    let width = if let Some(w) = args.width.take() { w.max(79) } else if tty { term::size().map_or(79, |(w, _)| (w as usize).clamp(79, 140)) } else { 79 };
    let lines = ui::render_once(&frame, &ctx, width, color);
    let lines: Vec<String> = if args.ascii { lines.iter().map(|l| ascii(l)).collect() } else { lines };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", lines.join("\n"));
    let _ = out.flush();
    // Skip nvmlShutdown / destructors: the OS reclaims everything and shutdown costs milliseconds.
    std::process::exit(0);
}

// ---------------------------------------------------------------------------------------------------------------------
// nvisel

fn nvisel(raw: Vec<String>) {
    let mut o = SelectOpts::default();
    let (mut inherit, mut sep, mut free_accounts): (Option<Option<String>>, String, Option<Vec<String>>) = (None, ",".into(), None);
    let mut it = raw.into_iter().peekable();
    let size = |it: &mut std::iter::Peekable<std::vec::IntoIter<String>>, f: &str| -> u64 {
        human2bytes(&it.next().unwrap_or_default()).unwrap_or_else(|e| die(&format!("{f}: {e}")))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-i" | "--inherit" => inherit = Some(it.next_if(|n| !n.starts_with('-') || n.len() == 1).filter(|n| !n.is_empty()).or(None)),
            "--account-as-free" => free_accounts = Some(many(&mut it)),
            "-c" | "--min-count" => o.min_count = one(&mut it, &arg),
            "-C" | "--max-count" => o.max_count = Some(one(&mut it, &arg)),
            "-n" | "--count" => {
                let n: usize = one(&mut it, &arg);
                (o.min_count, o.max_count) = (n, Some(n));
            }
            "-f" | "--min-free-memory" => o.min_free_memory = Some(size(&mut it, &arg)),
            "-t" | "--min-total-memory" => o.min_total_memory = Some(size(&mut it, &arg)),
            "-G" | "--max-gpu-utilization" => o.max_gpu_utilization = Some(one(&mut it, &arg)),
            "-M" | "--max-memory-utilization" => o.max_memory_utilization = Some(one(&mut it, &arg)),
            "--tolerance" | "--tol" => o.tolerance = one(&mut it, &arg),
            "-O" | "--format" => match it.next().as_deref() {
                Some("index") => o.uuid_format = false,
                Some("uuid") => o.uuid_format = true,
                _ => die("--format must be index or uuid"),
            },
            "-s" | "--sep" | "--separator" => sep = it.next().unwrap_or_default(),
            "--newline" => sep = "\n".into(),
            "-0" | "--null" => sep = "\0".into(),
            "-S" | "--no-sort" => o.sort = false,
            "-V" | "--version" => {
                println!("nvisel {}", VERSION.trim_start_matches("nvitop-rs "));
                return;
            }
            "-h" | "--help" => {
                print!("{HELP}");
                return;
            }
            other => die(&format!("nvisel: unknown option {other}")),
        }
    }
    if o.max_count.is_some_and(|m| m < o.min_count) {
        die("nvisel: max count must be no less than min count");
    }
    if let Some(f) = free_accounts {
        o.free_accounts = if f.is_empty() { vec![host::username()] } else { f };
    }
    let mut session = Session::new(None).unwrap_or_else(|e| {
        eprintln!("nvitop-rs: {e}");
        std::process::exit(1);
    });
    let candidates = inherit.map(|v| session.cuda_visible_devices(&v.or_else(|| std::env::var("CUDA_VISIBLE_DEVICES").ok()).unwrap_or_default()));
    let frame = session.snapshot();
    let ids = select_devices(&frame, candidates.as_deref(), &o);
    if !std::io::stdout().is_terminal() {
        eprintln!("CUDA_VISIBLE_DEVICES=\"{}\"", ids.join(","));
    }
    let short = ids.len() < o.min_count;
    if short {
        eprintln!("nvitop-rs: warning: Not enough devices found.");
    }
    let mut out = std::io::stdout().lock();
    let joined = ids.join(&sep);
    let _ = if sep == "\0" { write!(out, "{joined}\0") } else { writeln!(out, "{joined}") };
    let _ = out.flush();
    std::process::exit(if short { 4 } else { 0 });
}

// ---------------------------------------------------------------------------------------------------------------------
// exporter

fn run_exporter(raw: Vec<String>) {
    let (mut hostname, mut bind, mut port, mut interval) = (None::<String>, "127.0.0.1".to_string(), 8000u16, 1.0f64);
    let mut it = raw.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-H" | "--hostname" | "--host" => hostname = it.next(),
            "-B" | "--bind-address" | "--bind" => bind = it.next().unwrap_or_else(|| die("missing bind address")),
            "-p" | "--port" => port = one(&mut it, &arg),
            "--interval" => interval = one::<f64>(&mut it, &arg).max(0.25),
            "-h" | "--help" => {
                print!("{HELP}");
                return;
            }
            other => die(&format!("exporter: unknown option {other}")),
        }
    }
    let mut session = Session::new(None).unwrap_or_else(|e| {
        eprintln!("nvitop-rs: {e}");
        std::process::exit(1);
    });
    let hostname = hostname.unwrap_or_else(|| exporter::default_hostname(&session.hostname));
    let st = exporter::Static { hostname, device_count: session.device_count() as u32, driver: session.driver_version.clone(), cuda: session.cuda_driver_version.clone() };
    let ctx = session.context();
    if let Err(e) = exporter::run(&bind, port, interval, &ctx, || exporter::build(&session.snapshot(), &st)) {
        eprintln!("nvitop-rs: {e}");
        std::process::exit(1);
    }
}
