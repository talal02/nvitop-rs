//! Minimal terminal layer: raw mode, alternate screen, size and key events.
//! Windows uses the console API directly; other platforms wrap crossterm. Drawing itself is plain ANSI escapes.
use std::io::Write;

#[derive(Clone, Copy, PartialEq)]
pub enum Key {
    Char(char),
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Esc,
    CtrlC,
}

pub enum Event {
    Key(Key),
    Resize,
}

/// Write one pre-built frame (cursor-addressed, so it contains no newlines) in a single call.
pub fn write(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

#[cfg(windows)]
mod imp {
    use super::{Event, Key};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    #[repr(C)]
    #[derive(Default)]
    struct ScreenInfo {
        size: [i16; 2],
        cursor: [i16; 2],
        attrs: u16,
        window: [i16; 4], // left, top, right, bottom
        max: [i16; 2],
    }
    #[repr(C)]
    struct InputRecord {
        kind: u16,
        _pad: u16,
        data: [u8; 16],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n: u32) -> *mut c_void;
        fn GetConsoleMode(h: *mut c_void, m: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut c_void, m: u32) -> i32;
        fn GetConsoleScreenBufferInfo(h: *mut c_void, i: *mut ScreenInfo) -> i32;
        fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
        fn ReadConsoleInputW(h: *mut c_void, buf: *mut InputRecord, len: u32, read: *mut u32) -> i32;
        fn SetConsoleOutputCP(cp: u32) -> i32;
    }
    const STD_IN: u32 = -10i32 as u32;
    const STD_OUT: u32 = -11i32 as u32;
    static IN_MODE: AtomicU32 = AtomicU32::new(u32::MAX); // u32::MAX = not entered
    static OUT_MODE: AtomicU32 = AtomicU32::new(0);

    /// The console code page is not UTF-8 by default; the box-drawing characters need it.
    pub fn init_output() {
        unsafe { SetConsoleOutputCP(65001) };
    }

    pub fn size() -> Option<(u16, u16)> {
        let mut i = ScreenInfo::default();
        if unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUT), &mut i) } == 0 {
            return None;
        }
        Some(((i.window[2] - i.window[0] + 1) as u16, (i.window[3] - i.window[1] + 1) as u16))
    }

    pub fn enter() -> bool {
        unsafe {
            let (hin, hout) = (GetStdHandle(STD_IN), GetStdHandle(STD_OUT));
            let (mut im, mut om) = (0, 0);
            if GetConsoleMode(hin, &mut im) == 0 || GetConsoleMode(hout, &mut om) == 0 {
                return false;
            }
            IN_MODE.store(im, Relaxed);
            OUT_MODE.store(om, Relaxed);
            // input: no line editing/echo/Ctrl-C processing (Ctrl-C arrives as a key); output: ANSI escapes on
            SetConsoleMode(hin, 0x0008); // ENABLE_WINDOW_INPUT
            SetConsoleMode(hout, om | 0x0001 | 0x0004); // PROCESSED_OUTPUT | VIRTUAL_TERMINAL_PROCESSING
        }
        super::write("\x1b[?1049h\x1b[?25l"); // alternate screen, hide cursor
        true
    }

    pub fn restore() {
        let im = IN_MODE.swap(u32::MAX, Relaxed);
        if im == u32::MAX {
            return;
        }
        super::write("\x1b[?25h\x1b[?1049l");
        unsafe {
            SetConsoleMode(GetStdHandle(STD_IN), im);
            SetConsoleMode(GetStdHandle(STD_OUT), OUT_MODE.load(Relaxed));
        }
    }

    /// Wait up to `timeout` for a key press or a window resize; `None` on timeout.
    pub fn poll(timeout: Duration) -> Option<Event> {
        let end = Instant::now() + timeout;
        let hin = unsafe { GetStdHandle(STD_IN) };
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if unsafe { WaitForSingleObject(hin, left.as_millis().min(u32::MAX as u128 - 1) as u32) } != 0 {
                return None;
            }
            let mut rec = InputRecord { kind: 0, _pad: 0, data: [0; 16] };
            let mut n = 0;
            if unsafe { ReadConsoleInputW(hin, &mut rec, 1, &mut n) } == 0 || n == 0 {
                return None;
            }
            match rec.kind {
                4 => return Some(Event::Resize), // WINDOW_BUFFER_SIZE_EVENT
                1 if i32::from_ne_bytes(rec.data[0..4].try_into().unwrap()) != 0 => {
                    // KEY_EVENT, key down: virtual key at offset 6, UTF-16 char at offset 10
                    let vk = u16::from_ne_bytes([rec.data[6], rec.data[7]]);
                    let ch = u16::from_ne_bytes([rec.data[10], rec.data[11]]);
                    let key = match (vk, ch) {
                        (_, 3) => Key::CtrlC,
                        (0x26, _) => Key::Up,
                        (0x28, _) => Key::Down,
                        (0x21, _) => Key::PageUp,
                        (0x22, _) => Key::PageDown,
                        (0x24, _) => Key::Home,
                        (0x23, _) => Key::End,
                        (0x1B, _) => Key::Esc,
                        (_, c) if c != 0 => match char::from_u32(c as u32) {
                            Some(c) => Key::Char(c),
                            None => continue,
                        },
                        _ => continue, // modifier keys, F-keys, ...
                    };
                    return Some(Event::Key(key));
                }
                _ => {}
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Event, Key};
    use crossterm::{cursor, event as ev, execute, terminal};
    use std::time::Duration;

    pub fn init_output() {}

    pub fn size() -> Option<(u16, u16)> {
        terminal::size().ok()
    }

    pub fn enter() -> bool {
        terminal::enable_raw_mode().is_ok() && execute!(std::io::stdout(), terminal::EnterAlternateScreen, cursor::Hide).is_ok()
    }

    pub fn restore() {
        let _ = execute!(std::io::stdout(), cursor::Show, terminal::LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }

    pub fn poll(timeout: Duration) -> Option<Event> {
        let end = std::time::Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if !ev::poll(left).unwrap_or(false) {
                return None;
            }
            match ev::read() {
                Ok(ev::Event::Resize(..)) => return Some(Event::Resize),
                Ok(ev::Event::Key(k)) if k.kind == ev::KeyEventKind::Press => {
                    use ev::KeyCode as C;
                    let key = match k.code {
                        C::Char('c') if k.modifiers.contains(ev::KeyModifiers::CONTROL) => Key::CtrlC,
                        C::Char(c) => Key::Char(c),
                        C::Up => Key::Up,
                        C::Down => Key::Down,
                        C::PageUp => Key::PageUp,
                        C::PageDown => Key::PageDown,
                        C::Home => Key::Home,
                        C::End => Key::End,
                        C::Esc => Key::Esc,
                        _ => continue,
                    };
                    return Some(Event::Key(key));
                }
                _ => {}
            }
        }
    }
}

pub use imp::{enter, init_output, poll, restore, size};
