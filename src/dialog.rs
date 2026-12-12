//! The "send signal" dialog (port of nvitop's `MessageBox`): SIGTERM / SIGKILL / SIGINT / Cancel.
use crate::fmt::*;
use crate::term::Key;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sig {
    Term,
    Kill,
    Int,
}

#[derive(PartialEq, Debug)]
pub enum Choice {
    Open,
    Cancel,
    Send(Sig),
}

/// (label, hot key); the hot key is the 4th letter of the signal names and the C of Cancel.
const OPTIONS: [(&str, char); 4] = [("SIGTERM", 't'), ("SIGKILL", 'k'), ("SIGINT", 'i'), ("Cancel", 'c')];
const NAME: usize = 8;
const WIDTH: usize = (NAME + 6) * 4 + 6;

pub struct Dialog {
    pub pids: Vec<u32>,
    current: usize,
    message: Vec<String>,
}

impl Dialog {
    /// `targets`: the processes with their user names. `sig` pre-selects the button.
    pub fn new(targets: &[(u32, String)], sig: Sig) -> Self {
        let inner = WIDTH - 6;
        let names: Vec<String> = targets.iter().map(|(pid, user)| format!("{pid}({})", cut_string(user, 24, "+", false))).collect();
        let message = if let [one] = names.as_slice() {
            let line = format!("Send signal to process {one}?");
            vec![format!("{}{line}", " ".repeat(inner.saturating_sub(len(&line)) / 2))]
        } else {
            let widest = names.iter().map(|n| len(n)).max().unwrap_or(0);
            let mut lines = vec!["Send signal to the following processes?".to_string(), String::new()];
            let mut row = String::new();
            for n in &names {
                if !row.is_empty() && len(&row) + 1 + widest > inner {
                    lines.push(std::mem::take(&mut row));
                }
                if !row.is_empty() {
                    row.push(' ');
                }
                row += &ljust(n, widest);
            }
            lines.push(row);
            lines
        };
        let current = match sig {
            Sig::Term => 0,
            Sig::Kill => 1,
            Sig::Int => 2,
        };
        Dialog { pids: targets.iter().map(|t| t.0).collect(), current, message }
    }

    fn pick(&self, i: usize) -> Choice {
        match i {
            0 => Choice::Send(Sig::Term),
            1 => Choice::Send(Sig::Kill),
            2 => Choice::Send(Sig::Int),
            _ => Choice::Cancel,
        }
    }

    pub fn key(&mut self, k: Key) -> Choice {
        match k {
            Key::Enter | Key::Char(' ') => return self.pick(self.current),
            Key::Esc | Key::Ctrl('c') | Key::Char('q' | 'Q' | 'n' | 'N') => return Choice::Cancel,
            Key::Left | Key::BackTab | Key::Char(',' | '<' | '[') => self.step(-1),
            Key::Right | Key::Tab | Key::Char('.' | '>' | ']') => self.step(1),
            Key::Char(c) => {
                if let Some(i) = OPTIONS.iter().position(|o| o.1 == c.to_ascii_lowercase()) {
                    return self.pick(i);
                }
                if let Some(d @ 1..=4) = c.to_digit(10) {
                    return self.pick(d as usize - 1);
                }
            }
            _ => {}
        }
        Choice::Open
    }

    /// Mouse wheel.
    pub fn step(&mut self, by: isize) {
        self.current = (self.current as isize + by).rem_euclid(4) as usize;
    }

    fn height(&self) -> usize {
        self.message.len() + 7
    }

    fn origin(&self, cols: usize, rows: usize) -> (usize, usize) {
        (cols.saturating_sub(WIDTH) / 2, rows.saturating_sub(self.height()) / 2)
    }

    /// A click on a button activates it; clicks elsewhere do nothing.
    pub fn click(&self, x: usize, y: usize, cols: usize, rows: usize) -> Choice {
        let (ox, oy) = self.origin(cols, rows);
        let top = oy + self.height() - 4;
        let Some(dx) = x.checked_sub(ox + 3) else { return Choice::Open };
        let (i, within) = (dx / (NAME + 6), dx % (NAME + 6));
        if (top..top + 3).contains(&y) && i < 4 && within < NAME + 4 { self.pick(i) } else { Choice::Open }
    }

    /// The box as (visible text, styled text) rows.
    fn rows(&self) -> Vec<String> {
        let inner = WIDTH - 6;
        let edge = |l: char, f: &str, r: char| format!(" {l}{}{r} ", f.repeat(WIDTH - 4));
        let mut v = vec![edge('╒', "═", '╕'), edge('│', " ", '│')];
        v.extend(self.message.iter().map(|m| format!(" │ {} │ ", ljust(m, inner))));
        v.push(edge('│', " ", '│'));
        let part = |i: usize, row: usize| -> String {
            let on = if i == self.current { "\x1b[7;1m" } else { "" };
            let off = if i == self.current { "\x1b[0m" } else { "" };
            match row {
                0 => format!("{on}┌{}┐{off}", "─".repeat(NAME + 2)),
                2 => format!("{on}└{}┘{off}", "─".repeat(NAME + 2)),
                _ => {
                    let (name, _) = OPTIONS[i];
                    let pad = NAME - name.len();
                    let color = if i < 3 { "31" } else { "0" };
                    let base = if i == self.current { format!("0;7;1;{color}") } else { color.to_string() };
                    let hot = if i < 3 { 3 } else { 0 };
                    let styled: String = name.chars().enumerate().map(|(k, c)| if k == hot { format!("\x1b[{base};1;4m{c}\x1b[0m\x1b[{base}m") } else { c.to_string() }).collect();
                    format!("{on}│ {}\x1b[{base}m{styled}\x1b[0m{on}{} │{off}", " ".repeat(pad / 2), " ".repeat(pad - pad / 2))
                }
            }
        };
        for row in 0..3 {
            v.push(format!(" │  {}  │ ", (0..4).map(|i| part(i, row)).collect::<Vec<_>>().join("  ")));
        }
        v.push(edge('╘', "═", '╛'));
        v
    }

    /// Draw the box centred over `view`.
    pub fn overlay(&self, view: &mut Vec<String>, cols: usize, rows: usize) {
        let (x, y) = self.origin(cols, rows);
        for (i, line) in self.rows().into_iter().enumerate() {
            if y + i >= rows {
                break;
            }
            while view.len() <= y + i {
                view.push(String::new());
            }
            view[y + i] = splice(&view[y + i], x, WIDTH, &line);
        }
    }
}

/// Replace `width` visible columns of `line` (which may contain ANSI colours) starting at column `x`.
fn splice(line: &str, x: usize, width: usize, with: &str) -> String {
    let (mut head, mut tail, mut style, mut seq) = (String::new(), String::new(), String::new(), String::new());
    let mut col = 0;
    for c in line.chars() {
        if c == '\x1b' || !seq.is_empty() {
            seq.push(c);
            if c.is_ascii_alphabetic() {
                if seq == "\x1b[0m" || seq == "\x1b[m" {
                    style.clear();
                } else {
                    style += &seq;
                }
                if col < x {
                    head += &seq;
                } else if col >= x + width {
                    tail += &seq;
                }
                seq.clear();
            }
            continue;
        }
        if col < x {
            head.push(c);
        } else if col >= x + width {
            if tail.is_empty() {
                tail = style.clone();
            }
            tail.push(c);
        }
        col += 1;
    }
    head += &" ".repeat(x.saturating_sub(col.min(x)));
    format!("{head}\x1b[0m{with}\x1b[0m{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_choose_and_splice_keeps_the_rest() {
        let mut d = Dialog::new(&[(12, "me".into())], Sig::Kill);
        assert_eq!(d.key(Key::Enter), Choice::Send(Sig::Kill));
        assert_eq!(d.key(Key::Right), Choice::Open);
        assert_eq!(d.key(Key::Enter), Choice::Send(Sig::Int));
        assert_eq!(d.key(Key::Char('T')), Choice::Send(Sig::Term));
        assert_eq!(d.key(Key::Char('y')), Choice::Open);
        assert_eq!(d.key(Key::Esc), Choice::Cancel);
        assert_eq!(splice("\x1b[31mabcdef\x1b[0m", 2, 2, "XY"), "\x1b[31mab\x1b[0mXY\x1b[0m\x1b[31mef\x1b[0m");
        assert_eq!(splice("a", 3, 1, "X"), "a  \x1b[0mX\x1b[0m");
    }
}
