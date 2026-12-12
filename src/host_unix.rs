//! Linux host info read straight from `/proc`, plus the few libc calls with no file equivalent (no dependencies).
//! Numbers follow psutil, which the Python nvitop uses.
use super::{DiskIo, DiskUse, MemInfo, NetIo, ProcInfo, ProcNode};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_long, c_ulong};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[repr(C)]
struct Passwd {
    name: *const c_char,
    _rest: [usize; 7],
}
#[repr(C, align(8))]
struct Tm([u8; 128]); // larger than any libc's `struct tm`
#[repr(C)]
#[derive(Default)]
struct StatVfs {
    bsize: c_ulong,
    frsize: c_ulong,
    blocks: c_ulong,
    bfree: c_ulong,
    bavail: c_ulong,
    _rest: [u64; 16],
}
unsafe extern "C" {
    fn sysconf(name: c_int) -> c_long;
    fn getpwuid_r(uid: u32, pwd: *mut Passwd, buf: *mut c_char, len: usize, result: *mut *mut Passwd) -> c_int;
    fn localtime_r(time: *const i64, tm: *mut Tm) -> *mut Tm;
    fn strftime(s: *mut c_char, max: usize, format: *const c_char, tm: *const Tm) -> usize;
    fn statvfs(path: *const c_char, buf: *mut StatVfs) -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
}

/// (clock ticks per second, page size)
fn units() -> (f64, u64) {
    static UNITS: OnceLock<(f64, u64)> = OnceLock::new();
    *UNITS.get_or_init(|| unsafe { (sysconf(2).max(1) as f64, sysconf(30).max(1) as u64) })
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// The fields of `/proc/<pid>/stat` after the command name: `[0]` state, `[1]` ppid, `[11]`/`[12]` user/system ticks,
/// `[17]` threads, `[19]` start tick.
fn stat_fields(pid: u32) -> Option<Vec<String>> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(s[s.rfind(')')? + 2..].split_whitespace().map(str::to_string).collect())
}

fn user_name(uid: u32) -> String {
    let (mut pwd, mut buf, mut out) = (Passwd { name: std::ptr::null(), _rest: [0; 7] }, [0 as c_char; 4096], std::ptr::null_mut());
    let found = unsafe { getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut out) } == 0 && !out.is_null();
    if found { unsafe { CStr::from_ptr(pwd.name) }.to_string_lossy().into_owned() } else { uid.to_string() }
}

struct Seen {
    start: u64,
    user: String,
    ticks: u64,
    at: Instant,
    info: ProcInfo,
}

#[derive(Default)]
pub struct Host {
    seen: HashMap<u32, Seen>,
    users: HashMap<u32, String>,
    boot: u64,
}

/// Start tick of the processes on screen, so a signal never reaches a different process that reused the PID.
static STARTS: std::sync::Mutex<Option<HashMap<u32, u64>>> = std::sync::Mutex::new(None);

impl Host {
    pub fn new() -> Self {
        let boot = read("/proc/stat").lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok()).unwrap_or(0);
        Host { boot, ..Default::default() }
    }

    pub fn refresh(&mut self, pids: &[u32]) {
        let (ticks_per_sec, page) = units();
        let total = meminfo().total.max(1);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        let mut next = HashMap::with_capacity(pids.len());
        for &pid in pids {
            let Some(f) = stat_fields(pid) else { continue };
            let num = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            let (start, ticks, at) = (num(19), num(11) + num(12), Instant::now());
            let old = self.seen.remove(&pid).filter(|s| s.start == start);
            // CPU percent since the previous refresh; 0 on the first sighting, as psutil reports it
            let cpu = old.as_ref().map_or(0.0, |o| 100.0 * ticks.saturating_sub(o.ticks) as f64 / ticks_per_sec / at.duration_since(o.at).as_secs_f64().max(0.01));
            let user = old.map_or_else(
                || {
                    let status = read(&format!("/proc/{pid}/status"));
                    let uid = status.lines().find_map(|l| l.strip_prefix("Uid:")?.split_whitespace().next()?.parse::<u32>().ok());
                    uid.map_or_else(|| "N/A".to_string(), |u| self.users.entry(u).or_insert_with(|| user_name(u)).clone())
                },
                |o| o.user,
            );
            // read every time: a process keeps its PID and start time across exec
            let raw = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let args: Vec<String> = raw.strip_suffix(&[0]).unwrap_or(&raw).split(|&b| b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
            let noperm = raw.is_empty();
            // statm, as psutil reads it (the figure in `stat` is only approximate)
            let rss = read(&format!("/proc/{pid}/statm")).split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * page;
            let info = ProcInfo {
                user: user.clone(),
                cpu,
                mem_pct: 100.0 * rss as f64 / total as f64,
                rss,
                secs: (self.boot > 0).then(|| (now - (self.boot as f64 + start as f64 / ticks_per_sec)).max(0.0) as u64),
                command: if noperm { "No Permissions".to_string() } else { super::join_cmd(&args) },
                noperm,
            };
            next.insert(pid, Seen { start, user, ticks, at, info });
        }
        *STARTS.lock().unwrap() = Some(next.iter().map(|(&p, s)| (p, s.start)).collect());
        self.seen = next;
    }

    pub fn process(&self, pid: u32) -> Option<ProcInfo> {
        self.seen.get(&pid).map(|s| s.info.clone())
    }

    pub fn memory(&self) -> MemInfo {
        meminfo()
    }
}

fn meminfo() -> MemInfo {
    let text = read("/proc/meminfo");
    let kib = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')?.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0) * 1024;
    let (total, available) = (kib("MemTotal").max(1), kib("MemAvailable"));
    let (swap_total, swap_free) = (kib("SwapTotal"), kib("SwapFree"));
    let (used, swap_used) = (total.saturating_sub(available), swap_total.saturating_sub(swap_free));
    MemInfo {
        total,
        used,
        free: kib("MemFree"),
        pct: 100.0 * used as f64 / total as f64,
        swap_total,
        swap_used,
        swap_free,
        swap_pct: if swap_total > 0 { 100.0 * swap_used as f64 / swap_total as f64 } else { 0.0 },
        uptime: read("/proc/uptime").split_whitespace().next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0) as u64,
    }
}

/// Physical memory `(total, available)` in bytes.
pub fn mem_total_available() -> (u64, u64) {
    let m = meminfo();
    (m.total, m.total - m.used)
}

pub fn hostname() -> String {
    let h = read("/proc/sys/kernel/hostname").trim().to_string();
    let h = if h.is_empty() { "N/A".to_string() } else { h };
    // nvitop marks WSL hosts
    if read("/proc/sys/kernel/osrelease").to_lowercase().contains("microsoft") { format!("{h} (WSL)") } else { h }
}

pub fn terminate(pid: u32, force: bool) -> Result<(), String> {
    signal(pid, if force { 9 } else { 15 })
}

/// SIGINT, as nvitop's `I` key / Ctrl-C does.
pub fn interrupt(pid: u32) -> Result<(), String> {
    signal(pid, 2)
}

fn signal(pid: u32, sig: c_int) -> Result<(), String> {
    let listed = STARTS.lock().unwrap().as_ref().and_then(|m| m.get(&pid).copied());
    let current = stat_fields(pid).and_then(|f| f.get(19)?.parse::<u64>().ok());
    match current {
        None => return Err("no such process".into()),
        Some(c) if listed.is_some_and(|l| l != c) => return Err("the PID now belongs to another process".into()),
        _ => {}
    }
    // never 0 or negative: those address whole process groups
    let target = c_int::try_from(pid).ok().filter(|&p| p > 0).ok_or("invalid PID")?;
    if unsafe { kill(target, sig) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().to_string()) }
}

/// (idle, total) CPU ticks since boot.
pub fn cpu_sample() -> (u64, u64) {
    let s = read("/proc/stat");
    let v: Vec<u64> = s.lines().next().unwrap_or("").split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    (v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0), v.iter().sum())
}

pub fn local_time_string() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let mut tm = Tm([0; 128]);
    let mut buf = [0 as c_char; 64];
    unsafe {
        if localtime_r(&secs, &mut tm).is_null() || strftime(buf.as_mut_ptr(), buf.len(), c"%a %b %d %H:%M:%S %Y".as_ptr(), &tm) == 0 {
            return "N/A".into();
        }
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

pub fn load_average() -> (f64, f64, f64) {
    let v: Vec<f64> = read("/proc/loadavg").split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect();
    if v.len() == 3 { (v[0], v[1], v[2]) } else { (0.0, 0.0, 0.0) }
}

fn node_of(pid: u32) -> Option<ProcNode> {
    let f = stat_fields(pid)?;
    Some(ProcNode { pid, ppid: f.get(1)?.parse().ok()?, threads: f.get(17)?.parse().ok()? })
}

pub fn proc_table() -> Vec<ProcNode> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok()).filter_map(node_of).collect()
}

pub fn environ(pid: u32) -> Result<Vec<(String, String)>, String> {
    let raw = std::fs::read(format!("/proc/{pid}/environ")).map_err(|e| e.to_string())?;
    Ok(raw
        .split(|&b| b == 0)
        .filter_map(|e| {
            let e = String::from_utf8_lossy(e);
            e.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect())
}

pub fn net_io() -> Vec<NetIo> {
    read("/proc/net/dev")
        .lines()
        .skip(2)
        .filter_map(|l| {
            let (name, rest) = l.split_once(':')?;
            let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            // receive: bytes packets errs drop fifo frame compressed multicast | transmit: bytes packets ...
            Some(NetIo { name: name.trim().to_string(), rx_bytes: *v.first()?, rx_packets: *v.get(1)?, tx_bytes: *v.get(8)?, tx_packets: *v.get(9)? })
        })
        .collect()
}

pub fn disk_io() -> Vec<DiskIo> {
    read("/proc/diskstats")
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            // major minor name reads merged sectors-read ms writes merged sectors-written ...
            Some(DiskIo { name: f.get(2)?.to_string(), read_bytes: f.get(5)?.parse::<u64>().ok()? * 512, write_bytes: f.get(9)?.parse::<u64>().ok()? * 512 })
        })
        .collect()
}

pub fn disk_usage() -> Vec<DiskUse> {
    // like psutil's default: only disk-backed filesystems (those /proc/filesystems does not mark "nodev"), plus zfs
    let physical: Vec<String> = read("/proc/filesystems").lines().filter(|l| !l.starts_with("nodev") || l.ends_with("zfs")).filter_map(|l| l.split_whitespace().last().map(str::to_string)).collect();
    let mut seen = Vec::new();
    read("/proc/mounts")
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (_, mount, fstype) = (f.next()?, f.next()?, f.next()?);
            if !physical.iter().any(|p| p == fstype) {
                return None;
            }
            // /proc/mounts writes space, tab, newline and backslash as octal escapes
            let mount = mount.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\");
            if seen.contains(&mount) {
                return None;
            }
            seen.push(mount.clone());
            let mut s = StatVfs::default();
            let path = std::ffi::CString::new(mount.clone()).ok()?;
            if unsafe { statvfs(path.as_ptr(), &mut s) } != 0 {
                return None;
            }
            let unit = s.frsize as u64;
            Some(DiskUse { mount, total: s.blocks as u64 * unit, used: (s.blocks - s.bfree.min(s.blocks)) as u64 * unit, free: s.bavail as u64 * unit })
        })
        .collect()
}
