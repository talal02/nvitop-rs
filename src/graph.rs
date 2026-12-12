//! Braille history graphs (port of nvitop's `HistoryGraph` / `BufferedHistoryGraph`).
//! A graph keeps the raw samples (one per second, newest last) and draws them on demand at any size; each text
//! column holds two samples, so a 77-column graph shows about two minutes.
use std::collections::VecDeque;
use std::time::Instant;

const MAX_SAMPLES: usize = 2 * 1024 + 1;

pub struct Graph {
    pub baseline: f64,
    pub max_bound: f64,
    pub bound: f64,
    pub upside_down: bool,
    min_bound: f64,
    dynamic: bool,
    hist: VecDeque<f64>, // newest at the back; `baseline - 0.1` marks "no data"
    next_bound_update: Instant,
    last_update: Instant,
    buf: Vec<f64>,
}

impl Graph {
    /// `dynamic`: the vertical scale follows the recent maximum (clamped to `min_bound..=upper`), like nvitop's metrics screen.
    pub fn new(upper: f64, upside_down: bool, dynamic: bool, min_bound: Option<f64>, init_bound: Option<f64>) -> Self {
        let min_bound = if dynamic { min_bound.unwrap_or(0.1 * upper) } else { upper };
        let bound = if dynamic { init_bound.unwrap_or(upper) } else { upper };
        let now = Instant::now();
        Graph { baseline: 0.0, max_bound: upper, bound, upside_down, min_bound, dynamic, hist: VecDeque::new(), next_bound_update: now, last_update: now, buf: Vec::new() }
    }

    /// Feed one reading (`None` = not available). Readings are averaged over one second; gaps are filled by interpolation.
    pub fn add(&mut self, value: Option<f64>) {
        let value = value.unwrap_or(self.baseline - 0.1);
        let now = Instant::now();
        let dt = now.duration_since(self.last_update).as_secs_f64();
        if !self.buf.is_empty() && dt >= 1.0 {
            let new = self.buf.iter().sum::<f64>() / self.buf.len() as f64;
            self.buf.clear();
            if let Some(&last) = self.hist.back().filter(|&&l| l >= self.baseline) {
                let n = dt as usize;
                for i in 1..n {
                    self.push(last + (i as f64 / n as f64) * (new - last), now);
                }
            }
            self.push(new, now);
            self.last_update += std::time::Duration::from_secs_f64(dt.floor());
        }
        self.buf.push(value);
    }

    fn push(&mut self, v: f64, now: Instant) {
        if self.hist.len() == MAX_SAMPLES {
            self.hist.pop_front();
        }
        self.hist.push_back(v);
        if self.dynamic {
            let recent = self.hist.iter().rev().take(2 * 256 + 1).cloned().fold(self.baseline - 0.1, f64::max);
            let nb = (self.baseline + 1.25 * (recent - self.baseline)).clamp(self.min_bound, self.max_bound);
            if nb != self.bound && now >= self.next_bound_update {
                self.bound = nb;
                self.next_bound_update = now + std::time::Duration::from_secs(1);
            }
        }
    }

    /// Latest value (the running one-second average while no sample has been committed yet).
    pub fn last(&self) -> Option<f64> {
        match self.hist.back() {
            Some(&v) if v >= self.baseline => Some(v),
            _ if !self.buf.is_empty() => {
                let v = self.buf.iter().sum::<f64>() / self.buf.len() as f64;
                (v >= self.baseline).then_some(v)
            }
            _ => None,
        }
    }

    /// Maximum over the samples a `width`-column graph shows.
    pub fn max(&self, width: usize) -> Option<f64> {
        let m = self.hist.iter().rev().take(2 * width + 1).cloned().fold(self.baseline - 0.1, f64::max);
        (m >= self.baseline).then_some(m)
    }

    fn cell(&self, v1: f64, v2: f64, height: usize) -> Vec<char> {
        let scale = |v: f64| {
            let x = height as f64 * ((v - self.baseline) / (self.bound - self.baseline)).min(1.0);
            if x >= 0.0 { x.max(0.2) } else { x }
        };
        let (v1, v2) = (scale(v1), scale(v2));
        let sym = |h: usize| {
            let s1 = (5.0 * (v1 - h as f64)).round_ties_even().clamp(0.0, 4.0) as usize;
            let s2 = (5.0 * (v2 - h as f64)).round_ties_even().clamp(0.0, 4.0) as usize;
            let (l, r) = if self.upside_down {
                ([0x00, 0x01, 0x03, 0x07, 0x47][s1], [0x00, 0x08, 0x18, 0x38, 0xB8][s2])
            } else {
                ([0x00, 0x40, 0x44, 0x46, 0x47][s1], [0x00, 0x80, 0xA0, 0xB0, 0xB8][s2])
            };
            if l | r == 0 { ' ' } else { char::from_u32(0x2800 + (l | r)).unwrap() }
        };
        let mut v: Vec<char> = (0..height).map(sym).collect();
        if !self.upside_down {
            v.reverse(); // row 0 is the bottom of an upright graph
        }
        v
    }

    /// `height` lines of exactly `width` characters, oldest sample on the left.
    pub fn lines(&self, width: usize, height: usize) -> Vec<String> {
        let blank = vec![" ".repeat(width); height];
        if self.max(width).is_none() || self.bound <= self.baseline {
            return blank;
        }
        let miss = self.baseline - 0.1;
        let rev: Vec<f64> = self.hist.iter().rev().take(2 * width + 1).cloned().collect();
        let get = |i: usize| rev.get(i).copied().unwrap_or(miss);
        let mut rows = vec![String::new(); height];
        for k in (0..width).rev() {
            // newest sample of the pair is the right half of the cell
            let cell = self.cell(get(2 * k + 1), get(2 * k), height);
            for (row, c) in rows.iter_mut().zip(cell) {
                row.push(c);
            }
        }
        rows
    }
}

/// Y-axis tick marks `(row, percent)` for a metrics graph, ported from nvitop's `get_yticks`.
pub fn yticks(g: &Graph, height: usize, scale: f64) -> Vec<(usize, u32)> {
    let p2h_f = |p: u32| 0.01 * scale * p as f64 * (g.max_bound - g.baseline) * (height as f64 - 1.0) / (g.bound - g.baseline);
    let max_height = height as i64 - 2;
    let mut h2p: Vec<(i64, u32, f64)> = Vec::new(); // (row, percent, error)
    for p in [1u32, 2, 4, 5, 8, 10, 20, 40, 50, 80, 100, 200, 400, 500, 800, 1000] {
        let h_f = p2h_f(p);
        let h = h_f as i64;
        let err = (h_f - h as f64).abs() / p as f64;
        match h2p.iter_mut().find(|e| e.0 == h) {
            None if h < max_height => h2p.push((h, p, err)),
            Some(e) if err < e.2 => (e.1, e.2) = (p, err),
            _ => {}
        }
    }
    h2p.sort_by_key(|e| e.0);
    let mut ticks: Vec<(i64, u32)> = Vec::new();
    if h2p.len() >= 2 {
        let (a, b) = (h2p[h2p.len() - 2], h2p[h2p.len() - 1]);
        if height < 12 {
            ticks.push(if a.2 < b.2 { (a.0, a.1) } else { (b.0, b.1) });
        } else {
            ticks.push((b.0, b.1));
            if b.1 % 2 == 0 {
                let p1 = b.1 / 2;
                let h1 = p2h_f(p1) as i64;
                let p3 = 3 * p1;
                let h3 = p2h_f(p3) as i64;
                if p1 >= 3 {
                    ticks.push((h1, p1));
                    if b.0 < h3 && h3 < max_height {
                        ticks.push((h3, p3));
                    }
                }
            }
        }
    } else {
        ticks = h2p.iter().map(|e| (e.0, e.1)).collect();
    }
    ticks
        .into_iter()
        .map(|(h, p)| (if g.upside_down { h } else { height as i64 - 1 - h }, p))
        .filter(|&(r, _)| r >= 0 && (r as usize) < height)
        .map(|(r, p)| (r as usize, p))
        .collect()
}

/// Draw the "╴30s├ ╴60s├ ..." time labels into a separator line (`cells` = its characters). The section's left
/// border is at `left`, its right border `inner + 1` cells further.
pub fn time_labels(cells: &mut [char], left: usize, inner: usize) {
    let border = left + inner + 1;
    for (off, label) in [(19, "╴30s├"), (34, "╴60s├"), (65, "╴120s├"), (95, "╴180s├"), (125, "╴240s├"), (155, "╴300s├")] {
        let Some(start) = border.checked_sub(off).filter(|&s| s > left) else { break };
        for (i, c) in label.chars().enumerate() {
            cells[start + i] = c;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braille_cells() {
        let up = Graph::new(100.0, false, false, None, None);
        assert_eq!(up.cell(100.0, 100.0, 1), vec!['⣿']);
        assert_eq!(up.cell(0.0, 0.0, 1), vec!['⣀']); // zero still draws the minimum (0.2 row) bar, like nvitop
        assert_eq!(up.cell(60.0, -0.1, 1), vec!['⡆']); // missing right sample: left half only, 3 of 4 dots
        let down = Graph::new(100.0, true, false, None, None);
        assert_eq!(down.cell(0.0, 100.0, 1), vec!['⢹']);
        assert_eq!(up.cell(-0.1, -0.1, 2), vec![' ', ' ']);
    }

    #[test]
    fn graph_size_and_na() {
        let mut g = Graph::new(100.0, false, false, None, None);
        assert_eq!(g.lines(10, 3), vec![" ".repeat(10); 3]);
        g.add(Some(50.0));
        let l = g.lines(10, 3);
        assert!(l.iter().all(|r| r.chars().count() == 10));
    }

    #[test]
    fn labels() {
        let mut c = vec!['─'; 79];
        time_labels(&mut c, 0, 77);
        let s: String = c.iter().collect();
        assert!(s.contains("╴30s├") && s.contains("╴60s├") && s.contains("╴120s├"));
        assert!(s.ends_with(&format!("╴30s├{}", "─".repeat(15)))); // 14 dashes, then the border cell, as upstream
    }
}
