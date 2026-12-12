//! Rendering (device / host / process panels) and the live monitor loop. Layout ported from nvitop's panels.
use crate::fmt::*;
use crate::nvml::{Dev, Nvml};
use crate::{collect, host, Ctx, Frame, Gpu, Proc};
use crate::term::{self, Event, Key};
use std::fmt::Write;
use std::time::{Duration, Instant};

const GPU_TH: (f64, f64) = (10.0, 75.0);
const MEM_TH: (f64, f64) = (10.0, 80.0);
const LEVEL: [&str; 3] = ["32", "33", "31"]; // light / moderate / heavy -> green / yellow / red

fn lvl(v: Option<f64>, th: (f64, f64)) -> usize {
    match v {
        None => 1,
        Some(v) if v >= th.1 => 2,
        Some(v) if v >= th.0 => 1,
        _ => 0,
    }
}

fn paint(s: &str, code: &str, on: bool) -> String {
    if on && !s.is_empty() { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
}

fn opt_pct(v: Option<f64>) -> Pct {
    v.map_or(Pct::Na, Pct::Float)
}

fn r1(x: f64) -> f64 {
    (x * 10.0).round_ties_even() / 10.0
}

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
    let mem_pct = match (g.mem_used, g.mem_total) {
        (Some(u), Some(t)) if t > 0 => Some(r1(100.0 * u as f64 / t as f64)),
        _ => None,
    };
    let pwr_pct = match (g.power, g.limit) {
        (Some(p), Some(l)) if l > 0 => Some(r1(100.0 * p as f64 / l as f64)),
        _ => None,
    };
    View {
        g,
        mem_pct,
        pwr_pct,
        lv_mem: lvl(mem_pct, MEM_TH),
        lv_bw: lvl(g.mem_util.map(f64::from), MEM_TH),
        lv_gpu: lvl(g.gpu_util.map(f64::from), GPU_TH),
        lv_pwr: lvl(pwr_pct, GPU_TH),
        power_status: format!("{} / {}", w(g.power), w(g.limit)),
    }
}

fn device_lines(f: &Frame, ctx: &Ctx, width: usize, color: bool) -> Vec<String> {
    let mut lines = vec![host::local_time_string()];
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
    let model_hdr = if cfg!(windows) { "    TCC/WDDM " } else { "Persistence-M" };
    lines.push("├───────────────────────────────┬──────────────────────┬──────────────────────┤".into());
    lines.push(format!("│ GPU  Name        {model_hdr}│ Bus-Id        Disp.A │ Volatile Uncorr. ECC │"));
    lines.push("│ Fan  Temp  Perf  Pwr:Usage/Cap│         Memory-Usage │ GPU-Util  Compute M. │".into());
    lines.push("╞═══════════════════════════════╪══════════════════════╪══════════════════════╡".into());

    let views: Vec<View> = f.gpus.iter().map(view).collect();
    let sep = "├───────────────────────────────┼──────────────────────┼──────────────────────┤";
    for (i, v) in views.iter().enumerate() {
        let g = v.g;
        if i > 0 {
            lines.push(sep.into());
        }
        let mem = |x: Option<u64>| bytes2human(x, 1);
        let rows = [
            format!(
                "│ {:>3}  {} {} │ {} {} │ {} │",
                g.idx, ljust(&g.name, 19), rjust(&g.model, 4), ljust(&g.bus, 16), rjust(&g.display, 3), rjust(&g.ecc, 20)
            ),
            format!(
                "│ {}  {}  {} {} │ {} │ {}  {} │",
                rjust(&fan_str(g.fan), 3),
                rjust(&g.temp.map_or(NA.into(), |t| format!("{t}C")), 4),
                center(&g.pstate, 4),
                rjust(&v.power_status, 13),
                rjust(&format!("{} / {}", mem(g.mem_used), mem(g.mem_total)), 20),
                rjust(&pct_str_i(g.gpu_util), 7),
                rjust(&g.compute, 11)
            ),
        ];
        let code = LEVEL[v.lv_mem.max(v.lv_gpu)];
        for r in rows {
            lines.push(r.split('│').map(|c| paint(c, code, color)).collect::<Vec<_>>().join("│"));
        }
    }
    lines.push("╘═══════════════════════════════╧══════════════════════╧══════════════════════╛".into());
    if width >= 100 {
        add_bars(&mut lines, &views, width - 79, color);
    }
    lines
}

fn tstr(s: Option<u64>) -> String {
    s.map_or(NA.into(), |s| timedelta2human(s, false))
}

fn fan_str(f: Option<u32>) -> String {
    match f {
        Some(v) if v >= 100 => "MAX".into(),
        v => pct_str_i(v),
    }
}

/// Right-hand MEM/MBW/UTL/PWR bar charts, merged into the box-drawing frame of the left table.
fn add_bars(lines: &mut [String], views: &[View], rem: usize, color: bool) {
    let mut y = 7;
    let (lw, rw) = ((rem - 6 + 1) / 2 - 1, (rem - 6) / 2 + 1);
    for (i, v) in views.iter().enumerate() {
        let g = v.g;
        if i > 0 {
            lines[y] = format!("{}┼{}┤", &lines[y].chars().take(lines[y].chars().count() - 1).collect::<String>(), "─".repeat(rem - 1));
            y += 1;
        } else {
            lines[y - 1] = format!("{}╪{}╕", &lines[y - 1].chars().take(lines[y - 1].chars().count() - 1).collect::<String>(), "═".repeat(rem - 1));
        }
        let int = |x: Option<u32>| x.map_or(Pct::Na, |v| Pct::Int(v as i64));
        let mem_human = bytes2human(g.mem_used, 1);
        let clk = |c: Option<u32>| format!("@ {}MHz", c.map_or(NA.into(), |c| c.to_string()));
        let wide = rem >= 44;
        // (prefix, value, level, width, extra)
        let matrix: Vec<Vec<(&str, Pct, usize, usize, String)>> = if wide {
            vec![
                vec![
                    ("MEM", opt_pct(v.mem_pct), v.lv_mem, lw, mem_human),
                    ("MBW", int(g.mem_util), v.lv_bw, rw, clk(g.mem_clk)),
                ],
                vec![
                    ("UTL", int(g.gpu_util), v.lv_gpu, lw, clk(g.sm_clk)),
                    ("PWR", opt_pct(v.pwr_pct), v.lv_pwr, rw, v.power_status.split(" / ").next().unwrap().to_string()),
                ],
            ]
        } else {
            vec![
                vec![("MEM", opt_pct(v.mem_pct), v.lv_mem, rem - 3, mem_human)],
                vec![("UTL", int(g.gpu_util), v.lv_gpu, rem - 3, clk(g.sm_clk))],
            ]
        };
        if wide {
            lines[y - 1] = put_from_end(&lines[y - 1], rw + 4, if i > 0 { "┼" } else { "╤" });
        }
        for (dy, row) in matrix.iter().enumerate() {
            for (prefix, val, lv, w, extra) in row {
                let extra = if extra.contains(NA) { "" } else { extra.as_str() };
                let bar = make_bar_chart(prefix, *val, *w, extra, !extra.ends_with("MHz"), " ");
                lines[y + dy] += &format!(" {} │", paint(&bar, LEVEL[*lv], color));
            }
        }
        if i == views.len() - 1 {
            let e = y + matrix.len();
            lines[e] = format!("{}╧{}╛", &lines[e].chars().take(lines[e].chars().count() - 1).collect::<String>(), "═".repeat(rem - 1));
            if wide {
                lines[e] = put_from_end(&lines[e], rw + 4, "╧");
            }
        }
        y += matrix.len();
    }
}

fn host_lines(f: &Frame, width: usize, color: bool) -> Vec<String> {
    let load = format!("Load Average: {} {} {}", " 0.00", " 0.00", " 0.00"); // Windows has no load average (psutil reports zeros)
    let wr = len(&load) + 4;
    let wl = width - 2 - wr;
    let cpu = format!(
        "[ {} ]",
        make_bar_chart("CPU", Pct::Float(r1(f.cpu)), wl - 4, &format!("UPTIME: {}", timedelta2human(f.uptime, true)), false, " ")
    );
    let mem = format!(
        "[ {} ]",
        make_bar_chart("MEM", Pct::Float(r1(f.mem_pct)), wl - 4, &format!("USED: {}", bytes2human(Some(f.mem_used), GIB)), false, " ")
    );
    let swp = format!("[ {} ]", make_bar_chart("SWP", Pct::Float(r1(f.swap_pct)), wr - 4, "", false, ""));
    vec![
        format!("{}  {}", paint(&cpu, "1;36", color), paint(&format!("( {load} )"), "1", color)),
        format!("{}  {}", paint(&mem, "1;35", color), paint(&swp, "1;34", color)),
    ]
}

/// Column sort orders, same keys as nvitop: (name, key, reverse by default, header label, header offset).
pub const ORDERS: [(&str, char, bool, &str, usize); 9] = [
    ("natural", 'n', false, "ID", 3),
    ("pid", 'p', false, "PID", 10),
    ("username", 'u', false, "USER", 19),
    ("gpu_memory", 'g', true, "GPU-MEM", 25),
    ("sm_utilization", 's', true, "SM", 34),
    ("gpu_memory_utilization", 'b', true, "GMBW", 38),
    ("cpu_percent", 'c', true, "CPU%", 44),
    ("memory_percent", 'm', true, "MEM%", 50),
    ("time", 't', true, "TIME", 56),
];

#[derive(Default)]
pub struct UiState {
    pub order: usize,
    pub reverse: bool,
    pub sel: Option<(u32, u32)>, // (device, pid) of the selected process
}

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

fn process_lines(f: &Frame, ctx: &Ctx, w: usize, color: bool, st: &UiState) -> (Vec<String>, Option<usize>) {
    let procs = sorted(f, st);
    let time_len = procs.iter().map(|p| len(&tstr(p.secs))).max().unwrap_or(4).max(4);
    let time_hdr = format!("{}TIME", " ".repeat(time_len - 4));
    let hosth = ["%CPU", "%MEM", &time_hdr, "COMMAND"].join("  ");
    let mut lines = vec![String::new(), format!("╒{}╕", "═".repeat(w - 2))];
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
    let hdr: Vec<char> = format!("│ GPU     PID      USER  GPU-MEM SM% GMBW%  {} │", ljust(&hosth, w - 46)).chars().collect();
    let (_, _, rev_default, label, mut off) = ORDERS[st.order];
    if st.order == 8 {
        off += len(&time_hdr) - 4;
    }
    let mark = format!("{label}{}", if rev_default ^ st.reverse { '▼' } else { '▲' });
    let at = off - 1;
    let end = (at + len(&mark)).min(hdr.len());
    lines.push(format!(
        "{}{}{}",
        hdr[..at].iter().collect::<String>(),
        paint(&mark.chars().take(end - at).collect::<String>(), "1;4", color),
        hdr[end..].iter().collect::<String>()
    ));
    lines.push(format!("╞{}╡", "═".repeat(w - 2)));
    if procs.is_empty() {
        lines.push(format!("│ {} │", ljust(" No running processes found ", w - 4)));
        lines.push(format!("╘{}╛", "═".repeat(w - 2)));
        return (lines, None);
    }
    let (mut prev, hw, mut sel_line) = (None, w - 45, None);
    for p in procs {
        if prev.is_some_and(|d| d != p.dev) {
            lines.push(format!("├{}┤", "─".repeat(w - 2)));
        }
        prev = Some(p.dev);
        let selected = st.sel == Some((p.dev, p.pid));
        let c = color && !selected; // the highlight is one reverse-video span, so no nested colours inside it
        let cpu = if p.cpu < 1000.0 { format!("{:.1}", p.cpu) } else if p.cpu < 10000.0 { format!("{}", p.cpu as u64) } else { "9999+".into() };
        let host_info = format!("{:>5} {:>5}  {}  {}", cpu, format!("{:.1}", p.mem_pct), rjust(&tstr(p.secs), time_len), p.command);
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
        let code = f.gpus.iter().find(|g| g.idx == p.dev).map_or("33", |g| {
            let v = view(g);
            LEVEL[v.lv_mem.max(v.lv_gpu)]
        });
        let row = format!("│{} {} │", paint(&format!("{:>4}", p.dev), code, c), info);
        if selected {
            sel_line = Some(lines.len());
            lines.push(if color { format!("\x1b[7m{row}\x1b[0m") } else { row });
        } else {
            lines.push(row);
        }
    }
    lines.push(format!("╘{}╛", "═".repeat(w - 2)));
    (lines, sel_line)
}

/// Returns the frame as lines plus the line index of the selected process (if any).
pub fn render(f: &Frame, ctx: &Ctx, width: usize, color: bool, st: &UiState) -> (Vec<String>, Option<usize>) {
    let mut l = device_lines(f, ctx, width, color);
    let w = if f.gpus.is_empty() || width < 100 { 79 } else { width };
    l.extend(host_lines(f, w, color));
    let base = l.len();
    let (p, sel) = process_lines(f, ctx, w, color, st);
    l.extend(p);
    (l, sel.map(|s| s + base))
}

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        term::restore();
    }
}

/// Draw `f` into the terminal, rewriting only rows that changed (one write per frame). `top` keeps the selected row on screen.
fn draw(f: &Frame, ctx: &Ctx, st: &UiState, status: &str, ascii_only: bool, shown: &mut Vec<String>, size: &mut (u16, u16), top: &mut usize) {
    let (cols, rows) = term::size().unwrap_or((79, 24));
    let (mut lines, sel) = render(f, ctx, (cols as usize).max(79), true, st);
    if !status.is_empty() {
        lines.push(status.to_string());
    }
    let rows = rows as usize;
    match sel {
        Some(s) if s < *top => *top = s,
        Some(s) if s >= *top + rows => *top = s + 1 - rows,
        None => *top = 0,
        _ => {}
    }
    *top = (*top).min(lines.len().saturating_sub(rows));
    let view: Vec<String> = lines.into_iter().skip(*top).take(rows).map(|l| if ascii_only { ascii(&l) } else { l }).collect();
    let mut buf = String::new();
    if (cols, rows as u16) != *size {
        *size = (cols, rows as u16);
        shown.clear();
        buf.push_str("\x1b[2J");
    }
    for (y, l) in view.iter().enumerate() {
        if shown.get(y) != Some(l) {
            let _ = write!(buf, "\x1b[{};1H{l}\x1b[0m\x1b[K", y + 1);
        }
    }
    if view.len() < shown.len() {
        let _ = write!(buf, "\x1b[{};1H\x1b[J", view.len() + 1);
    }
    *shown = view;
    term::write(&buf);
}

enum Act {
    Quit,
    Redraw,
    Nothing,
}

/// nvitop's process-panel keys: arrows/Home/End select, Esc clears, `n p u g s b c m t` sort, `,` `.` cycle, `/` reverses,
/// `T` terminate and `K` kill (asks `y` to confirm).
fn on_key(k: Key, f: &Frame, st: &mut UiState, pending: &mut Option<(u32, bool)>, status: &mut String, page: usize) -> Act {
    if k == Key::CtrlC {
        return Act::Quit;
    }
    if let Some((pid, force)) = pending.take() {
        *status = if k == Key::Char('y') {
            match host::terminate(pid, force) {
                Ok(()) => format!(" Sent {} to process {pid}.", if force { "SIGKILL" } else { "SIGTERM" }),
                Err(e) => format!(" Failed to {} process {pid}: {e}", if force { "kill" } else { "terminate" }),
            }
        } else {
            String::new()
        };
        return Act::Redraw;
    }
    status.clear();
    let order = sorted(f, st);
    let pos = st.sel.and_then(|s| order.iter().position(|p| (p.dev, p.pid) == s));
    let mut go = |i: usize| st.sel = order.get(i.min(order.len().saturating_sub(1))).map(|p| (p.dev, p.pid));
    match k {
        Key::Char('q' | 'Q') => return Act::Quit,
        Key::Esc => st.sel = None,
        Key::Down => go(pos.map_or(0, |p| p + 1)),
        Key::Up => go(pos.map_or(usize::MAX, |p| p.saturating_sub(1))),
        Key::PageDown => go(pos.map_or(0, |p| p + page)),
        Key::PageUp => go(pos.map_or(0, |p| p.saturating_sub(page))),
        Key::Home => go(0),
        Key::End => go(usize::MAX),
        Key::Char('/') => st.reverse = !st.reverse,
        Key::Char(c @ (',' | '.')) => {
            st.order = if c == '.' { (st.order + 1) % ORDERS.len() } else { (st.order + ORDERS.len() - 1) % ORDERS.len() };
            st.reverse = false;
        }
        Key::Char(c @ ('T' | 'K')) => match pos.map(|p| order[p]) {
            Some(p) => {
                *pending = Some((p.pid, c == 'K'));
                *status = format!(" {} process {} ({})? [y/N]", if c == 'K' { "Kill" } else { "Terminate" }, p.pid, cut_string(&p.command, 40, "..", false));
            }
            None => *status = " Select a process first (Up/Down).".into(),
        },
        Key::Char(c) => match ORDERS.iter().position(|o| o.1 == c) {
            Some(i) => {
                st.order = i;
                st.reverse = false;
            }
            None => return Act::Nothing,
        },
        _ => return Act::Nothing,
    }
    Act::Redraw
}

pub fn monitor(nv: &Nvml, devs: &[(u32, Dev)], ctx: &Ctx, hs: &mut host::Host, interval: f64, ascii_only: bool, mut prev_cpu: (u64, u64)) {
    if !term::enter() {
        eprintln!("nvitop-rs: cannot take over the terminal");
        return;
    }
    let _restore = Restore;
    // The release profile aborts on panic (no unwinding), so put the terminal back before the message prints.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        term::restore();
        default_hook(info);
    }));
    let period = Duration::from_secs_f64(interval);
    let (mut prev_gpus, mut last_slow): (Vec<Gpu>, Option<Instant>) = (Vec::new(), None);
    let (mut shown, mut size, mut top) = (Vec::<String>::new(), (0u16, 0u16), 0usize);
    let (mut st, mut pending, mut status) = (UiState::default(), None, String::new());
    loop {
        let started = Instant::now();
        let now_cpu = host::cpu_sample();
        let cpu = host::cpu_percent(prev_cpu, now_cpu);
        prev_cpu = now_cpu;
        // Slow-changing NVML fields (fan, temperature, ...) are re-read every 5 s, like nvitop's cache.
        let slow = last_slow.is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
        if slow {
            last_slow = Some(Instant::now());
        }
        let frame = collect(nv, devs, hs, cpu, &prev_gpus, slow);
        prev_gpus = frame.gpus.clone();
        if st.sel.is_some_and(|s| !frame.procs.iter().any(|p| (p.dev, p.pid) == s)) {
            st.sel = None; // the selected process is gone
        }
        draw(&frame, ctx, &st, &status, ascii_only, &mut shown, &mut size, &mut top);
        // Sleep until the next tick, but react to keys immediately.
        while let Some(left) = period.checked_sub(started.elapsed()) {
            match term::poll(left) {
                None => break,
                Some(Event::Key(k)) => match on_key(k, &frame, &mut st, &mut pending, &mut status, (size.1 as usize).saturating_sub(8).max(1)) {
                    Act::Quit => return,
                    Act::Redraw => draw(&frame, ctx, &st, &status, ascii_only, &mut shown, &mut size, &mut top),
                    Act::Nothing => {}
                },
                Some(Event::Resize) => draw(&frame, ctx, &st, &status, ascii_only, &mut shown, &mut size, &mut top),
            }
        }
    }
}
