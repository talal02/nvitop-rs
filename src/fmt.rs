//! String helpers ported from nvitop's `api/utils.py` and `tui/library/utils.py`.
pub const NA: &str = "N/A";
const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;
pub const GIB: u64 = 1 << 30;
const TIB: u64 = 1 << 40;
const PIB: u64 = 1 << 50;

pub fn len(s: &str) -> usize {
    s.chars().count()
}

pub fn ljust(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(len(s))))
}
pub fn rjust(s: &str, w: usize) -> String {
    format!("{}{s}", " ".repeat(w.saturating_sub(len(s))))
}
pub fn center(s: &str, w: usize) -> String {
    let pad = w.saturating_sub(len(s));
    format!("{}{s}{}", " ".repeat(pad / 2), " ".repeat(pad - pad / 2))
}

/// Replace the char at `len - from_end` (1-based from the right) like Python's `s[:-n] + c + s[-(n-1):]`.
pub fn put_from_end(s: &str, from_end: usize, c: &str) -> String {
    let ch: Vec<char> = s.chars().collect();
    let at = ch.len().saturating_sub(from_end);
    let head: String = ch[..at].iter().collect();
    let tail: String = ch[(at + 1).min(ch.len())..].iter().collect();
    format!("{head}{c}{tail}")
}

pub fn cut_string(s: &str, maxlen: usize, pad: &str, right: bool) -> String {
    let n = len(s);
    if n <= maxlen {
        return s.to_string();
    }
    let p = len(pad);
    if p >= maxlen {
        return pad.chars().take(maxlen).collect();
    }
    let keep = maxlen - p;
    if right {
        format!("{pad}{}", s.chars().skip(n - keep).collect::<String>())
    } else {
        format!("{}{pad}", s.chars().take(keep).collect::<String>())
    }
}

fn r(x: f64) -> u64 {
    x.round_ties_even() as u64
}

pub fn bytes2human(b: Option<u64>, min_unit: u64) -> String {
    let Some(b) = b else { return NA.into() };
    let f = b as f64;
    if b < KIB && min_unit < KIB {
        format!("{b}B")
    } else if b < MIB && min_unit <= KIB {
        format!("{}KiB", r(f / KIB as f64))
    } else if b < 100 * MIB && min_unit <= MIB {
        format!("{:.2}MiB", f / MIB as f64)
    } else if b < 1000 * MIB && min_unit <= MIB {
        format!("{:.1}MiB", f / MIB as f64)
    } else if b < 20 * GIB && min_unit <= MIB {
        format!("{}MiB", r(f / MIB as f64))
    } else if b < 100 * GIB && min_unit <= GIB {
        format!("{:.2}GiB", f / GIB as f64)
    } else if b < 1000 * GIB && min_unit <= GIB {
        format!("{:.1}GiB", f / GIB as f64)
    } else if b < 100 * TIB && min_unit <= TIB {
        format!("{:.2}TiB", f / TIB as f64)
    } else if b < 1000 * TIB && min_unit <= TIB {
        format!("{:.1}TiB", f / TIB as f64)
    } else if b < 100 * PIB {
        format!("{:.2}PiB", f / PIB as f64)
    } else {
        format!("{:.1}PiB", f / PIB as f64)
    }
}

pub fn timedelta2human(secs: u64, round: bool) -> String {
    let (days, rem) = (secs / 86400, secs % 86400);
    if days >= 4 || (round && days >= 1) {
        return format!("{:.1} days", days as f64 + rem as f64 / 86400.0);
    }
    let (h, s) = (secs / 3600, secs % 3600);
    if h > 0 { format!("{h}:{:02}:{:02}", s / 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

pub fn pct_str_i(v: Option<u32>) -> String {
    v.map_or(NA.into(), |v| format!("{v}%"))
}

#[derive(Clone, Copy)]
pub enum Pct {
    Na,
    Int(i64),
    Float(f64),
}

pub fn make_bar_chart(prefix: &str, percent: Pct, width: usize, extra: &str, swap: bool, blank: &str) -> String {
    let mut bar = format!("{prefix}: ");
    let mut extra = extra.to_string();
    let val = match percent {
        Pct::Int(i) => Some(i as f64),
        Pct::Float(f) if f.is_finite() => Some(f),
        _ => None,
    };
    let mut text;
    if let Some(p) = val {
        let units = r(8.0 * (width as f64 - len(&bar) as f64 - 4.0).max(0.0) * (p / 100.0).clamp(0.0, 1.0)).max(1);
        bar += &"█".repeat((units / 8) as usize);
        if units % 8 > 0 {
            bar.push(" ▏▎▍▌▋▊▉".chars().nth((units % 8) as usize).unwrap());
        }
        text = match percent {
            Pct::Float(f) if len(&format!("{bar} {f:.1}%")) <= width => format!("{f:.1}%"),
            _ => format!("{}%", r(p.max(0.0)).min(100)).replace("100%", "MAX"),
        };
    } else {
        text = NA.to_string();
        if !extra.is_empty() && !extra.to_uppercase().contains(NA) && swap && len(&bar) + len(&extra) + 2 <= width {
            text = std::mem::take(&mut extra);
        }
        bar += &"░".repeat(width.saturating_sub(len(&bar) + len(&text) + 1));
    }
    if !extra.is_empty() {
        if len(&format!("{bar} {text} {blank}{extra}")) <= width {
            if swap {
                std::mem::swap(&mut text, &mut extra);
            }
            let w = width.saturating_sub(len(blank) + len(&extra) + 1);
            return ljust(&format!("{bar} {text}"), w) + &format!(" {blank}{extra}");
        }
        if swap && len(&format!("{bar} {extra}")) <= width {
            return ljust(&format!("{bar} {extra}"), width);
        }
    }
    ljust(&format!("{bar} {text}"), width)
}

pub fn ascii(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '═' => '=',
            '─' | '╴' => '-',
            '╒' | '╤' | '╕' | '╪' | '╘' | '╧' | '╛' | '┌' | '┬' | '┐' | '┼' | '└' | '┴' | '┘' => '+',
            '│' | '╞' | '╡' | '├' | '┤' | '▏' | '▎' | '▍' | '▌' | '▋' | '▊' | '▉' | '█' | '░' => '|',
            '▲' => '^',
            '▼' => 'v',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn human() {
        assert_eq!(bytes2human(Some(594_900_000), 1), "567.3MiB");
        assert_eq!(bytes2human(Some(4096 << 20), 1), "4096MiB");
        assert_eq!(bytes2human(Some(10 * GIB), GIB), "10.00GiB");
        assert_eq!(bytes2human(None, 1), "N/A");
    }
    #[test]
    fn time() {
        assert_eq!(timedelta2human(5 * 3600 + 12 * 60 + 37, false), "5:12:37");
        assert_eq!(timedelta2human(6 * 86400 + 6 * 8640, false), "6.6 days");
        assert_eq!(timedelta2human(90, false), "1:30");
    }
    #[test]
    fn cut() {
        assert_eq!(cut_string("No Permissions and more", 12, "..", false), "No Permiss..");
        assert_eq!(cut_string("abcdef", 4, "..", true), "..ef");
    }
    #[test]
    fn bar_is_exact_width() {
        // matches the Python reference: `[ CPU: ||||| 50.1% ]` style bars are always `width` wide
        for w in [20usize, 40, 60] {
            assert_eq!(len(&make_bar_chart("MEM", Pct::Float(84.6), w, "USED: 20GiB", false, " ")), w);
            assert_eq!(len(&make_bar_chart("UTL", Pct::Na, w, "", false, "")), w);
        }
    }
}
