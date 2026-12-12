//! The full-screen views of the live monitor besides the main one: help, process tree, process environment and
//! per-process metrics. Layouts follow nvitop's screens.
use crate::collect::{dev_label, Frame, Proc};
use crate::fmt::*;
use crate::graph::{self, Graph};
use crate::host;
use crate::ui::{gpu_th, mem_th, paint};
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------------------------------------------------
// help

pub fn help_lines(readonly: bool, color: bool) -> Vec<String> {
    let (g, m) = (gpu_th(), mem_th());
    let text = format!(
        "nvitop-rs {} - port of nvitop (C) Xuehai Pan, 2021-2026.
Released under the GNU GPLv3 License.

GPU Process Type: C: Compute, G: Graphics, X: Mixed.

Device coloring rules by loading intensity:
  - GPU utilization: light < {:2}% <= moderate < {:2}% <= heavy.
  - GPU-MEM percent: light < {:2}% <= moderate < {:2}% <= heavy.

      a f c: change display mode                h ?: show this help screen
       F5 r: force refresh window                 q: quit

     Arrows: scroll process list              Space: tag/untag current process
       Home: select the first process           Esc: clear process selection
        End: select the last process       Ctrl-C I: interrupt selected process
                                                  K: kill selected process
   Ctrl-A ^: scroll to left most                  T: terminate selected process
   Ctrl-E $: scroll to right most                 e: show process environment
   PageUp [: scroll entire screen up              t: toggle tree-view screen
 PageDown ]: scroll entire screen down        Enter: show process metrics

      Wheel: scroll process list        Shift-Wheel: scroll horizontally
        Tab: scroll process list         Ctrl-Wheel: fast scroll (5x)

      on oN: sort by GPU-INDEX
      op oP: sort by PID                      ob oB: sort by %GMBW
      ou oU: sort by USER                     oc oC: sort by %CPU
      og oG: sort by GPU-MEM                  om oM: sort by %MEM
      os oS: sort by %SM                      ot oT: sort by TIME
        , .: select sort column                   /: invert sort order

Press any key to return.",
        env!("CARGO_PKG_VERSION"),
        g.0 as u32, g.1 as u32, m.0 as u32, m.1 as u32
    );
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    if color {
        for i in [0, 1, lines.len() - 1] {
            lines[i] = paint(&lines[i], "1;36", true);
        }
        if readonly {
            for l in lines.iter_mut().filter(|l| l.contains("interrupt selected") || l.contains("kill selected") || l.contains("terminate selected")) {
                *l = paint(l, "2", true);
            }
        }
    }
    lines
}

// ---------------------------------------------------------------------------------------------------------------------
// tree view

pub struct TreeRow {
    pub pid: u32,
    pub gpu: bool,
    pub fixed: String, // columns up to COMMAND
    pub cmd: String,   // tree prefix + command, the part that scrolls horizontally
    pub user: String,
    pub command: String,
}

/// Ancestors of every GPU process, merged into a forest (children sorted by PID) and flattened with box-drawing prefixes.
pub fn tree_rows(f: &Frame, hs: &mut host::Host) -> (String, Vec<TreeRow>) {
    let table: HashMap<u32, host::ProcNode> = host::proc_table().into_iter().map(|n| (n.pid, n)).collect();
    let mut gpu_dev: HashMap<u32, Vec<String>> = HashMap::new();
    for p in &f.procs {
        let l = dev_label(p.dev);
        let e = gpu_dev.entry(p.pid).or_default();
        if !e.contains(&l) {
            e.push(l);
        }
    }
    let mut set: HashSet<u32> = HashSet::new();
    for &pid in gpu_dev.keys() {
        let mut p = pid;
        while set.insert(p) {
            match table.get(&p).map(|n| n.ppid) {
                Some(pp) if pp != 0 && pp != p && table.contains_key(&pp) => p = pp,
                _ => break,
            }
        }
    }
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut roots = Vec::new();
    for &pid in &set {
        match table.get(&pid).map(|n| n.ppid).filter(|pp| set.contains(pp) && *pp != pid) {
            Some(pp) => children.entry(pp).or_default().push(pid),
            None => roots.push(pid),
        }
    }
    roots.sort_unstable();
    children.values_mut().for_each(|c| c.sort_unstable());

    let mut order: Vec<(u32, String)> = Vec::new(); // (pid, prefix)
    let mut stack: Vec<(u32, String, String, bool, bool)> = roots.iter().rev().map(|&r| (r, String::new(), String::new(), true, true)).collect();
    let mut seen = HashSet::new();
    while let Some((pid, cont, connector, _last, _root)) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        order.push((pid, format!("{cont}{connector}")));
        let kids = children.get(&pid).cloned().unwrap_or_default();
        let n = kids.len();
        let child_cont = format!("{cont}{}", if connector.is_empty() { "" } else if connector.starts_with('└') { "   " } else { "│  " });
        for (i, &k) in kids.iter().enumerate().rev() {
            stack.push((k, child_cont.clone(), if i + 1 == n { "└─ " } else { "├─ " }.to_string(), i + 1 == n, false));
        }
    }
    let pids: Vec<u32> = order.iter().map(|o| o.0).collect();
    hs.refresh(&pids);
    let infos: Vec<_> = order.iter().map(|(pid, prefix)| (*pid, prefix.clone(), hs.process(*pid))).collect();
    let uw = infos.iter().map(|(_, _, i)| i.as_ref().map_or(3, |i| len(&i.user))).max().unwrap_or(4).max(5);
    let dw = gpu_dev.values().map(|d| len(&format!("GPU {}", d.join(",")))).max().unwrap_or(6).max(6);
    let header = format!("{}  {}  {}  {}  {}  {}  {}  COMMAND", rjust("PID", 5), ljust("USER", uw), rjust("DEVICE", dw), rjust("NLWP", 4), rjust("%CPU", 4), rjust("%MEM", 4), rjust("TIME", 8));
    let rows = infos
        .into_iter()
        .map(|(pid, prefix, info)| {
            let dev = gpu_dev.get(&pid).map_or("Host".to_string(), |d| format!("GPU {}", d.join(",")));
            let nlwp = table.get(&pid).map_or(NA.to_string(), |n| n.threads.to_string());
            let (user, cpu, mem, time, cmd) = match &info {
                Some(i) => (i.user.clone(), format!("{:.1}", i.cpu), format!("{:.1}", i.mem_pct), i.secs.map_or(NA.to_string(), |s| timedelta2human(s, false)), i.command.clone()),
                None => (NA.to_string(), "0.0".into(), "0.0".into(), NA.to_string(), "No Such Process".to_string()),
            };
            TreeRow {
                user: user.clone(),
                command: cmd.clone(),
                pid,
                gpu: gpu_dev.contains_key(&pid),
                fixed: format!("{:>5}  {}  {}  {:>4}  {:>4}  {:>4}  {:>8}  ", pid, ljust(&user, uw), rjust(&dev, dw), nlwp, cpu, mem, time),
                cmd: format!("{prefix}{cmd}"),
            }
        })
        .collect();
    (header, rows)
}

// ---------------------------------------------------------------------------------------------------------------------
// environment

pub fn environ_header(pid: u32, user: &str, ty: Option<&str>, command: &str) -> String {
    let kind = match ty {
        Some("C") => "GPU: Compute",
        Some("G") => "GPU: Graphics",
        Some(_) => "GPU: Mixed",
        None => "Host",
    };
    format!("Environment of process {pid} ({user}@{kind}): {command}")
}

/// Header, a blank line, then `KEY=value` sorted by name.
pub fn environ_lines(pid: u32, header: String, color: bool) -> Vec<String> {
    let mut v = vec![header, String::new()];
    match host::environ(pid) {
        Ok(mut env) => {
            env.sort();
            v.extend(env.into_iter().map(|(k, val)| format!("{}={}", paint(&host::printable(&k), "1;36", color), host::printable(&val))));
        }
        Err(_) => v.push("Could not read process environment.".to_string()),
    }
    v
}

// ---------------------------------------------------------------------------------------------------------------------
// process metrics

pub struct Metrics {
    pub key: crate::ui::Sel,
    cpu: Graph,
    host_mem: Graph,
    gpu_mem: Graph,
    sm: Graph,
    total_host: u64,
    total_gpu: Option<u64>,
}

impl Metrics {
    pub fn new(key: crate::ui::Sel, total_host: u64, total_gpu: Option<u64>) -> Self {
        Metrics {
            key,
            cpu: Graph::new(1000.0, false, true, Some(10.0), Some(100.0)),
            host_mem: Graph::new(total_host as f64, true, true, None, None),
            gpu_mem: Graph::new(total_gpu.unwrap_or(1) as f64, false, true, None, None),
            sm: Graph::new(100.0, true, true, None, None),
            total_host,
            total_gpu,
        }
    }

    pub fn feed(&mut self, p: Option<&Proc>) {
        self.cpu.add(p.map(|p| p.cpu));
        self.host_mem.add(p.map(|p| p.rss as f64));
        self.gpu_mem.add(p.and_then(|p| p.mem).map(|m| m as f64));
        self.sm.add(p.and_then(|p| p.sm).map(f64::from));
    }

    /// `codes`: the process's device colours from `ui::dev_codes` (name, GPU memory level, utilisation level).
    pub fn lines(&self, p: &Proc, user_host: &str, width: usize, rows: usize, codes: [&str; 3], color: bool) -> Vec<String> {
        let width = width.max(79);
        let (lw, rw) = ((width - 3) / 2, width - 3 - (width - 3) / 2);
        let total_h = rows.saturating_sub(8).max(6);
        let upper = (total_h / 2).saturating_sub(1).max(3);
        let lower = total_h.saturating_sub(upper).max(3);
        let mut out = Vec::new();
        out.push(format!("╒{}╕", "═".repeat(width - 2)));
        let ctx_len = len(user_host);
        out.push(format!("│ {}{} │", ljust("Process:", width - 4 - ctx_len), paint(user_host, "1", color)));
        // Columns are sized by their value, header right-aligned above it, like nvitop's metrics screen.
        let na_or = |v: Option<u32>| v.map_or(NA.to_string(), |v| v.to_string());
        let mem_human = p.mem.map_or(if cfg!(windows) { "WDDM:N/A".to_string() } else { NA.to_string() }, |m| bytes2human(Some(m), 1));
        let time = p.secs.map_or(NA.to_string(), |s| timedelta2human(s, false));
        let user: String = if len(&p.user) > 32 { format!("{}+", p.user.chars().take(31).collect::<String>()) } else { p.user.clone() };
        let columns: [(&str, String); 11] = [
            (" GPU", rjust(&dev_label(p.dev), 4)),
            ("PID  ", format!("{} {}", rjust(&p.pid.to_string(), 3), p.ty)),
            ("USER", rjust(&user, 4)),
            (" GPU-MEM", rjust(&mem_human, 8)),
            (" %SM", rjust(&na_or(p.sm), 4)),
            ("%GMBW", rjust(&na_or(p.mem_util), 5)),
            ("%ENC", rjust(&na_or(p.enc), 4)),
            ("%DEC", rjust(&na_or(p.dec), 4)),
            ("  %CPU", rjust(&format!("{:.1}%", p.cpu), 6)),
            (" %MEM", rjust(&format!("{:.1}%", p.mem_pct), 5)),
            (" TIME", rjust(&format!(" {time}"), 5)),
        ];
        let (mut header, mut fields, mut fits) = (String::new(), String::new(), true);
        for (i, (col, val)) in columns.iter().enumerate() {
            let w = len(val);
            if 1 + len(&fields) + w >= width - 2 {
                fits = false;
                break;
            }
            let sep = if i == 0 { "" } else { " " };
            header = format!("{header}{sep}{}", rjust(col, w));
            fields = format!("{fields}{sep}{val}");
        }
        let x = 1 + len(&fields) + 2;
        let (mut head_line, mut row) = (header, fields);
        let mut visible = len(&row); // without the colour codes the command may get
        if fits && x + 4 < width - 2 {
            let room = width - x - 2;
            head_line = format!("{head_line}  {}", ljust(&cut_string("COMMAND", room, "..", false), room));
            let cmd = ljust(&cut_string(&p.command, room, "..", false), room);
            visible += 2 + len(&cmd);
            row = format!("{row}  {}", if p.gone { paint(&cmd, "31", color) } else if p.noperm { paint(&cmd, "33", color) } else { cmd });
        }
        out.push(format!("│{}│", ljust(&head_line, width - 2)));
        out.push(format!("╞{}╡", "═".repeat(width - 2)));
        let pad = (width - 2).saturating_sub(visible);
        // the device column takes the device's load colour
        let head: String = row.chars().take(4).collect();
        let rest: String = row.chars().skip(4).collect();
        out.push(format!("│{}{rest}{}│", paint(&head, codes[0], color), " ".repeat(pad)));
        out.push(format!("╞{}╤{}╡", "═".repeat(lw), "═".repeat(rw)));

        let total_host_h = bytes2human(Some(self.total_host), 1);
        let hm = |v: f64| format!("{} ({:.1}%)", bytes2human(Some(v as u64), 1), r1(100.0 * v / self.total_host as f64));
        let gm = |v: f64| match self.total_gpu {
            Some(t) if t > 0 => format!("{} ({:.1}%)", bytes2human(Some(v as u64), 1), r1(100.0 * v / t as f64)),
            _ => bytes2human(Some(v as u64), 1),
        };
        let na = |g: &Graph, f: &dyn Fn(f64) -> String| g.last().map_or(NA.to_string(), f);
        let na_max = |g: &Graph, w: usize, f: &dyn Fn(f64) -> String| g.max(w).map_or(NA.to_string(), f);
        // (graph, width, upper?, current label, max label, scale)
        let host_total = |v: f64| format!("{} / {}", hm(v), total_host_h);
        let gpu_total = |v: f64| match self.total_gpu {
            Some(t) => format!("{} / {}", gm(v), bytes2human(Some(t), 1)),
            None => NA.to_string(),
        };
        let panels: [(&Graph, usize, bool, String, String, f64); 4] = [
            (&self.cpu, lw, true, format!("CPU: {}", na(&self.cpu, &|v| format!("{v:.1}%"))), format!("MAX CPU: {}", na_max(&self.cpu, lw, &|v| format!("{v:.1}%"))), 0.1),
            (&self.gpu_mem, rw, true, format!("GPU-MEM: {}", na(&self.gpu_mem, &gm)), format!("MAX GPU-MEM: {}", na_max(&self.gpu_mem, rw, &gpu_total)), 1.0),
            (&self.host_mem, lw, false, format!("HOST-MEM: {}", na(&self.host_mem, &hm)), format!("MAX HOST-MEM: {}", na_max(&self.host_mem, lw, &host_total)), 1.0),
            (&self.sm, rw, false, format!("GPU-SM: {}", na(&self.sm, &|v| format!("{v:.1}%"))), format!("MAX GPU-SM: {}", na_max(&self.sm, rw, &|v| format!("{v:.1}%"))), 1.0),
        ];
        let block = |(g, w, up, cur, max, scale): &(&Graph, usize, bool, String, String, f64)| -> Vec<String> {
            let h = if *up { upper } else { lower };
            let mut rows: Vec<Vec<char>> = g.lines(*w, h).iter().map(|l| l.chars().collect()).collect();
            let put = |rows: &mut Vec<Vec<char>>, y: usize, text: &str| {
                for (i, c) in text.chars().enumerate().take(*w - 1) {
                    rows[y][1 + i] = c;
                }
            };
            if *up {
                put(&mut rows, 0, max);
                put(&mut rows, 1, &format!("    {cur}"));
            } else {
                put(&mut rows, h - 2, &format!("    {cur}"));
                put(&mut rows, h - 1, max);
            }
            rows.iter().map(|r| r.iter().collect()).collect::<Vec<String>>().into_iter().enumerate().map(|(y, s)| {
                // y-axis tick marks replace the border cell to the left of the graph, written as the leading text
                let tick = graph::yticks(g, h, *scale).into_iter().find(|t| t.0 == y).map(|t| t.1);
                match tick {
                    Some(p) => format!("├╴{}%{}", p, s.chars().skip(2 + len(&p.to_string())).collect::<String>()),
                    None => format!("│{s}"),
                }
            }).collect()
        };
        let (cpu_b, gmem_b, hmem_b, sm_b) = (block(&panels[0]), block(&panels[1]), block(&panels[2]), block(&panels[3]));
        // CPU cyan, host memory magenta, GPU graphs by load level (or a gradient per row with --colorful)
        let tint = |block: Vec<String>, code: &dyn Fn(usize) -> String| -> Vec<String> {
            block.into_iter().enumerate().map(|(y, s)| paint_braille(&s, &code(y), color)).collect()
        };
        let gradient = crate::ui::colorful();
        let row_scale = |g: &Graph, h: usize| g.bound / g.max_bound / h.saturating_sub(1).max(1) as f64;
        let cpu_b = tint(cpu_b, &|_| "36".into());
        let hmem_b = tint(hmem_b, &|_| "35".into());
        let gmem_b = tint(gmem_b, &|y| if gradient { crate::ui::spectrum(upper.saturating_sub(y + 1) as f64 * row_scale(&self.gpu_mem, upper)) } else { codes[1].into() });
        let sm_b = tint(sm_b, &|y| if gradient { crate::ui::spectrum(y as f64 * row_scale(&self.sm, lower)) } else { codes[2].into() });
        // blocks carry their own left border character; join: left block, right block, closing border
        for (l, r) in cpu_b.iter().zip(&gmem_b) {
            out.push(format!("{}{}│", l, r));
        }
        let mut sep: Vec<char> = format!("├{}┼{}┤", "─".repeat(lw), "─".repeat(rw)).chars().collect();
        graph::time_labels(&mut sep, 0, lw);
        graph::time_labels(&mut sep, lw + 1, rw);
        out.push(sep.iter().collect());
        for (l, r) in hmem_b.iter().zip(&sm_b) {
            out.push(format!("{}{}│", l, r));
        }
        out.push(format!("╘{}╧{}╛", "═".repeat(lw), "═".repeat(rw)));
        out
    }
}

/// Colour the braille (graph) characters of a line, leaving borders and labels alone.
fn paint_braille(s: &str, code: &str, on: bool) -> String {
    if !on {
        return s.to_string();
    }
    let (mut out, mut inside) = (String::new(), false);
    for c in s.chars() {
        let braille = ('\u{2800}'..='\u{28ff}').contains(&c);
        if braille != inside {
            out += &if braille { format!("\x1b[{code}m") } else { "\x1b[0m".into() };
            inside = braille;
        }
        out.push(c);
    }
    if inside {
        out += "\x1b[0m";
    }
    out
}

fn r1(x: f64) -> f64 {
    (x * 10.0).round_ties_even() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A red (gone) or yellow (no permission) command once underflowed the padding and panicked.
    #[test]
    fn metrics_of_a_gone_process() {
        let p = Proc { dev: (0, None), pid: 7, ty: "C", mem: None, sm: None, mem_util: None, enc: None, dec: None, user: "N/A".into(), cpu: 0.0, mem_pct: 0.0, rss: 0, secs: None, command: "No Such Process".into(), noperm: false, gone: true };
        let lines = Metrics::new(((0, None), 7), 1 << 30, None).lines(&p, "me@host", 130, 30, ["31", "32", "33"], true);
        assert!(lines.iter().any(|l| l.contains("No Such Process")));
    }
}
