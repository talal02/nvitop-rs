//! Windows host info through raw Win32 / NT calls. Everything per process (CPU, memory, start time, command
//! line, owner) comes from one cached process handle, which also guards against PID reuse.
use super::{DiskIo, DiskUse, MemInfo, NetIo, ProcInfo, ProcNode};
use std::collections::HashMap;
use std::ffi::c_void;
use std::time::Instant;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Ft(u32, u32);
#[repr(C)]
struct MemStatus { len: u32, load: u32, tot_phys: u64, avail_phys: u64, tot_page: u64, avail_page: u64, tot_virt: u64, avail_virt: u64, ext: u64 }
#[repr(C)]
struct PageFileInfo { cb: u32, reserved: u32, total_size: usize, total_in_use: usize, peak: usize }
#[repr(C)]
#[derive(Default)]
struct Pmc { cb: u32, faults: u32, peak_ws: usize, ws: usize, q: [usize; 4], pagefile: usize, peak_pagefile: usize }
#[repr(C)]
#[derive(Default)]
struct SystemTime { year: u16, month: u16, dow: u16, day: u16, hour: u16, min: u16, sec: u16, ms: u16 }

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(m: *mut MemStatus) -> i32;
    fn K32EnumPageFilesW(cb: unsafe extern "system" fn(*mut c_void, *const PageFileInfo, *const u16) -> i32, ctx: *mut c_void) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn GetLastError() -> u32;
    fn GetProcessTimes(h: *mut c_void, c: *mut Ft, e: *mut Ft, k: *mut Ft, u: *mut Ft) -> i32;
    fn K32GetProcessMemoryInfo(h: *mut c_void, p: *mut Pmc, cb: u32) -> i32;
    fn TerminateProcess(h: *mut c_void, code: u32) -> i32;
    fn GetTickCount64() -> u64;
    fn GetSystemTimes(idle: *mut Ft, kernel: *mut Ft, user: *mut Ft) -> i32;
    fn GetLocalTime(t: *mut SystemTime);
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
    fn Process32FirstW(snap: *mut c_void, e: *mut ProcEntry) -> i32;
    fn Process32NextW(snap: *mut c_void, e: *mut ProcEntry) -> i32;
    fn ReadProcessMemory(h: *mut c_void, addr: *const c_void, buf: *mut c_void, len: usize, read: *mut usize) -> i32;
    fn GetLogicalDriveStringsW(len: u32, buf: *mut u16) -> u32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetDiskFreeSpaceExW(root: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
}
#[repr(C)]
struct ProcEntry { size: u32, usage: u32, pid: u32, heap: usize, module: u32, threads: u32, ppid: u32, pri: i32, flags: u32, exe: [u16; 260] }
#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(h: *mut c_void, access: u32, tok: *mut *mut c_void) -> i32;
    fn GetTokenInformation(tok: *mut c_void, class: u32, buf: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn GetLengthSid(sid: *const c_void) -> u32;
    fn LookupAccountSidW(sys: *const u16, sid: *const c_void, name: *mut u16, nlen: *mut u32, dom: *mut u16, dlen: *mut u32, usage: *mut u32) -> i32;
}
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(h: *mut c_void, class: u32, buf: *mut c_void, len: u32, ret: *mut u32) -> i32;
}

const ERROR_INVALID_PARAMETER: u32 = 87; // OpenProcess on a PID that no longer exists
const FILETIME_TO_UNIX: u64 = 11_644_473_600;

fn ft(f: Ft) -> u64 {
    ((f.1 as u64) << 32) | f.0 as u64
}

/// A process we keep an open handle to. `h` is null when it cannot be opened (protected / other session / gone).
struct Live {
    h: *mut c_void,
    gone: bool,
    prev_cpu: u64, // kernel+user time, 100 ns units
    prev_at: Instant,
    cpu: f64, // % of one core, like psutil
    rss: u64,
    start: Option<u64>, // unix seconds
    user: String,
    command: String,
    noperm: bool,
}

// A process handle is a plain kernel object id, safe to use from any thread.
unsafe impl Send for Live {}

impl Live {
    fn open(pid: u32, now: Instant, users: &mut HashMap<Vec<u8>, String>) -> Self {
        let h = unsafe { OpenProcess(0x1000, 0, pid) }; // PROCESS_QUERY_LIMITED_INFORMATION
        let mut l = Live { h, gone: false, prev_cpu: 0, prev_at: now, cpu: 0.0, rss: 0, start: None, user: "N/A".into(), command: "No Permissions".into(), noperm: true };
        if h.is_null() {
            l.gone = unsafe { GetLastError() } == ERROR_INVALID_PARAMETER;
            return l;
        }
        l.prev_cpu = l.times().map_or(0, |(_, cpu)| cpu);
        l.start = l.times().and_then(|(c, _)| (c / 10_000_000).checked_sub(FILETIME_TO_UNIX));
        l.rss = l.working_set();
        if let Some(c) = cmdline(h) {
            l.noperm = false;
            l.command = if c.is_empty() { "Zombie Process".into() } else { super::join_cmd(&split_args(&c)) };
            l.noperm = l.command == "Zombie Process"; // same yellow highlight nvitop uses for zombies
        }
        if let Some(u) = username(h, users) {
            l.user = u;
        }
        l
    }

    /// (creation time in 100 ns since 1601, kernel+user time in 100 ns)
    fn times(&self) -> Option<(u64, u64)> {
        let (mut c, mut e, mut k, mut u) = (Ft::default(), Ft::default(), Ft::default(), Ft::default());
        (unsafe { GetProcessTimes(self.h, &mut c, &mut e, &mut k, &mut u) } != 0).then(|| (ft(c), ft(k) + ft(u)))
    }

    fn working_set(&self) -> u64 {
        let mut p = Pmc { cb: size_of::<Pmc>() as u32, ..Default::default() };
        if unsafe { K32GetProcessMemoryInfo(self.h, &mut p, p.cb) } == 0 { 0 } else { p.ws as u64 }
    }

    fn update(&mut self, now: Instant) {
        if self.h.is_null() {
            return;
        }
        if let Some((_, t)) = self.times() {
            let wall = now.duration_since(self.prev_at).as_secs_f64() * 1e7;
            if wall > 0.0 {
                self.cpu = 100.0 * t.saturating_sub(self.prev_cpu) as f64 / wall;
            }
            (self.prev_cpu, self.prev_at) = (t, now);
        }
        self.rss = self.working_set();
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if !self.h.is_null() {
            unsafe { CloseHandle(self.h) };
        }
    }
}

/// Command line via NtQueryInformationProcess(ProcessCommandLineInformation = 60): works for 32- and 64-bit targets.
fn cmdline(h: *mut c_void) -> Option<String> {
    unsafe {
        let mut need = 0u32;
        NtQueryInformationProcess(h, 60, std::ptr::null_mut(), 0, &mut need);
        if need == 0 {
            return None;
        }
        let mut buf = vec![0u8; need as usize + 16];
        if NtQueryInformationProcess(h, 60, buf.as_mut_ptr().cast(), buf.len() as u32, &mut need) < 0 {
            return None;
        }
        // UNICODE_STRING { u16 Length; u16 MaximumLength; <pad>; PWSTR Buffer } followed by the characters
        let chars = u16::from_ne_bytes([buf[0], buf[1]]) as usize / 2;
        let ptr = usize::from_ne_bytes(buf[8..16].try_into().ok()?) as *const u16;
        let mut w = vec![0u16; chars];
        std::ptr::copy_nonoverlapping(ptr, w.as_mut_ptr(), chars);
        Some(String::from_utf16_lossy(&w))
    }
}

/// Split a command line into arguments with the CommandLineToArgvW rules (what psutil does): the first argument has no
/// backslash escapes; later ones treat `2n` backslashes + `"` as `n` backslashes + a quote toggle, and `2n+1` as a literal quote.
fn split_args(s: &str) -> Vec<String> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() && c[i].is_whitespace() {
        i += 1;
    }
    if i < c.len() {
        let mut first = String::new();
        if c[i] == '"' {
            i += 1;
            while i < c.len() && c[i] != '"' {
                first.push(c[i]);
                i += 1;
            }
            i += 1;
        } else {
            while i < c.len() && !c[i].is_whitespace() {
                first.push(c[i]);
                i += 1;
            }
        }
        out.push(first);
    }
    loop {
        while i < c.len() && c[i].is_whitespace() {
            i += 1;
        }
        if i >= c.len() {
            return out;
        }
        let (mut arg, mut quoted) = (String::new(), false);
        while i < c.len() && (quoted || !c[i].is_whitespace()) {
            let mut slashes = 0;
            while i < c.len() && c[i] == '\\' {
                slashes += 1;
                i += 1;
            }
            if i < c.len() && c[i] == '"' {
                arg.extend(std::iter::repeat_n('\\', slashes / 2));
                if slashes % 2 == 1 {
                    arg.push('"');
                } else {
                    quoted = !quoted;
                }
                i += 1;
            } else {
                arg.extend(std::iter::repeat_n('\\', slashes));
                if i < c.len() && (quoted || !c[i].is_whitespace()) {
                    arg.push(c[i]);
                    i += 1;
                }
            }
        }
        out.push(arg);
    }
}

/// Account name (without domain) that owns the process; cached per SID.
fn username(h: *mut c_void, cache: &mut HashMap<Vec<u8>, String>) -> Option<String> {
    unsafe {
        let mut tok = std::ptr::null_mut();
        if OpenProcessToken(h, 0x0008, &mut tok) == 0 {
            return None; // TOKEN_QUERY
        }
        let mut need = 0u32;
        GetTokenInformation(tok, 1, std::ptr::null_mut(), 0, &mut need); // TokenUser
        let mut buf = vec![0u8; need as usize];
        let ok = GetTokenInformation(tok, 1, buf.as_mut_ptr().cast(), need, &mut need);
        CloseHandle(tok);
        if ok == 0 {
            return None;
        }
        let sid = usize::from_ne_bytes(buf[..8].try_into().ok()?) as *const c_void; // TOKEN_USER.User.Sid
        let key = std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize).to_vec();
        if let Some(n) = cache.get(&key) {
            return Some(n.clone());
        }
        let (mut name, mut dom) = ([0u16; 256], [0u16; 256]);
        let (mut nl, mut dl, mut usage) = (256u32, 256u32, 0u32);
        if LookupAccountSidW(std::ptr::null(), sid, name.as_mut_ptr(), &mut nl, dom.as_mut_ptr(), &mut dl, &mut usage) == 0 {
            return None;
        }
        let n = String::from_utf16_lossy(&name[..nl as usize]);
        cache.insert(key, n.clone());
        Some(n)
    }
}

unsafe extern "system" fn add_pagefile(ctx: *mut c_void, info: *const PageFileInfo, _path: *const u16) -> i32 {
    unsafe { *(ctx as *mut u64) += (*info).total_in_use as u64 * 4096 };
    1
}

/// Physical memory `(total, available)` in bytes.
pub fn mem_total_available() -> (u64, u64) {
    let mut m = MemStatus { len: size_of::<MemStatus>() as u32, load: 0, tot_phys: 0, avail_phys: 0, tot_page: 0, avail_page: 0, tot_virt: 0, avail_virt: 0, ext: 0 };
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.tot_phys, m.avail_phys)
}

pub struct Host {
    live: HashMap<u32, Live>,
    users: HashMap<Vec<u8>, String>,
    mem_total: u64,
    mem_avail: u64,
}

impl Host {
    pub fn new() -> Self {
        Host { live: HashMap::new(), users: HashMap::new(), mem_total: 1, mem_avail: 0 }
    }

    pub fn refresh(&mut self, pids: &[u32]) {
        let mut m = MemStatus { len: size_of::<MemStatus>() as u32, load: 0, tot_phys: 0, avail_phys: 0, tot_page: 0, avail_page: 0, tot_virt: 0, avail_virt: 0, ext: 0 };
        unsafe { GlobalMemoryStatusEx(&mut m) };
        (self.mem_total, self.mem_avail) = (m.tot_phys.max(1), m.avail_phys);
        self.live.retain(|p, _| pids.contains(p));
        let now = Instant::now();
        for &p in pids {
            match self.live.get_mut(&p) {
                Some(l) => l.update(now),
                None => {
                    let l = Live::open(p, now, &mut self.users);
                    self.live.insert(p, l);
                }
            }
        }
    }

    pub fn process(&self, pid: u32) -> Option<ProcInfo> {
        let l = self.live.get(&pid).filter(|l| !l.gone)?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Some(ProcInfo {
            user: l.user.clone(),
            cpu: l.cpu,
            mem_pct: 100.0 * l.rss as f64 / self.mem_total as f64,
            rss: l.rss,
            secs: l.start.map(|s| now.saturating_sub(s)),
            command: l.command.clone(),
            noperm: l.noperm,
        })
    }

    pub fn memory(&self) -> MemInfo {
        let used = self.mem_total - self.mem_avail.min(self.mem_total);
        // Same definition psutil uses: swap total = commit limit - RAM, used = pagefile pages in use.
        let mut m = MemStatus { len: size_of::<MemStatus>() as u32, load: 0, tot_phys: 0, avail_phys: 0, tot_page: 0, avail_page: 0, tot_virt: 0, avail_virt: 0, ext: 0 };
        let mut swap_used = 0u64;
        unsafe {
            GlobalMemoryStatusEx(&mut m);
            K32EnumPageFilesW(add_pagefile, &mut swap_used as *mut u64 as *mut c_void);
        }
        let swap_total = m.tot_page.saturating_sub(m.tot_phys);
        let swap_pct = if swap_total > 0 { 100.0 * swap_used as f64 / swap_total as f64 } else { 0.0 };
        MemInfo {
            total: self.mem_total,
            used,
            free: self.mem_avail,
            pct: 100.0 * used as f64 / self.mem_total as f64,
            swap_total,
            swap_used: swap_used.min(swap_total),
            swap_free: swap_total.saturating_sub(swap_used),
            swap_pct,
            uptime: unsafe { GetTickCount64() } / 1000,
        }
    }
}

/// Windows has no load average; psutil reports zeros.
pub fn load_average() -> (f64, f64, f64) {
    (0.0, 0.0, 0.0)
}

/// Every process with its parent and thread count, from one toolhelp snapshot.
pub fn proc_table() -> Vec<ProcNode> {
    let mut v = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(2, 0); // TH32CS_SNAPPROCESS
        if snap as isize == -1 {
            return v;
        }
        let mut e: ProcEntry = std::mem::zeroed();
        e.size = size_of::<ProcEntry>() as u32;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            v.push(ProcNode { pid: e.pid, ppid: e.ppid, threads: e.threads });
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    v
}

/// Environment block of a 64-bit process, read out of its PEB (needs the same user or admin rights).
pub fn environ(pid: u32) -> Result<Vec<(String, String)>, String> {
    unsafe {
        let h = OpenProcess(0x0400 | 0x0010, 0, pid); // QUERY_INFORMATION | VM_READ
        if h.is_null() {
            return Err("access denied or no such process".into());
        }
        struct Guard(*mut c_void);
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe { CloseHandle(self.0) };
            }
        }
        let _g = Guard(h);
        let mut wow = 0usize;
        NtQueryInformationProcess(h, 26, (&mut wow as *mut usize).cast(), 8, std::ptr::null_mut()); // ProcessWow64Information
        if wow != 0 {
            return Err("32-bit processes are not supported".into());
        }
        let mut pbi = [0usize; 6];
        if NtQueryInformationProcess(h, 0, pbi.as_mut_ptr().cast(), 48, std::ptr::null_mut()) < 0 {
            return Err("cannot query the process".into());
        }
        let read = |addr: usize, buf: *mut c_void, len: usize| ReadProcessMemory(h, addr as *const c_void, buf, len, std::ptr::null_mut()) != 0;
        let (mut params, mut env, mut size) = (0usize, 0usize, 0usize);
        // PEB.ProcessParameters @0x20; RTL_USER_PROCESS_PARAMETERS.Environment @0x80, EnvironmentSize @0x3F0 (x64)
        if !read(pbi[1] + 0x20, (&mut params as *mut usize).cast(), 8)
            || !read(params + 0x80, (&mut env as *mut usize).cast(), 8)
            || !read(params + 0x3F0, (&mut size as *mut usize).cast(), 8)
            || size == 0
            || size > 64 << 20
        {
            return Err("cannot read the process environment".into());
        }
        let mut w = vec![0u16; size / 2];
        if !read(env, w.as_mut_ptr().cast(), size) {
            return Err("cannot read the process environment".into());
        }
        Ok(w.split(|&c| c == 0)
            .filter(|e| !e.is_empty())
            .map(String::from_utf16_lossy)
            .filter_map(|e| e.split_once('=').filter(|(k, _)| !k.is_empty()).map(|(k, v)| (k.to_string(), v.to_string())))
            .collect())
    }
}

/// Network / disk I/O counters are not collected on Windows (the exporter just omits those series).
pub fn net_io() -> Vec<NetIo> {
    Vec::new()
}
pub fn disk_io() -> Vec<DiskIo> {
    Vec::new()
}

/// Fixed drives with their sizes.
pub fn disk_usage() -> Vec<DiskUse> {
    let mut buf = [0u16; 512];
    let n = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    buf[..n.min(buf.len())]
        .split(|&c| c == 0)
        .filter(|r| !r.is_empty())
        .filter_map(|root| {
            let mut z = root.to_vec();
            z.push(0);
            if unsafe { GetDriveTypeW(z.as_ptr()) } != 3 {
                return None; // DRIVE_FIXED only
            }
            let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
            (unsafe { GetDiskFreeSpaceExW(z.as_ptr(), &mut avail, &mut total, &mut free) } != 0)
                .then(|| DiskUse { mount: String::from_utf16_lossy(root), total, used: total - free, free })
        })
        .collect()
}

pub fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "N/A".into())
}

/// Windows cannot deliver SIGINT to an arbitrary process.
pub fn interrupt(_pid: u32) -> Result<(), String> {
    Err("SIGINT is not available on Windows (use T or K)".into())
}

pub fn terminate(pid: u32, _force: bool) -> Result<(), String> {
    unsafe {
        let h = OpenProcess(0x0001, 0, pid); // PROCESS_TERMINATE; Windows has one hard-terminate for both T and K
        if h.is_null() {
            return Err("access denied or no such process".into());
        }
        let ok = TerminateProcess(h, 1);
        CloseHandle(h);
        if ok != 0 { Ok(()) } else { Err("TerminateProcess failed".into()) }
    }
}

/// (idle, total) CPU ticks since boot.
pub fn cpu_sample() -> (u64, u64) {
    let (mut i, mut k, mut u) = (Ft::default(), Ft::default(), Ft::default());
    unsafe { GetSystemTimes(&mut i, &mut k, &mut u) };
    (ft(i), ft(k) + ft(u)) // kernel time already includes idle
}

/// Local time as `Sat Dec 12 02:20:15 2026` (nvitop's `%a %b %d %H:%M:%S %Y`).
pub fn local_time_string() -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut t = SystemTime::default();
    unsafe { GetLocalTime(&mut t) };
    format!(
        "{} {} {:02} {:02}:{:02}:{:02} {}",
        DAYS[t.dow as usize % 7], MONTHS[(t.month as usize).clamp(1, 12) - 1], t.day, t.hour, t.min, t.sec, t.year
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        assert_eq!(split_args(r#""C:\Program Files\a.exe" /x "b c" d\"e"#), ["C:\\Program Files\\a.exe", "/x", "b c", "d\"e"]);
        assert_eq!(super::super::join_cmd(&split_args(r#""C:\a\b.exe" -k"#)), "C:\\a\\b.exe -k");
        assert_eq!(super::super::join_cmd(&split_args(r#""C:\Program Files\a.exe" x"#)), "\"C:\\Program Files\\a.exe\" x");
    }
}
