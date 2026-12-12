//! The live monitor: refresh loop, key / mouse handling and drawing of the main screen and the
//! help / tree / environment / metrics screens.
use crate::collect::{collect, Ctx, Filters, Frame, Gpu, Opts as CollectOpts, Target};
use crate::fmt::*;
use crate::host;
use crate::nvml::Nvml;
use crate::screens::{self, Metrics, TreeRow};
use crate::term::{self, Event, Key, Mouse, MouseKind};
use crate::ui::{self, Hist, Hits, Mode, Opts, Sel, UiState, ORDERS};
use std::time::{Duration, Instant};

pub struct Config {
    pub interval: f64,
    pub ascii: bool,
    pub readonly: bool,
    pub mode: Mode,
    pub filters: Filters,
}

#[derive(Clone, Copy, PartialEq)]
enum Screen {
    Main,
    Help,
    Tree,
    Environ,
    Metrics,
}

#[derive(Clone, Copy)]
enum Sig {
    Int,
    Term,
    Kill,
}

enum Act {
    Quit,
    Redraw,
    Refresh, // redraw everything from scratch
    Nothing,
}

struct App {
    cfg: Config,
    st: UiState,
    screen: Screen,
    frame: Frame,
    hist: Hist,
    status: String,
    pending: Option<(Vec<u32>, Sig)>,
    chord_o: bool,
    top: usize,
    hits: Hits,
    tree: (String, Vec<TreeRow>),
    tree_sel: Option<u32>,
    tree_top: usize,
    tree_hoff: usize,
    env: Vec<String>,
    env_top: usize,
    env_hoff: usize,
    env_key: Option<Sel>,
    metrics: Option<Metrics>,
    last_click: Option<(Instant, usize)>,
}

const PAGE_BIG: usize = 1 << 20;

impl App {
    fn order(&self) -> Vec<Sel> {
        ui::sorted(&self.frame, &self.st).iter().map(|p| (p.dev, p.pid)).collect()
    }

    fn proc(&self, k: Sel) -> Option<&crate::collect::Proc> {
        self.frame.procs.iter().find(|p| (p.dev, p.pid) == k)
    }

    /// Move the selection by `d` rows (relative), or to an absolute edge.
    fn select_move(&mut self, d: isize) {
        let order = self.order();
        if order.is_empty() {
            return;
        }
        let pos = self.st.sel.and_then(|s| order.iter().position(|&o| o == s));
        let new = match pos {
            None if d < 0 => order.len() - 1,
            None => 0,
            Some(p) => (p as isize + d).clamp(0, order.len() as isize - 1) as usize,
        };
        self.st.sel = Some(order[if d.unsigned_abs() >= PAGE_BIG { if d < 0 { 0 } else { order.len() - 1 } } else { new }]);
    }

    /// PIDs a T / K / I key acts on: the tagged processes, else the selected one.
    fn targets(&self) -> Vec<u32> {
        let mut v: Vec<u32> = if self.st.tagged.is_empty() { self.st.sel.map(|s| s.1).into_iter().collect() } else { self.st.tagged.iter().map(|s| s.1).collect() };
        v.sort_unstable();
        v.dedup();
        v
    }

    fn ask_signal(&mut self, pids: Vec<u32>, sig: Sig) {
        if self.cfg.readonly {
            self.status = " Disabled in read-only mode.".into();
        } else if pids.is_empty() {
            self.status = " Select a process first (Up/Down).".into();
        } else {
            let (verb, what) = match sig {
                Sig::Int => ("Interrupt", "SIGINT"),
                Sig::Term => ("Terminate", "SIGTERM"),
                Sig::Kill => ("Kill", "SIGKILL"),
            };
            let cmd = self.frame.procs.iter().find(|p| p.pid == pids[0]).filter(|_| pids.len() == 1).map(|p| format!(" ({})", cut_string(&p.command, 40, "..", false))).unwrap_or_default();
            self.status = format!(" {verb} {} ({what}){cmd}? [y/N]", if pids.len() == 1 { format!("process {}", pids[0]) } else { format!("{} processes", pids.len()) });
            self.pending = Some((pids, sig));
        }
    }

    fn do_signal(&mut self, pids: &[u32], sig: Sig) {
        let mut errs = Vec::new();
        for &pid in pids {
            let r = match sig {
                Sig::Int => host::interrupt(pid),
                Sig::Term => host::terminate(pid, false),
                Sig::Kill => host::terminate(pid, true),
            };
            if let Err(e) = r {
                errs.push(format!("{pid}: {e}"));
            }
        }
        let what = match sig {
            Sig::Int => "SIGINT",
            Sig::Term => "SIGTERM",
            Sig::Kill => "SIGKILL",
        };
        self.status = if errs.is_empty() { format!(" Sent {what} to {} process(es).", pids.len()) } else { format!(" Failed: {}", errs.join("; ")) };
    }

    fn key(&mut self, k: Key, rows: usize) -> Act {
        if let Some((pids, sig)) = self.pending.take() {
            if k == Key::Char('y') || k == Key::Char('Y') {
                self.do_signal(&pids, sig);
            } else {
                self.status.clear();
            }
            return Act::Redraw;
        }
        self.status.clear();
        match self.screen {
            Screen::Help => {
                self.screen = Screen::Main;
                Act::Refresh
            }
            Screen::Main => self.key_main(k, rows),
            Screen::Tree => self.key_tree(k, rows),
            Screen::Environ => self.key_environ(k, rows),
            Screen::Metrics => match k {
                Key::Ctrl('c') | Key::Char('q' | 'Q') | Key::Esc | Key::Enter => {
                    self.screen = Screen::Main;
                    self.metrics = None;
                    Act::Refresh
                }
                _ => Act::Nothing,
            },
        }
    }

    fn key_main(&mut self, k: Key, rows: usize) -> Act {
        if std::mem::take(&mut self.chord_o) {
            if let Key::Char(c) = k {
                if let Some(i) = ORDERS.iter().position(|o| o.1 == c.to_ascii_lowercase()) {
                    (self.st.order, self.st.reverse) = (i, c.is_ascii_uppercase());
                    return Act::Redraw;
                }
            }
            return Act::Nothing;
        }
        match k {
            Key::Ctrl('c') => {
                if self.st.sel.is_none() && self.st.tagged.is_empty() {
                    return Act::Quit;
                }
                let t = self.targets();
                self.ask_signal(t, Sig::Int);
            }
            Key::Char('q' | 'Q') => return Act::Quit,
            Key::Char('h' | '?') => self.screen = Screen::Help,
            Key::Char('a') => self.st.mode_idx = 0,
            Key::Char('f') => self.st.mode_idx = 1,
            Key::Char('c') => self.st.mode_idx = 2,
            Key::Char('r' | 'R') | Key::Ctrl('r') | Key::F5 => {
                self.st.sel = None;
                self.st.tagged.clear();
                self.st.host_offset = -1;
                self.top = 0;
                return Act::Refresh;
            }
            Key::PageUp | Key::Char('[') => self.top = self.top.saturating_sub(1),
            Key::PageDown | Key::Char(']') => self.top += 1,
            Key::Left => self.st.host_offset = (self.st.host_offset - 2).max(-1),
            Key::Right => self.st.host_offset += 2,
            Key::Ctrl('a') | Key::Char('^') => self.st.host_offset = -1,
            Key::Ctrl('e') | Key::Char('$') => self.st.host_offset = PAGE_BIG as isize,
            Key::Up | Key::BackTab => self.select_move(-1),
            Key::Down | Key::Tab => self.select_move(1),
            Key::Home => self.select_move(-(PAGE_BIG as isize)),
            Key::End => self.select_move(PAGE_BIG as isize),
            Key::Esc => {
                self.st.sel = None;
                self.st.tagged.clear();
            }
            Key::Char(' ') => {
                if let Some(s) = self.st.sel {
                    if !self.st.tagged.remove(&s) {
                        self.st.tagged.insert(s);
                    }
                    self.select_move(1);
                }
            }
            Key::Char(',' | '<') => {
                self.st.order = (self.st.order + ORDERS.len() - 1) % ORDERS.len();
                self.st.reverse = false;
            }
            Key::Char('.' | '>') => {
                self.st.order = (self.st.order + 1) % ORDERS.len();
                self.st.reverse = false;
            }
            Key::Char('/') => self.st.reverse = !self.st.reverse,
            Key::Char('o') => self.chord_o = true,
            Key::Char('I') => {
                let t = self.targets();
                self.ask_signal(t, Sig::Int);
            }
            Key::Char('T') => {
                let t = self.targets();
                self.ask_signal(t, Sig::Term);
            }
            Key::Char('K') => {
                let t = self.targets();
                self.ask_signal(t, Sig::Kill);
            }
            Key::Char('e') => match self.st.sel.and_then(|s| self.proc(s)) {
                Some(p) => {
                    self.env = screens::environ_lines(p, true);
                    (self.env_top, self.env_hoff, self.env_key, self.screen) = (0, 0, self.st.sel, Screen::Environ);
                    return Act::Refresh;
                }
                None => self.status = " Select a process first (Up/Down).".into(),
            },
            Key::Char('t') => {
                self.tree_sel = self.st.sel.map(|s| s.1);
                (self.tree_top, self.tree_hoff, self.screen) = (0, 0, Screen::Tree);
                return Act::Refresh;
            }
            Key::Enter => match self.st.sel {
                Some(s) if self.proc(s).is_some() => {
                    let total_gpu = self.frame.gpus.iter().find(|g| g.id() == s.0).and_then(|g| g.mem_total);
                    self.metrics = Some(Metrics::new(s, self.frame.mem.total, total_gpu));
                    self.screen = Screen::Metrics;
                    return Act::Refresh;
                }
                _ => self.status = " Select a process first (Up/Down).".into(),
            },
            _ => return Act::Nothing,
        }
        let _ = rows;
        Act::Redraw
    }

    fn key_tree(&mut self, k: Key, rows: usize) -> Act {
        let pids: Vec<u32> = self.tree.1.iter().map(|r| r.pid).collect();
        let pos = self.tree_sel.and_then(|s| pids.iter().position(|&p| p == s));
        let mv = |pos: Option<usize>, d: isize| -> Option<u32> {
            if pids.is_empty() {
                return None;
            }
            let n = match pos {
                None if d < 0 => pids.len() - 1,
                None => 0,
                Some(p) => (p as isize + d).clamp(0, pids.len() as isize - 1) as usize,
            };
            Some(pids[if d.unsigned_abs() >= PAGE_BIG { if d < 0 { 0 } else { pids.len() - 1 } } else { n }])
        };
        let page = rows.saturating_sub(2).max(1) as isize;
        match k {
            Key::Ctrl('c') | Key::Char('q' | 'Q' | 't') => {
                self.screen = Screen::Main;
                return Act::Refresh;
            }
            Key::Up | Key::BackTab | Key::PageUp | Key::Char('[') => self.tree_sel = mv(pos, if matches!(k, Key::PageUp | Key::Char('[')) { -page } else { -1 }),
            Key::Down | Key::Tab | Key::PageDown | Key::Char(']') => self.tree_sel = mv(pos, if matches!(k, Key::PageDown | Key::Char(']')) { page } else { 1 }),
            Key::Home => self.tree_sel = mv(pos, -(PAGE_BIG as isize)),
            Key::End => self.tree_sel = mv(pos, PAGE_BIG as isize),
            Key::Esc => self.tree_sel = None,
            Key::Left => self.tree_hoff = self.tree_hoff.saturating_sub(2),
            Key::Right => self.tree_hoff += 2,
            Key::Ctrl('a') | Key::Char('^') => self.tree_hoff = 0,
            Key::Char('I') | Key::Char('T') | Key::Char('K') => {
                let sig = match k {
                    Key::Char('I') => Sig::Int,
                    Key::Char('T') => Sig::Term,
                    _ => Sig::Kill,
                };
                let t: Vec<u32> = self.tree_sel.into_iter().collect();
                self.ask_signal(t, sig);
            }
            _ => return Act::Nothing,
        }
        Act::Redraw
    }

    fn key_environ(&mut self, k: Key, rows: usize) -> Act {
        let page = rows.saturating_sub(2).max(1);
        match k {
            Key::Ctrl('c') | Key::Char('q' | 'Q') | Key::Esc => {
                self.screen = Screen::Main;
                return Act::Refresh;
            }
            Key::Char('r' | 'R') | Key::Ctrl('r') | Key::F5 => {
                if let Some(p) = self.env_key.and_then(|s| self.proc(s)) {
                    self.env = screens::environ_lines(p, true);
                }
            }
            Key::Up | Key::BackTab => self.env_top = self.env_top.saturating_sub(1),
            Key::Down | Key::Tab => self.env_top += 1,
            Key::PageUp | Key::Char('[') => self.env_top = self.env_top.saturating_sub(page),
            Key::PageDown | Key::Char(']') => self.env_top += page,
            Key::Home => self.env_top = 0,
            Key::End => self.env_top = PAGE_BIG,
            Key::Left => self.env_hoff = self.env_hoff.saturating_sub(2),
            Key::Right => self.env_hoff += 2,
            Key::Ctrl('a') | Key::Char('^') => self.env_hoff = 0,
            _ => return Act::Nothing,
        }
        Act::Redraw
    }

    fn mouse(&mut self, m: Mouse, rows: usize) -> Act {
        if self.screen != Screen::Main {
            let k = match m.kind {
                MouseKind::ScrollUp => Key::Up,
                MouseKind::ScrollDown => Key::Down,
                MouseKind::ScrollLeft => Key::Left,
                MouseKind::ScrollRight => Key::Right,
                MouseKind::Click => return Act::Nothing,
            };
            return match self.screen {
                Screen::Tree => self.key_tree(k, rows),
                Screen::Environ => self.key_environ(k, rows),
                _ => Act::Nothing,
            };
        }
        let step = if m.ctrl { 5 } else { 1 };
        match m.kind {
            MouseKind::ScrollUp | MouseKind::ScrollDown => {
                let d = if m.kind == MouseKind::ScrollUp { -1 } else { 1 };
                if m.shift {
                    self.st.host_offset = (self.st.host_offset + 2 * d).max(-1);
                } else {
                    self.select_move(d * step);
                }
            }
            MouseKind::ScrollLeft => self.st.host_offset = (self.st.host_offset - 2).max(-1),
            MouseKind::ScrollRight => self.st.host_offset += 2,
            MouseKind::Click => {
                let line = m.y as usize + self.top;
                if self.hits.header == Some(line) {
                    // the column whose header text starts furthest right of the click
                    if let Some(i) = ORDERS.iter().rposition(|o| (m.x as usize) + 1 >= o.4) {
                        if self.st.order == i {
                            self.st.reverse = !self.st.reverse;
                        } else {
                            (self.st.order, self.st.reverse) = (i, false);
                        }
                    }
                } else if let Some(&(_, key)) = self.hits.rows.iter().find(|r| r.0 == line) {
                    self.st.sel = Some(key);
                } else {
                    return Act::Nothing;
                }
            }
        }
        Act::Redraw
    }

    /// After a refresh: drop selections / tags of processes that are gone, feed the graphs.
    fn on_frame(&mut self, hs: &mut host::Host) {
        let f = &self.frame;
        let alive = |s: &Sel| f.procs.iter().any(|p| (p.dev, p.pid) == *s);
        if self.st.sel.is_some_and(|s| !alive(&s)) {
            self.st.sel = None;
        }
        self.st.tagged.retain(|s| alive(s));
        self.hist.feed(f);
        if let Some(m) = &mut self.metrics {
            let p = f.procs.iter().find(|p| (p.dev, p.pid) == m.key);
            m.feed(p);
            if p.is_none() {
                self.metrics = None;
                if self.screen == Screen::Metrics {
                    self.screen = Screen::Main;
                }
            }
        }
        if self.screen == Screen::Tree {
            self.tree = screens::tree_rows(f, hs);
            if self.tree_sel.is_some_and(|s| !self.tree.1.iter().any(|r| r.pid == s)) {
                self.tree_sel = None;
            }
        }
        if self.screen == Screen::Environ && self.env_key.is_some_and(|k| !alive(&k)) {
            self.screen = Screen::Main;
        }
    }

    /// The lines of the current screen, already cut to `rows`.
    fn lines(&mut self, ctx: &Ctx, cols: usize, rows: usize) -> Vec<String> {
        let mut view: Vec<String> = match self.screen {
            Screen::Help => screens::help_lines(self.cfg.readonly, true),
            Screen::Metrics => match self.metrics.as_ref().and_then(|m| self.proc(m.key).map(|p| (m, p))) {
                Some((m, p)) => m.lines(p, &format!("{}@{}", ctx.user, ctx.hostname), cols, rows, true),
                None => Vec::new(),
            },
            Screen::Tree => self.tree_lines(rows, cols),
            Screen::Environ => {
                let body = self.env.len().saturating_sub(2);
                self.env_top = self.env_top.min(body.saturating_sub(rows.saturating_sub(2)));
                let mut v = vec![self.env[0].clone(), "#".repeat(cols)];
                v.extend(self.env.iter().skip(2).skip(self.env_top).map(|l| scroll_ansi(l, self.env_hoff)).take(rows.saturating_sub(2)));
                v
            }
            Screen::Main => {
                let o = Opts { width: cols.max(79), color: true, monitor: true, rows, ascii: self.cfg.ascii };
                let r = ui::render(&self.frame, ctx, &o, &self.st, Some(&self.hist));
                self.hits = r.hits;
                let total = r.lines.len();
                match r.sel_line {
                    Some(s) if s < self.top => self.top = s,
                    Some(s) if s >= self.top + rows => self.top = s + 1 - rows,
                    _ => {}
                }
                self.top = self.top.min(total.saturating_sub(rows));
                r.lines.into_iter().skip(self.top).take(rows).collect()
            }
        };
        if !self.status.is_empty() {
            let s = format!("\x1b[1m{}\x1b[0m", self.status);
            if view.len() >= rows {
                view.truncate(rows.saturating_sub(1));
            }
            view.push(s);
        }
        if self.cfg.ascii { view.iter().map(|l| ascii(l)).collect() } else { view }
    }

    fn tree_lines(&mut self, rows: usize, cols: usize) -> Vec<String> {
        let (hdr, list) = (&self.tree.0, &self.tree.1);
        let body = rows.saturating_sub(1).max(1);
        if let Some(i) = self.tree_sel.and_then(|s| list.iter().position(|r| r.pid == s)) {
            if i < self.tree_top {
                self.tree_top = i;
            } else if i >= self.tree_top + body {
                self.tree_top = i + 1 - body;
            }
        }
        self.tree_top = self.tree_top.min(list.len().saturating_sub(body));
        let fixed_w = hdr.chars().count() - "COMMAND".len();
        let mut v = vec![format!("\x1b[1m{}\x1b[0m", cut_string(hdr, cols, "", false))];
        let hoff = self.tree_hoff;
        for r in list.iter().skip(self.tree_top).take(body) {
            let cmd: String = r.cmd.chars().skip(hoff).collect();
            let line: String = format!("{}{}", r.fixed, cmd).chars().take(cols).collect();
            let _ = fixed_w;
            v.push(if self.tree_sel == Some(r.pid) {
                format!("\x1b[1;7;36m{}\x1b[0m", ljust(&line, cols))
            } else if r.gpu {
                line
            } else {
                format!("\x1b[2m{line}\x1b[0m")
            });
        }
        v
    }
}

/// Skip `n` visible characters of a line that may contain ANSI colour sequences.
fn scroll_ansi(s: &str, n: usize) -> String {
    if n == 0 {
        return s.to_string();
    }
    let (mut out, mut seen, mut esc) = (String::new(), 0, false);
    for c in s.chars() {
        if esc {
            out.push(c);
            esc = !c.is_ascii_alphabetic();
        } else if c == '\x1b' {
            out.push(c);
            esc = true;
        } else {
            seen += 1;
            if seen > n {
                out.push(c);
            }
        }
    }
    out
}

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        term::restore();
    }
}

/// Write `lines` to the terminal, rewriting only the rows that changed (one write per frame).
fn present(lines: Vec<String>, cols: u16, rows: u16, shown: &mut Vec<String>, size: &mut (u16, u16)) {
    use std::fmt::Write;
    let mut buf = String::new();
    if (cols, rows) != *size {
        *size = (cols, rows);
        shown.clear();
        buf.push_str("\x1b[2J");
    }
    for (y, l) in lines.iter().enumerate() {
        if shown.get(y) != Some(l) {
            let _ = write!(buf, "\x1b[{};1H{l}\x1b[0m\x1b[K", y + 1);
        }
    }
    if lines.len() < shown.len() {
        let _ = write!(buf, "\x1b[{};1H\x1b[J", lines.len() + 1);
    }
    *shown = lines;
    term::write(&buf);
}

pub fn run(nv: &Nvml, devs: &[Target], ctx: &Ctx, hs: &mut host::Host, cfg: Config, mut prev_cpu: (u64, u64)) {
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
    let period = Duration::from_secs_f64(cfg.interval);
    let filters = cfg.filters.clone();
    let st = UiState { mode_idx: cfg.mode as usize, host_offset: -1, ..Default::default() };
    let empty = Frame { gpus: Vec::new(), procs: Vec::new(), cpu: 0.0, mem: Default::default(), load: (0.0, 0.0, 0.0) };
    let mut app = App {
        cfg,
        st,
        screen: Screen::Main,
        frame: empty,
        hist: Hist::new(devs.len()),
        status: String::new(),
        pending: None,
        chord_o: false,
        top: 0,
        hits: Hits::default(),
        tree: (String::new(), Vec::new()),
        tree_sel: None,
        tree_top: 0,
        tree_hoff: 0,
        env: Vec::new(),
        env_top: 0,
        env_hoff: 0,
        env_key: None,
        metrics: None,
        last_click: None,
    };
    let _ = app.last_click;
    let mut last_slow: Option<Instant> = None;
    let (mut shown, mut size) = (Vec::<String>::new(), (0u16, 0u16));
    let mut prev_gpus: Vec<Gpu> = Vec::new();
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
        app.frame = collect(nv, devs, hs, cpu, &prev_gpus, CollectOpts { slow, extras: false }, &filters);
        prev_gpus = app.frame.gpus.clone();
        app.on_frame(hs);
        let redraw = |app: &mut App, shown: &mut Vec<String>, size: &mut (u16, u16)| {
            let (cols, rows) = term::size().unwrap_or((79, 24));
            let lines = app.lines(ctx, cols as usize, rows as usize);
            present(lines, cols, rows, shown, size);
        };
        redraw(&mut app, &mut shown, &mut size);
        // Sleep until the next tick, but react to input immediately.
        while let Some(left) = period.checked_sub(started.elapsed()) {
            let Some(ev) = term::poll(left) else { break };
            let rows = term::size().map_or(24, |(_, r)| r as usize);
            let act = match ev {
                Event::Key(k) => app.key(k, rows),
                Event::Mouse(m) => app.mouse(m, rows),
                Event::Resize => Act::Refresh,
            };
            match act {
                Act::Quit => return,
                Act::Refresh => {
                    shown.clear();
                    size = (0, 0);
                    app.on_frame_screen_change(hs);
                    redraw(&mut app, &mut shown, &mut size);
                }
                Act::Redraw => redraw(&mut app, &mut shown, &mut size),
                Act::Nothing => {}
            }
        }
    }
}

impl App {
    /// Switching to the tree view needs its rows right away (they are otherwise rebuilt once per refresh).
    fn on_frame_screen_change(&mut self, hs: &mut host::Host) {
        if self.screen == Screen::Tree {
            self.tree = screens::tree_rows(&self.frame, hs);
        }
    }
}
