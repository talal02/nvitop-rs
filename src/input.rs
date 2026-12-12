//! Decodes what a terminal sends in raw mode (keys, Alt chords, SGR mouse reports). Used on Linux;
//! Windows reads console records instead. Kept platform-independent so it is tested everywhere.
use crate::term::{Event, Key, Mouse, MouseKind, alt_key};

/// Decode as many events as `buf` holds. Returns them with the number of bytes used; an unfinished escape
/// sequence is left over for the next read unless `flush` says no more input is coming.
pub fn parse(buf: &[u8], flush: bool) -> (Vec<Event>, usize) {
    let mut events = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        match one(&buf[i..], flush) {
            Some((event, used)) => {
                events.extend(event);
                i += used;
            }
            None => break,
        }
    }
    (events, i)
}

/// One key: `None` = incomplete, `Some((None, n))` = skip `n` bytes of something unsupported.
fn one(b: &[u8], flush: bool) -> Option<(Option<Event>, usize)> {
    let key = |k: Key, n: usize| Some((Some(Event::Key(k)), n));
    match b[0] {
        0x1b => match b.get(1) {
            None => flush.then_some((Some(Event::Key(Key::Esc)), 1)),
            Some(b'[' | b'O') if b.len() > 2 => csi(b, flush),
            Some(b'[' | b'O') if !flush => None,
            Some(&c) => match alt_key(c as char) {
                Some(k) => key(k, 2),
                None => key(Key::Esc, 1),
            },
        },
        b'\r' | b'\n' => key(Key::Enter, 1),
        b'\t' => key(Key::Tab, 1),
        c @ 1..=26 => key(Key::Ctrl((b'a' + c - 1) as char), 1),
        0..=0x1f | 0x7f => Some((None, 1)),
        c => {
            let n = match c {
                0..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => return Some((None, 1)),
            };
            if b.len() < n {
                return flush.then_some((None, b.len()));
            }
            let ch = std::str::from_utf8(&b[..n]).ok().and_then(|s| s.chars().next());
            Some((ch.map(|c| Event::Key(Key::Char(c))), n))
        }
    }
}

/// `ESC [ params final` (or `ESC O final`).
fn csi(b: &[u8], flush: bool) -> Option<(Option<Event>, usize)> {
    let Some(end) = b.iter().skip(2).position(|c| (0x40..=0x7e).contains(c)).map(|p| p + 2) else {
        return flush.then_some((None, b.len()));
    };
    let params = &b[2..end];
    let key = match (b[end], params) {
        (b'M' | b'm', [b'<', rest @ ..]) => return Some((mouse(rest, b[end] == b'M'), end + 1)),
        (b'A', _) => Key::Up,
        (b'B', _) => Key::Down,
        (b'C', _) => Key::Right,
        (b'D', _) => Key::Left,
        (b'H', _) => Key::Home,
        (b'F', _) => Key::End,
        (b'Z', _) => Key::BackTab,
        (b'~', p) => match p.split(|&c| c == b';').next() {
            Some(b"1" | b"7") => Key::Home,
            Some(b"4" | b"8") => Key::End,
            Some(b"5") => Key::PageUp,
            Some(b"6") => Key::PageDown,
            Some(b"15") => Key::F5,
            _ => return Some((None, end + 1)),
        },
        _ => return Some((None, end + 1)),
    };
    Some((Some(Event::Key(key)), end + 1))
}

/// SGR mouse report `button;column;row` (1-based); only presses and wheel turns matter.
fn mouse(params: &[u8], press: bool) -> Option<Event> {
    let mut n = std::str::from_utf8(params).ok()?.split(';').map(|s| s.parse::<u16>().ok());
    let (button, x, y) = (n.next()??, n.next()??, n.next()??);
    if !press || button & 32 != 0 {
        return None; // release or motion
    }
    let kind = match button & !(4 | 8 | 16) {
        0 => MouseKind::Click,
        64 => MouseKind::ScrollUp,
        65 => MouseKind::ScrollDown,
        66 => MouseKind::ScrollLeft,
        67 => MouseKind::ScrollRight,
        _ => return None,
    };
    Some(Event::Mouse(Mouse { x: x.saturating_sub(1), y: y.saturating_sub(1), kind, ctrl: button & 16 != 0, shift: button & 4 != 0 }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(s: &[u8]) -> Vec<Key> {
        parse(s, true).0.into_iter().filter_map(|e| if let Event::Key(k) = e { Some(k) } else { None }).collect()
    }

    #[test]
    fn terminal_sequences() {
        assert!(keys(b"q\x1b[A\x1bOB\x1b[5~\x1b[15~\x1b[Z\r\x03") == [Key::Char('q'), Key::Up, Key::Down, Key::PageUp, Key::F5, Key::BackTab, Key::Enter, Key::Ctrl('c')]);
        assert!(keys(b"\x1bk\x1bJ\x1b") == [Key::Up, Key::PageDown, Key::Esc]);
        assert!(keys("é".as_bytes()) == [Key::Char('é')]);
        // a split sequence waits for the rest
        let (none, used) = parse(b"\x1b[1", false);
        assert!(none.is_empty() && used == 0);
        let (ev, _) = parse(b"\x1b[<65;10;3M\x1b[<0;1;1m", true);
        assert!(matches!(ev.as_slice(), [Event::Mouse(m)] if m.kind == MouseKind::ScrollDown && m.x == 9 && m.y == 2));
    }
}
