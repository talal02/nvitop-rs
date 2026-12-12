//! Rendering of the three panels (device / host / process) in full and compact form. Layout ported from nvitop's panels.
//! Everything here is pure: a `Frame` plus view settings in, lines of text (with ANSI colours) out.
use crate::collect::{dev_label, Ctx, DevId, Frame, Gpu, Proc};
use crate::fmt::*;
use crate::graph::{self, Graph};
use crate::host;
use std::collections::HashSet;
use std::sync::OnceLock;

/// Loading-intensity thresholds `(light/moderate, moderate/heavy)` for GPU utilisation and memory (`--gpu-util-thresh`, `--mem-util-thresh`).
static THRESHOLDS: OnceLock<[(f64, f64); 2]> = OnceLock::new();

pub fn set_thresholds(gpu: (u32, u32), mem: (u32, u32)) {
    let _ = THRESHOLDS.set([(gpu.0 as f64, gpu.1 as f64), (mem.0 as f64, mem.1 as f64)]);
}
pub fn gpu_th() -> (f64, f64) {
    THRESHOLDS.get().map_or((10.0, 75.0), |t| t[0])
}
pub fn mem_th() -> (f64, f64) {
    THRESHOLDS.get().map_or((10.0, 80.0), |t| t[1])
}

const LEVEL: [&str; 3] = ["32", "33", "31"]; // light / moderate / heavy -> green / yellow / red

fn lvl(v: Option<f64>, th: (f64, f64)) -> usize {
    match v {
        None => 1,
        Some(v) if v >= th.1 => 2,
        Some(v) if v >= th.0 => 1,
        _ => 0,
    }
}

/// `--colorful` (spectrum bars and graphs) and `--light` (readable highlights); only the live monitor sets it.
static THEME: OnceLock<(bool, bool)> = OnceLock::new();

pub fn set_theme(colorful: bool, light: bool) {
    let _ = THEME.set((colorful, light));
}
pub fn colorful() -> bool {
    THEME.get().is_some_and(|t| t.0)
}
/// Extra SGR parameter for reverse-video highlights: black text on light terminals.
pub fn highlight_bg() -> &'static str {
    if THEME.get().is_some_and(|t| t.1) { ";40" } else { "" }
}

/// nvitop's colour map (0.0 green ... 1.0 magenta) as an SGR foreground: 24-bit where available, else 256-colour.
pub fn spectrum(x: f64) -> String {
    let h = (((0.5 * (1.0 - x) - 0.15) * 160.0).round() / 160.0).rem_euclid(1.0);
    let (s, v) = (0.7, 0.8);
    let (i, f) = ((h * 6.0).floor(), (h * 6.0).fract());
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    let (r, g, b) = match i as u32 % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    static TRUE_COLOR: OnceLock<bool> = OnceLock::new();
    if *TRUE_COLOR.get_or_init(|| cfg!(windows) || std::env::var("COLORTERM").is_ok_and(|c| c.contains("truecolor") || c.contains("24bit"))) {
        format!("38;2;{};{};{}", (r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
    } else {
        let c = |x: f64| (x * 5.0).round() as u8;
        format!("38;5;{}", 16 + 36 * c(r) + 6 * c(g) + c(b))
    }
}

/// The five graph-row colours of the host panel.
fn spectrum_row(i: usize) -> &'static str {
    static ROWS: OnceLock<[String; 5]> = OnceLock::new();
    &ROWS.get_or_init(|| std::array::from_fn(|i| spectrum(i as f64 / 4.0)))[i.min(4)]
}

/// A bar chart coloured cell by cell along the spectrum (label and value take the colour of the bar's end).
fn spectrum_bar(bar: &str, width: usize) -> String {
    let mut words = bar.split_whitespace();
    let (prefix, blocks) = (words.next().map_or(0, |w| w.chars().count()), words.next().map_or(0, |w| w.chars().count()));
    let full = width.saturating_sub(prefix + 5).max(1) as f64;
    let base = spectrum(blocks as f64 / full);
    let (mut out, mut cur) = (String::new(), String::new());
    for (i, c) in bar.chars().enumerate() {
        let code = if i > prefix && i <= prefix + blocks { spectrum((i - prefix - 1) as f64 / full) } else { base.clone() };
        if code != cur {
            out += &format!("\x1b[{code}m");
            cur = code;
        }
        out.push(c);
    }
    out + "\x1b[0m"
}

/// Colour codes of a device: [load intensity, memory level, utilisation level].
pub fn dev_codes(g: &Gpu) -> [&'static str; 3] {
    let v = view(g);
    [dev_color(g), LEVEL[v.lv_mem], LEVEL[v.lv_gpu]]
}

pub fn paint(s: &str, code: &str, on: bool) -> String {
    if on && !s.is_empty() { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
}

fn opt_pct(v: Option<f64>) -> Pct {
    v.map_or(Pct::Na, Pct::Float)
}

fn r1(x: f64) -> f64 {
    (x * 10.0).round_ties_even() / 10.0
}

// ---------------------------------------------------------------------------------------------------------------------
// state

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Auto,
    Full,
    Compact,
}

/// A process on a device: the key selection, tags and the metrics screen use.
pub type Sel = (DevId, u32);

#[derive(Default)]
pub struct UiState {
    pub order: usize,
    pub reverse: bool,
    pub sel: Option<Sel>,
    pub tagged: HashSet<Sel>,
    pub mode_idx: usize, // 0 auto, 1 full, 2 compact
    pub host_offset: isize,
}

impl UiState {
    pub fn mode(&self) -> Mode {
        [Mode::Auto, Mode::Full, Mode::Compact][self.mode_idx.min(2)]
    }
}

/// How one frame should be drawn.
#[derive(Clone, Copy)]
pub struct Opts {
    pub width: usize,
    pub color: bool,
    pub monitor: bool, // live view: help hint, history graphs, mode switching
    pub hint: bool,    // a selection exists: show how to signal it
    pub rows: usize,   // terminal height (monitor only), decides compact layout in auto mode
    pub ascii: bool,
}

impl Opts {
    pub fn once(width: usize, color: bool) -> Self {
        Opts { width, color, monitor: false, hint: false, rows: usize::MAX, ascii: false }
    }
}

/// Sample histories behind the graphs of the full host panel.
pub struct Hist {
    pub cpu: Graph,
    pub mem: Graph,
    pub swap: Graph,
    pub avg_mem: Graph,
    pub avg_util: Graph,
    pub dev: Vec<(Graph, Graph)>, // (memory %, utilisation) per device, in `Frame::gpus` order
}

impl Hist {
    pub fn new(n: usize) -> Self {
        let g = |down| Graph::new(100.0, down, false, None, None);
        Hist { cpu: g(false), mem: g(true), swap: g(false), avg_mem: g(false), avg_util: g(true), dev: (0..n).map(|_| (g(false), g(true))).collect() }
    }

    pub fn feed(&mut self, f: &Frame) {
        self.cpu.add(Some(f.cpu));
        self.mem.add(Some(f.mem.pct));
        self.swap.add(Some(f.mem.swap_pct));
        let (mut used, mut total, mut utils) = (0u64, 0u64, Vec::new());
        for (g, h) in f.gpus.iter().zip(&mut self.dev) {
            h.0.add(mem_pct(g));
            h.1.add(g.gpu_util.map(f64::from));
            if is_leaf(f, g) {
                if let (Some(u), Some(t)) = (g.mem_used, g.mem_total) {
                    (used, total) = (used + u, total + t);
                }
                utils.extend(g.gpu_util.map(f64::from));
            }
        }
        self.avg_mem.add((total > 0).then(|| 100.0 * used as f64 / total as f64));
        self.avg_util.add((!utils.is_empty()).then(|| utils.iter().sum::<f64>() / utils.len() as f64));
    }
}

fn mem_pct(g: &Gpu) -> Option<f64> {
    match (g.mem_used, g.mem_total) {
        (Some(u), Some(t)) if t > 0 => Some(r1(100.0 * u as f64 / t as f64)),
        _ => None,
    }
}

/// Devices that own processes: MIG children, or physical devices without MIG children.
fn is_leaf(f: &Frame, g: &Gpu) -> bool {
    g.mig.is_some() || !f.gpus.iter().any(|o| o.idx == g.idx && o.mig.is_some())
}

// ---------------------------------------------------------------------------------------------------------------------
// device panel

struct View<'a> {
    g: &'a Gpu,
    mem_pct: Option<f64>,
    pwr_pct: Option<f64>,
    lv_mem: usize,
    lv_bw: usize,
    lv_gpu: usize,
    lv_pwr: usize,
    power_status: String,
}

fn view(g: &Gpu) -> View<'_> {
    let w = |v: Option<u32>| v.map_or(NA.to_string(), |v| format!("{}W", (v as f64 / 1000.0).round_ties_even() as u64));
    let mem_pct = mem_pct(g);
    let pwr_pct = match (g.power, g.limit) {
        (Some(p), Some(l)) if l > 0 => Some(r1(100.0 * p as f64 / l as f64)),
        _ => None,
    };
    View {
        g,
        mem_pct,
        pwr_pct,
        lv_mem: lvl(mem_pct, mem_th()),
        lv_bw: lvl(g.mem_util.map(f64::from), mem_th()),
        lv_gpu: lvl(g.gpu_util.map(f64::from), gpu_th()),
        lv_pwr: lvl(pwr_pct, gpu_th()),
        power_status: format!("{} / {}", w(g.power), w(g.limit)),
    }
}

/// Colour code of a device row: green / yellow / red by the heavier of memory and GPU load.
fn dev_color(g: &Gpu) -> &'static str {
    let v = view(g);
    LEVEL[v.lv_mem.max(v.lv_gpu)]
}

fn fan_str(f: Option<u32>) -> String {
    match f {
        Some(v) if v >= 100 => "MAX".into(),
        v => pct_str_i(v),
    }
}

fn tstr(s: Option<u64>) -> String {
    s.map_or(NA.into(), |s| timedelta2human(s, false))
}

fn time_line(o: &Opts) -> String {
    let t = host::local_time_string();
    if !o.monitor {
        return t;
    }
    let hint: Vec<char> = rjust("(Press h for help or q to quit)", 79).chars().collect();
    let t: Vec<char> = t.chars().take(32).collect();
    let mut s: String = t.iter().collect();
    for (i, c) in hint.iter().enumerate().skip(t.len()) {
        // `h` and `q` stand out like upstream's bold magenta italics
        s.push_str(&if o.color && (i == 55 || i == 69) { format!("\x1b[1;3;35m{c}\x1b[0m") } else { c.to_string() });
    }
    s
}

/// Panel heights (device compact/full, with MIG rows) used to pick the layout in auto mode.
struct Heights {
    dev_compact: usize,
    dev_full: usize,
    proc_full: usize,
}

fn heights(f: &Frame) -> Heights {
    let n = f.gpus.iter().filter(|g| g.mig.is_none()).count();
    let migs = f.gpus.iter().filter(|g| g.mig.is_some()).count();
    let mig_en = f.gpus.iter().filter(|g| g.mig.is_none() && f.gpus.iter().any(|o| o.idx == g.idx && o.mig.is_some())).count();
    let (dev_compact, dev_full) = if n == 0 { (6, 6) } else { (4 + 2 * (n + 1) + migs + mig_en, 4 + 2 * (n + 1) + migs + mig_en + n + 1) };
    let procs = f.procs.len();
    let ndev = f.procs.iter().map(|p| p.dev.0).collect::<HashSet<_>>().len();
    Heights { dev_compact, dev_full, proc_full: 1 + 6.max(5 + procs + ndev.saturating_sub(1)) }
}

/// (device compact, host compact, process compact) for this frame.
pub fn layout(f: &Frame, st: &UiState, o: &Opts) -> (bool, bool, bool) {
    if !o.monitor {
        return (false, true, false);
    }
    let h = heights(f);
    let (dc, pc) = match st.mode() {
        Mode::Auto => {
            let total = [h.dev_full + 12 + h.proc_full, h.dev_compact + 12 + h.proc_full, h.dev_compact + 2 + h.proc_full];
            (o.rows < total[0], o.rows < total[2])
        }
        m => (m == Mode::Compact, m == Mode::Compact),
    };
    let host_compact = match st.mode() {
        Mode::Auto => o.rows < h.dev_compact + 12 + h.proc_full,
        m => m == Mode::Compact,
    };
    // ASCII mode has no braille graphs, so the host panel stays compact there
    (dc, host_compact || o.ascii, pc)
}

fn device_lines(f: &Frame, ctx: &Ctx, o: &Opts, compact: bool, sel_dev: Option<u32>) -> Vec<String> {
    let mut lines = vec![time_line(o)];
    let mut vi = vec![
        format!("NVITOP-RS {}", env!("CARGO_PKG_VERSION")),
        format!("Driver Version: {}", ctx.driver),
        format!("CUDA Driver Version: {}", ctx.cuda),
    ];
    let sum: usize = vi.iter().map(|s| len(s)).sum();
    if sum % 2 == 0 {
        vi[0].push(' ');
    }
    let seps = " ".repeat(((75isize - vi.iter().map(|s| len(s)).sum::<usize>() as isize) / 2).max(2) as usize);
    lines.push(format!("╒{}╕", "═".repeat(77)));
    lines.push(format!("│ {} │", ljust(&vi.join(&seps), 75)));
    if f.gpus.is_empty() {
        lines.push(format!("╞{}╡", "═".repeat(77)));
        lines.push(format!("│{}│", ljust("  No visible devices found", 77)));
        lines.push(format!("╘{}╛", "═".repeat(77)));
        return lines;
    }
    let support_mig = f.gpus.iter().any(|g| g.mig_mode != NA);
    lines.push("├───────────────────────────────┬──────────────────────┬──────────────────────┤".into());
    if compact {
        lines.push("│ GPU Fan Temp Perf Pwr:Usg/Cap │         Memory-Usage │ GPU-Util  Compute M. │".into());
    } else {
        let model_hdr = if cfg!(windows) { "    TCC/WDDM " } else { "Persistence-M" };
        let ecc_hdr = if support_mig { "MIG M.   Uncorr. ECC" } else { "Volatile Uncorr. ECC" };
        lines.push(format!("│ GPU  Name        {model_hdr}│ Bus-Id        Disp.A │ {ecc_hdr} │"));
        lines.push("│ Fan  Temp  Perf  Pwr:Usage/Cap│         Memory-Usage │ GPU-Util  Compute M. │".into());
    }
    lines.push("╞═══════════════════════════════╪══════════════════════╪══════════════════════╡".into());

    let views: Vec<View> = f.gpus.iter().map(view).collect();
    let short_cap = views.iter().all(|v| len(v.power_status.rsplit(" / ").next().unwrap_or("")) < 5);
    let sep = "├───────────────────────────────┼──────────────────────┼──────────────────────┤";
    // (index into f.gpus, first data line, line count)
    let mut plan: Vec<(usize, usize, usize)> = Vec::new();
    for (i, v) in views.iter().enumerate() {
        let g = v.g;
        // a rule between devices, and between a MIG-enabled device and its MIG instances; none between MIG instances
        if i > 0 && !(g.mig.is_some() && views[i - 1].g.mig.is_some() && views[i - 1].g.idx == g.idx) {
            lines.push(sep.into());
        }
        let mem = |x: Option<u64>| bytes2human(x, 1);
        let mem_usage = rjust(&format!("{} / {}", mem(g.mem_used), mem(g.mem_total)), 20);
        let rows: Vec<String> = if let Some(m) = g.mig {
            let bar1 = match (g.bar1_used, g.bar1_total) {
                (u, Some(t)) if t > 0 => {
                    let p = (100.0 * u.unwrap_or(0) as f64 / t as f64).round_ties_even() as u64;
                    format!("{:>3}", if p >= 100 { "MAX".to_string() } else { format!("{p}%") })
                }
                _ => rjust(NA, 3),
            };
            let name = g.name.rsplit(' ').next().unwrap_or(&g.name).to_string(); // "NVIDIA A100 MIG 3g.20gb" -> "3g.20gb"
            vec![format!(
                "│{:>2}:{:<2}{} @ GI/CI:{:>2}/{:<2}│ {} │ BAR1: {} / {} │",
                g.idx, m, rjust(&cut_string(&name, 12, "..", false), 12), g.gi.map_or(NA.into(), |x| x.to_string()), g.ci.map_or(NA.into(), |x| x.to_string()),
                mem_usage, rjust(&bytes2human(g.bar1_used, 1), 8), bar1
            )]
        } else if compact {
            let perf = if short_cap { rjust(&g.pstate, 3) } else { ljust(&g.pstate, 3) };
            vec![format!(
                "│ {:>3} {:>3} {:>4} {}{} │ {} │ {}  {} │",
                g.idx, fan_str(g.fan), g.temp.map_or(NA.into(), |t| format!("{t}C")), perf, rjust(&v.power_status, 13),
                mem_usage, rjust(&pct_str_i(g.gpu_util), 7), rjust(&g.compute, 11)
            )]
        } else {
            let ecc = if support_mig { format!("{}  {}", rjust(&g.mig_mode.replace(NA, "N/A "), 8), rjust(&g.ecc, 10)) } else { rjust(&g.ecc, 20) };
            vec![
                format!(
                    "│ {:>3}  {} {} │ {} {} │ {} │",
                    g.idx, ljust(&cut_string(g.name.strip_prefix("NVIDIA ").unwrap_or(&g.name), 19, "..", true), 19), rjust(&g.model, 4), ljust(&g.bus, 16), rjust(&g.display, 3), ecc
                ),
                format!(
                    "│ {}  {}  {} {} │ {} │ {}  {} │",
                    rjust(&fan_str(g.fan), 3),
                    rjust(&g.temp.map_or(NA.into(), |t| format!("{t}C")), 4),
                    center(&g.pstate, 4),
                    rjust(&v.power_status, 13),
                    mem_usage,
                    rjust(&pct_str_i(g.gpu_util), 7),
                    rjust(&g.compute, 11)
                ),
            ]
        };
        // the physical device of the selected process is bold, every other one dim
        let mut code = dev_color(g).to_string();
        if let Some(sd) = sel_dev {
            code = format!("{};{}", if g.idx == sd && g.mig.is_none() { "1" } else { "2" }, code);
        }
        plan.push((i, lines.len(), rows.len()));
        for r in rows {
            lines.push(r.split('│').map(|c| paint(c, &code, o.color)).collect::<Vec<_>>().join("│"));
        }
    }
    lines.push("╘═══════════════════════════════╧══════════════════════╧══════════════════════╛".into());
    if o.width >= 100 {
        add_bars(&mut lines, &views, &plan, o.width - 79, o.color, compact);
    }
    lines
}

/// Right-hand MEM/MBW/UTL/PWR bar charts, merged into the box-drawing frame of the left table.
fn add_bars(lines: &mut [String], views: &[View], plan: &[(usize, usize, usize)], rem: usize, color: bool, compact: bool) {
    let (lw, rw) = ((rem - 6 + 1) / 2 - 1, (rem - 6) / 2 + 1);
    let trim = |s: &str| s.chars().take(s.chars().count() - 1).collect::<String>();
    let wide = rem >= 44;
    for (k, &(gi, y, nrows)) in plan.iter().enumerate() {
        let v = &views[gi];
        let g = v.g;
        let prev_mig = k > 0 && plan[k - 1].0 < views.len() && views[plan[k - 1].0].g.mig.is_some();
        let above = y - 1;
        let sep_above = k == 0 || !(g.mig.is_some() && prev_mig && plan[k - 1].0 < views.len() && views[plan[k - 1].0].g.idx == g.idx);
        if sep_above {
            lines[above] = if k == 0 {
                format!("{}╪{}╕", trim(&lines[above]), "═".repeat(rem - 1))
            } else {
                format!("{}┼{}┤", trim(&lines[above]), "─".repeat(rem - 1))
            };
        }
        let int = |x: Option<u32>| x.map_or(Pct::Na, |v| Pct::Int(v as i64));
        let mem_human = bytes2human(g.mem_used, 1);
        let clk = |c: Option<u32>| format!("@ {}MHz", c.map_or(NA.into(), |c| c.to_string()));
        type Cell = (&'static str, Pct, usize, usize, String);
        let single = |prefix: &'static str, val: Pct, lv: usize, extra: String| -> Cell { (prefix, val, lv, rem - 3, extra) };
        let matrix: Vec<Vec<Cell>> = if g.mig.is_some() {
            if wide && !prev_mig {
                lines[above] = put_from_end(&lines[above], rw + 4, "┴");
            }
            vec![vec![single("MEM", opt_pct(v.mem_pct), v.lv_mem, mem_human)]]
        } else if wide {
            let split = if prev_mig { "┬" } else if k > 0 { "┼" } else { "╤" };
            lines[above] = put_from_end(&lines[above], rw + 4, split);
            if compact {
                vec![vec![
                    ("MEM", opt_pct(v.mem_pct), v.lv_mem, lw, mem_human),
                    ("UTL", int(g.gpu_util), v.lv_gpu, rw, clk(g.sm_clk)),
                ]]
            } else {
                vec![
                    vec![("MEM", opt_pct(v.mem_pct), v.lv_mem, lw, mem_human), ("MBW", int(g.mem_util), v.lv_bw, rw, clk(g.mem_clk))],
                    vec![
                        ("UTL", int(g.gpu_util), v.lv_gpu, lw, clk(g.sm_clk)),
                        ("PWR", opt_pct(v.pwr_pct), v.lv_pwr, rw, v.power_status.split(" / ").next().unwrap().to_string()),
                    ],
                ]
            }
        } else if compact {
            vec![vec![single("MEM", opt_pct(v.mem_pct), v.lv_mem, mem_human)]]
        } else {
            vec![vec![single("MEM", opt_pct(v.mem_pct), v.lv_mem, mem_human)], vec![single("UTL", int(g.gpu_util), v.lv_gpu, clk(g.sm_clk))]]
        };
        for (dy, row) in matrix.iter().enumerate().take(nrows) {
            for (prefix, val, lv, w, extra) in row {
                let extra = if extra.contains(NA) { "" } else { extra.as_str() };
                let bar = make_bar_chart(prefix, *val, *w, extra, !extra.ends_with("MHz"), " ");
                let bar = if color && colorful() { spectrum_bar(&bar, *w) } else { paint(&bar, LEVEL[*lv], color) };
                lines[y + dy] += &format!(" {bar} │");
            }
        }
    }
    // closing border: joins the left table to the bar area; the split under the last physical device's two bars
    let e = lines.len() - 1;
    lines[e] = format!("{}╧{}╛", trim(&lines[e]), "═".repeat(rem - 1));
    if wide && plan.last().is_some_and(|&(gi, ..)| views[gi].g.mig.is_none()) {
        lines[e] = put_from_end(&lines[e], rw + 4, "╧");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// host panel

fn load_str(l: (f64, f64, f64)) -> String {
    let f = |v: f64| if v < 10000.0 { format!("{v:5.2}").chars().take(5).collect() } else { "9999+".to_string() };
    format!("Load Average: {} {} {}", f(l.0), f(l.1), f(l.2))
}

fn host_compact_lines(f: &Frame, width: usize, color: bool) -> Vec<String> {
    let load = load_str(f.load);
    let wr = len(&load) + 4;
    let wl = width - 2 - wr;
    let cpu = format!(
        "[ {} ]",
        make_bar_chart("CPU", Pct::Float(r1(f.cpu)), wl - 4, &format!("UPTIME: {}", timedelta2human(f.mem.uptime, true)), false, " ")
    );
    let mem = format!(
        "[ {} ]",
        make_bar_chart("MEM", Pct::Float(r1(f.mem.pct)), wl - 4, &format!("USED: {}", bytes2human(Some(f.mem.used), GIB)), false, " ")
    );
    let swp = format!("[ {} ]", make_bar_chart("SWP", Pct::Float(r1(f.mem.swap_pct)), wr - 4, "", false, ""));
    vec![
        format!("{}  {}", paint(&cpu, "1;36", color), paint(&format!("( {load} )"), "1", color)),
        format!("{}  {}", paint(&mem, "1;35", color), paint(&swp, "1;34", color)),
    ]
}

/// A row of coloured cells: overlays (labels) replace graph characters.
struct Row(Vec<(char, &'static str)>);

impl Row {
    fn new() -> Self {
        Row(Vec::new())
    }
    fn push_str(&mut self, s: &str, code: &'static str) {
        self.0.extend(s.chars().map(|c| (c, code)));
    }
    fn put(&mut self, at: usize, s: &str) {
        for (i, c) in s.chars().enumerate() {
            if let Some(cell) = self.0.get_mut(at + i) {
                *cell = (c, "");
            }
        }
    }
    fn render(&self, color: bool) -> String {
        let (mut out, mut cur) = (String::new(), "");
        for &(c, code) in &self.0 {
            if color && code != cur {
                out.push_str(&if code.is_empty() { "\x1b[0m".to_string() } else { format!("\x1b[0;{code}m") });
                cur = code;
            }
            out.push(c);
        }
        if color && !cur.is_empty() {
            out.push_str("\x1b[0m");
        }
        out
    }
}

/// The 12-row host panel with history graphs, plus the first line, which replaces the device table's closing border.
fn host_full_lines(f: &Frame, hist: &Hist, o: &Opts, sel: Option<usize>) -> Vec<String> {
    let width = o.width;
    let wide = width >= 100;
    let rem = width.saturating_sub(79);
    let mut first = "╞═══════════════════════════════╧══════════════════════╧══════════════════════╡".to_string();
    if wide {
        first = format!("{}╪{}╡", first.chars().take(78).collect::<String>(), "═".repeat(rem - 1));
        if rem >= 44 {
            first = put_from_end(&first, (rem - 6) / 2 + 1 + 4, "╧");
        }
    }
    let mut out = vec![first];

    let cpu = hist.cpu.lines(77, 5);
    let mem = hist.mem.lines(77, 4);
    let swp = hist.swap.lines(77, 1);
    // GPU graphs: the selected process's device when there are several, else the average
    let multi = f.gpus.len() > 1;
    let (gmem, gutil, gm_label, gu_label) = match sel.filter(|_| multi) {
        Some(i) if i < hist.dev.len() => {
            let g = &f.gpus[i];
            (&hist.dev[i].0, &hist.dev[i].1, format!("GPU {} MEM", dev_label(g.id())), format!("GPU {} UTL", dev_label(g.id())))
        }
        _ => {
            let p = if multi { "AVG " } else { "" };
            (&hist.avg_mem, &hist.avg_util, format!("{p}GPU MEM"), format!("{p}GPU UTL"))
        }
    };
    let (gw, gl) = (width.saturating_sub(80).max(1), if wide { Some((gmem.lines(width - 80, 5), gutil.lines(width - 80, 5))) } else { None });
    let pct = |g: &Graph| g.last().map_or(NA.to_string(), |v| format!("{v:.1}%"));
    let _ = gw;

    for y in 0..11 {
        let mut row = Row::new();
        if y == 5 {
            let mut cells: Vec<char> = format!("├{}┤", "─".repeat(77)).chars().collect();
            graph::time_labels(&mut cells, 0, 77);
            if wide {
                cells.pop();
                cells.push('┼');
                cells.extend(std::iter::repeat_n('─', rem - 1));
                cells.push('┤');
                graph::time_labels(&mut cells, 78, rem - 1);
            }
            row.push_str(&cells.iter().collect::<String>(), "");
            out.push(row.render(o.color));
            continue;
        }
        row.push_str("│", "");
        let (text, code) = match y {
            0..=4 => (cpu[y].clone(), "36"),
            6..=9 => (mem[y - 6].clone(), "35"),
            _ => (swp[0].clone(), "34"),
        };
        row.push_str(&text, code);
        row.push_str("│", "");
        match y {
            0 => row.put(1, &format!(" {} ", load_str(f.load))),
            1 => row.put(1, &format!(" CPU: {} ", pct(&hist.cpu))),
            9 => row.put(1, &format!(" MEM: {} ({}) ", bytes2human(Some(f.mem.used), GIB), pct(&hist.mem))),
            10 => row.put(1, &format!(" SWP: {} ({}) ", bytes2human(Some(f.mem.swap_used), GIB), pct(&hist.swap))),
            _ => {}
        }
        if let Some((m, u)) = &gl {
            let (text, g, c) = match y {
                0..=4 => (m[y].clone(), gmem, if colorful() { spectrum_row(4 - y) } else { LEVEL[lvl(gmem.last(), mem_th())] }),
                _ => (u[y - 6].clone(), gutil, if colorful() { spectrum_row(y - 6) } else { LEVEL[lvl(gutil.last(), gpu_th())] }),
            };
            row.push_str(&text, c);
            row.push_str("│", "");
            if y == 0 {
                row.put(79, &format!(" {gm_label}: {} ", pct(g)));
            } else if y == 10 {
                row.put(79, &format!(" {gu_label}: {} ", pct(g)));
            }
        }
        out.push(row.render(o.color));
    }
    let bottom = if wide { format!("╘{}╧{}╛", "═".repeat(77), "═".repeat(rem - 1)) } else { format!("╘{}╛", "═".repeat(77)) };
    out.push(bottom);
    out
}

// ---------------------------------------------------------------------------------------------------------------------
// process panel

/// Column sort orders, `o` + key like nvitop: (name, key, reverse by default, header label, header offset).
pub const ORDERS: [(&str, char, bool, &str, usize); 9] = [
    ("natural", 'n', false, "ID", 3),
    ("pid", 'p', false, "PID", 10),
    ("username", 'u', false, "USER", 19),
    ("gpu_memory", 'g', true, "GPU-MEM", 25),
    ("sm_utilization", 's', true, "SM", 34),
    ("gpu_memory_utilization", 'b', true, "GMBW", 38),
    ("cpu_percent", 'c', true, "%CPU", 44),
    ("memory_percent", 'm', true, "%MEM", 50),
    ("time", 't', true, "TIME", 56),
];

pub fn sorted<'a>(f: &'a Frame, st: &UiState) -> Vec<&'a Proc> {
    let tail = |a: &Proc, b: &Proc| a.pid.cmp(&b.pid).then(a.dev.cmp(&b.dev));
    let mut v: Vec<&Proc> = f.procs.iter().collect();
    v.sort_by(|a, b| match st.order {
        0 => (a.dev, a.gone, &a.user, a.pid).cmp(&(b.dev, b.gone, &b.user, b.pid)),
        1 => tail(a, b),
        2 => a.user.cmp(&b.user).then_with(|| tail(a, b)),
        3 => a.mem.cmp(&b.mem).then_with(|| tail(a, b)),
        4 => a.sm.cmp(&b.sm).then_with(|| tail(a, b)),
        5 => a.mem_util.cmp(&b.mem_util).then_with(|| tail(a, b)),
        6 => a.cpu.total_cmp(&b.cpu).then_with(|| tail(a, b)),
        7 => a.mem_pct.total_cmp(&b.mem_pct).then_with(|| tail(a, b)),
        _ => a.secs.cmp(&b.secs).reverse().then_with(|| tail(a, b)), // longer-running = larger TIME
    });
    if ORDERS[st.order].2 ^ st.reverse {
        v.reverse();
    }
    v
}

/// What a click at a given line of the rendered frame hits.
#[derive(Default)]
pub struct Hits {
    pub rows: Vec<(usize, Sel)>,
    pub header: Option<usize>, // line of the column header
}

fn process_lines(f: &Frame, ctx: &Ctx, o: &Opts, st: &UiState, compact: bool, hits: &mut Hits, base: usize) -> (Vec<String>, Option<usize>) {
    let w = if f.gpus.is_empty() || o.width < 100 { 79 } else { o.width };
    let color = o.color;
    let procs = sorted(f, st);
    let time_len = procs.iter().map(|p| len(&tstr(p.secs))).max().unwrap_or(4).max(4);
    let time_hdr = format!("{}TIME", " ".repeat(time_len - 4));
    let hosth = ["%CPU", "%MEM", &time_hdr, "COMMAND"].join("  ");
    let hw_ = w - 45;
    let longest = procs.iter().map(|p| 5 + 1 + 5 + 2 + time_len + 2 + len(&p.command)).max().unwrap_or(0);
    let skip = (st.host_offset.max(0) as usize).min(longest.saturating_sub(hw_));
    let sliced_hosth: String = hosth.chars().skip(skip).collect();
    let mut lines = vec![String::new(), format!("╒{}╕", "═".repeat(w - 2))];
    if o.hint {
        let key = |s: &str| paint(s, "1;3;35", color);
        let name = |s: &str| paint(s, "1;31", color);
        let hint = format!("(Press {}({})/{}({})/{}({}) to send signals)", key("^C"), name("INT"), key("T"), name("TERM"), key("K"), name("KILL"));
        lines[0] = format!("{}{hint}", " ".repeat(w.saturating_sub(47)));
    }
    let title: Vec<char> = format!("│ {} │", ljust("Processes:", w - 4)).chars().collect();
    let uc = format!("{}@{}", ctx.user, ctx.hostname);
    let keep = title.len().saturating_sub(2 + len(&uc));
    lines.push(format!(
        "{}{}{}{}{}",
        title[..keep].iter().collect::<String>(),
        paint(&ctx.user, "1;35", color),
        paint("@", "1", color),
        paint(&ctx.hostname, "1;32", color),
        title[title.len() - 2..].iter().collect::<String>()
    ));
    // Header with the sort indicator drawn over the active column, like nvitop.
    let mut hdr: Vec<char> = format!("│ GPU     PID      USER  GPU-MEM %SM %GMBW  {} │", ljust(&sliced_hosth, w - 46)).chars().collect();
    let (_, _, rev_default, label, mut off) = ORDERS[st.order];
    let arrow = if rev_default ^ st.reverse { '▼' } else { '▲' };
    let mut marked = String::new();
    if st.order >= 6 {
        // host columns scroll with the list; the indicator is only drawn while its column is on screen
        if st.order == 8 {
            off += len(&time_hdr) - 4;
        }
        let o2 = off as isize - skip as isize;
        if o2 > 44 || skip == 0 {
            marked = format!("{label}{arrow}");
            off = o2 as usize;
        }
    } else if st.order != 0 || st.reverse {
        marked = format!("{label}{arrow}");
    }
    if !marked.is_empty() && off >= 1 {
        let (at, m): (usize, Vec<char>) = (off - 1, marked.chars().collect());
        let end = (at + m.len()).min(hdr.len() - 1);
        hdr.splice(at..end, m.into_iter().take(end - at));
        marked = hdr[at..end].iter().collect();
    }
    let hdr_s: String = hdr.iter().collect();
    hits.header = Some(base + lines.len());
    lines.push(if color && !marked.is_empty() { hdr_s.replacen(&marked, &paint(&marked, "1;4", true), 1) } else { hdr_s });
    lines.push(format!("╞{}╡", "═".repeat(w - 2)));
    if procs.is_empty() {
        lines.push(format!("│ {} │", ljust(" No running processes found ", w - 4)));
        lines.push(format!("╘{}╛", "═".repeat(w - 2)));
        return (lines, None);
    }
    let (mut prev, hw, mut sel_line) = (None, w - 45, None);
    for p in procs {
        if !compact && prev.is_some_and(|d: DevId| d.0 != p.dev.0) {
            lines.push(format!("├{}┤", "─".repeat(w - 2)));
        }
        prev = Some(p.dev);
        let key = (p.dev, p.pid);
        let selected = st.sel == Some(key);
        let tagged = st.tagged.contains(&key);
        let c = color && !selected; // the highlight is one reverse-video span, so no nested colours inside it
        let cpu = if p.cpu < 1000.0 { format!("{:.1}", p.cpu) } else if p.cpu < 10000.0 { format!("{}", p.cpu as u64) } else { "9999+".into() };
        let host_info = format!("{:>5} {:>5}  {}  {}", cpu, format!("{:.1}", p.mem_pct), rjust(&tstr(p.secs), time_len), p.command);
        let host_info: String = host_info.chars().skip(skip).collect();
        let host_info = ljust(&cut_string(&host_info, hw, "..", false), hw).chars().take(hw).collect::<String>();
        let mem_human = p.mem.map_or(String::new(), |m| bytes2human(Some(m), 1));
        let mem_human = if mem_human.is_empty() { if cfg!(windows) { "WDDM:N/A".into() } else { NA.to_string() } } else { mem_human };
        let mut info = format!(
            "{:>7} {} {} {:>8} {:>3} {:>5} {}",
            cut_string(&p.pid.to_string(), 7, ".", false),
            p.ty,
            rjust(&cut_string(&p.user, 7, "+", false), 7),
            mem_human,
            pct_str_i(p.sm).replace('%', ""),
            pct_str_i(p.mem_util).replace('%', ""),
            host_info
        );
        if c && (p.noperm || p.gone) && info.contains(&p.command) {
            info = info.replace(&p.command, &paint(&p.command, if p.gone { "31" } else { "33" }, true));
        }
        let code = f.gpus.iter().find(|g| g.id() == p.dev).map_or("33", dev_color);
        let label = rjust(&dev_label(p.dev), 4);
        let label: String = label.chars().skip(len(&label).saturating_sub(4)).collect();
        let row = format!("│{} {} │", paint(&label, code, c), info);
        hits.rows.push((base + lines.len(), key));
        if selected {
            sel_line = Some(lines.len());
            lines.push(if color { format!("\x1b[1;7;{}{}m{row}\x1b[0m", if tagged { "33" } else { "36" }, highlight_bg()) } else { row });
        } else if tagged && color {
            lines.push(format!("\x1b[1m{row}\x1b[0m"));
        } else {
            lines.push(row);
        }
    }
    lines.push(format!("╘{}╛", "═".repeat(w - 2)));
    (lines, sel_line)
}

pub struct Rendered {
    pub lines: Vec<String>,
    pub sel_line: Option<usize>,
    pub hits: Hits,
}

/// One whole frame: device panel, host panel, process panel.
pub fn render(f: &Frame, ctx: &Ctx, o: &Opts, st: &UiState, hist: Option<&Hist>) -> Rendered {
    let (dev_compact, host_compact, proc_compact) = layout(f, st, o);
    let sel_gpu = st.sel.and_then(|(d, _)| f.gpus.iter().position(|g| g.id() == d));
    let sel_dev = st.sel.filter(|_| f.gpus.len() > 1).map(|(d, _)| d.0);
    let mut l = device_lines(f, ctx, o, dev_compact, sel_dev);
    let w = if f.gpus.is_empty() || o.width < 100 { 79 } else { o.width };
    let mut o2 = *o;
    o2.width = w;
    match hist.filter(|_| !host_compact && !f.gpus.is_empty()) {
        Some(h) => {
            l.pop(); // the device table's closing border is the host panel's first line
            l.extend(host_full_lines(f, h, &o2, sel_gpu));
        }
        None => l.extend(host_compact_lines(f, w, o.color)),
    }
    let base = l.len();
    let mut hits = Hits::default();
    let (p, sel) = process_lines(f, ctx, &o2, st, proc_compact || st.order != 0, &mut hits, base);
    l.extend(p);
    Rendered { lines: l, sel_line: sel.map(|s| s + base), hits }
}

/// One-shot frame as plain lines (what `-1` prints).
pub fn render_once(f: &Frame, ctx: &Ctx, width: usize, color: bool) -> Vec<String> {
    render(f, ctx, &Opts::once(width, color), &UiState::default(), None).lines
}
