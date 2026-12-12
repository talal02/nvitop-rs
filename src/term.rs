//! Minimal terminal layer: raw mode, alternate screen, size and key events.
//! Windows uses the console API directly, Linux termios and escape sequences. Drawing itself is plain ANSI escapes.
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
    Left,
    Right,
    Tab,
    BackTab,
    Enter,
    F5,
    Ctrl(char), // Ctrl-C arrives as a key (raw mode), like in curses
}

#[derive(Clone, Copy, PartialEq)]
pub enum MouseKind {
    Click,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
}

/// Mouse position is 0-based, relative to the visible window.
#[derive(Clone, Copy)]
pub struct Mouse {
    pub x: u16,
    pub y: u16,
    pub kind: MouseKind,
    pub ctrl: bool,
    pub shift: bool,
}

pub enum Event {
    Key(Key),
    Mouse(Mouse),
    Resize,
}

/// Alt+h/j/k/l move like the arrows, Alt+J/K like PageDown/PageUp.
pub(crate) fn alt_key(c: char) -> Option<Key> {
    match c {
        'h' => Some(Key::Left),
        'j' => Some(Key::Down),
        'k' => Some(Key::Up),
        'l' => Some(Key::Right),
        'J' => Some(Key::PageDown),
        'K' => Some(Key::PageUp),
        _ => None,
    }
}

/// Write one pre-built frame (cursor-addressed, so it contains no newlines) in a single call.
pub fn write(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

#[cfg(windows)]
mod imp {
    use super::{Event, Key, Mouse, MouseKind};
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
    static BUTTONS: AtomicU32 = AtomicU32::new(0); // previous mouse button state, to report presses only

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
            // ENABLE_WINDOW_INPUT | ENABLE_MOUSE_INPUT | ENABLE_EXTENDED_FLAGS (the last one also turns quick-edit selection off)
            SetConsoleMode(hin, 0x0008 | 0x0010 | 0x0080);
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

    /// Window origin in buffer coordinates (mouse positions are buffer-relative).
    fn origin() -> (i16, i16) {
        let mut i = ScreenInfo::default();
        unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUT), &mut i) };
        (i.window[0], i.window[1])
    }

    /// Wait up to `timeout` for a key press, a mouse click / wheel turn or a window resize; `None` on timeout.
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
                2 => {
                    // MOUSE_EVENT: COORD @0, button state @4, control keys @8, event flags @12
                    let (x, y) = (i16::from_ne_bytes([rec.data[0], rec.data[1]]), i16::from_ne_bytes([rec.data[2], rec.data[3]]));
                    let buttons = u32::from_ne_bytes(rec.data[4..8].try_into().unwrap());
                    let ctl = u32::from_ne_bytes(rec.data[8..12].try_into().unwrap());
                    let flags = u32::from_ne_bytes(rec.data[12..16].try_into().unwrap());
                    let kind = match flags {
                        0 if buttons & 1 != 0 && BUTTONS.swap(buttons, Relaxed) & 1 == 0 => MouseKind::Click,
                        4 => if (buttons as i32) > 0 { MouseKind::ScrollUp } else { MouseKind::ScrollDown }, // delta in the high word
                        8 => if (buttons as i32) > 0 { MouseKind::ScrollRight } else { MouseKind::ScrollLeft },
                        _ => {
                            BUTTONS.store(buttons, Relaxed);
                            continue;
                        }
                    };
                    let (ox, oy) = origin();
                    return Some(Event::Mouse(Mouse { x: (x - ox).max(0) as u16, y: (y - oy).max(0) as u16, kind, ctrl: ctl & 0x0C != 0, shift: ctl & 0x10 != 0 }));
                }
                1 if i32::from_ne_bytes(rec.data[0..4].try_into().unwrap()) != 0 => {
                    // KEY_EVENT, key down: virtual key at offset 6, UTF-16 char at offset 10
                    let vk = u16::from_ne_bytes([rec.data[6], rec.data[7]]);
                    let ch = u16::from_ne_bytes([rec.data[10], rec.data[11]]);
                    let mods = u32::from_ne_bytes(rec.data[12..16].try_into().unwrap());
                    let shift = mods & 0x10 != 0;
                    // Alt without Ctrl (Ctrl+Alt is AltGr on many layouts)
                    if mods & 0x03 != 0 && mods & 0x0C == 0 {
                        if let Some(k) = char::from_u32(ch as u32).and_then(super::alt_key) {
                            return Some(Event::Key(k));
                        }
                    }
                    let key = match (vk, ch) {
                        (0x09, _) => if shift { Key::BackTab } else { Key::Tab },
                        (0x0D, _) => Key::Enter,
                        (0x25, _) => Key::Left,
                        (0x27, _) => Key::Right,
                        (0x74, _) => Key::F5,
                        (_, c @ 1..=26) => Key::Ctrl((b'a' + c as u8 - 1) as char),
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
    use super::Event;
    use crate::input;
    use std::collections::VecDeque;
    use std::ffi::{c_int, c_ulong, c_void};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    struct Termios([u8; 128]); // larger than any libc's `struct termios`
    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }
    unsafe extern "C" {
        fn tcgetattr(fd: c_int, t: *mut Termios) -> c_int;
        fn tcsetattr(fd: c_int, actions: c_int, t: *const Termios) -> c_int;
        fn cfmakeraw(t: *mut Termios);
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        fn poll(fds: *mut PollFd, n: c_ulong, timeout_ms: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
        fn signal(sig: c_int, handler: extern "C" fn(c_int)) -> usize;
    }
    #[cfg(target_os = "linux")]
    const TIOCGWINSZ: c_ulong = 0x5413;
    #[cfg(not(target_os = "linux"))]
    const TIOCGWINSZ: c_ulong = 0x4008_7468; // BSD family
    const SIGWINCH: c_int = 28;

    static SAVED: Mutex<Option<Termios>> = Mutex::new(None);
    static RESIZED: AtomicBool = AtomicBool::new(false);
    static QUEUE: Mutex<(VecDeque<Event>, Vec<u8>)> = Mutex::new((VecDeque::new(), Vec::new()));

    extern "C" fn on_resize(_: c_int) {
        RESIZED.store(true, Relaxed);
    }

    pub fn init_output() {}

    pub fn size() -> Option<(u16, u16)> {
        let mut w = [0u16; 4]; // rows, columns, x pixels, y pixels
        // stdout first, then stdin: either may be the terminal
        let ok = unsafe { ioctl(1, TIOCGWINSZ, &mut w) == 0 || ioctl(0, TIOCGWINSZ, &mut w) == 0 };
        (ok && w[0] > 0 && w[1] > 0).then_some((w[1], w[0]))
    }

    pub fn enter() -> bool {
        let mut t = Termios([0; 128]);
        unsafe {
            if tcgetattr(0, &mut t) != 0 {
                return false;
            }
            *SAVED.lock().unwrap() = Some(t);
            cfmakeraw(&mut t);
            if tcsetattr(0, 0, &t) != 0 {
                return false;
            }
            signal(SIGWINCH, on_resize);
        }
        super::write("\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1006h"); // alternate screen, hide cursor, report mouse (SGR)
        true
    }

    pub fn restore() {
        let Some(t) = SAVED.lock().unwrap().take() else { return };
        super::write("\x1b[?1006l\x1b[?1000l\x1b[?25h\x1b[?1049l");
        unsafe { tcsetattr(0, 0, &t) };
    }

    /// Wait up to `timeout` for a key press, a mouse click / wheel turn or a window resize; `None` on timeout.
    pub fn poll_event(timeout: Duration) -> Option<Event> {
        let end = Instant::now() + timeout;
        let mut q = QUEUE.lock().unwrap();
        loop {
            if let Some(e) = q.0.pop_front() {
                return Some(e);
            }
            if RESIZED.swap(false, Relaxed) {
                return Some(Event::Resize);
            }
            // an unfinished escape sequence gets 20 ms to arrive, then counts as typed
            let waiting = !q.1.is_empty();
            let left = end.saturating_duration_since(Instant::now());
            let ms = if waiting { 20 } else { left.as_micros().div_ceil(1000).min(i32::MAX as u128) as c_int };
            let mut fd = PollFd { fd: 0, events: 1, revents: 0 };
            let n = unsafe { poll(&mut fd, 1, ms) };
            if n > 0 {
                let mut chunk = [0u8; 256];
                let got = unsafe { read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
                if got <= 0 {
                    return None; // the terminal went away
                }
                q.1.extend_from_slice(&chunk[..got as usize]);
            }
            if !q.1.is_empty() {
                let (events, used) = input::parse(&q.1, n == 0);
                q.1.drain(..used);
                q.0.extend(events);
            }
            if n == 0 && q.0.is_empty() && !waiting {
                return None;
            }
        }
    }
    pub use poll_event as poll_input;
}

#[cfg(windows)]
pub use imp::{enter, init_output, poll, restore, size};
#[cfg(not(windows))]
pub use imp::{enter, init_output, poll_input as poll, restore, size};
