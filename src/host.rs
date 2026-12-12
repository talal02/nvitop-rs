//! Host (CPU / memory / process) info. Only the PIDs NVML reports are queried, never the whole process table.
//! The platform halves live in `host_win.rs` (raw Win32, no dependencies) and `host_unix.rs` (sysinfo).
#[cfg(windows)]
#[path = "host_win.rs"]
mod imp;
#[cfg(not(windows))]
#[path = "host_unix.rs"]
mod imp;

pub use imp::*;

/// Host memory in bytes plus percentages, psutil style.
#[derive(Default, Clone, Copy)]
pub struct MemInfo {
    pub total: u64,
    pub used: u64,
    pub free: u64,
    pub pct: f64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub swap_free: u64,
    pub swap_pct: f64,
    pub uptime: u64,
}

/// One row of the system process table (for the tree view).
pub struct ProcNode {
    pub pid: u32,
    pub ppid: u32,
    pub threads: u32,
}

pub struct NetIo {
    pub name: String,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub tx_packets: u64,
    pub rx_packets: u64,
}

pub struct DiskIo {
    pub name: String,
    pub read_bytes: u64,
    pub write_bytes: u64,
}

pub struct DiskUse {
    pub mount: String,
    pub total: u64,
    pub used: u64,
    pub free: u64,
}

pub struct ProcInfo {
    pub user: String,
    pub cpu: f64,
    pub mem_pct: f64,
    pub rss: u64,
    pub secs: Option<u64>,
    pub command: String,
    pub noperm: bool,
}

pub fn username() -> String {
    std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_else(|_| "N/A".into())
}

pub fn cpu_percent(a: (u64, u64), b: (u64, u64)) -> f64 {
    let total = b.1.saturating_sub(a.1);
    if total == 0 { 0.0 } else { (100.0 * (1.0 - b.0.saturating_sub(a.0) as f64 / total as f64)).clamp(0.0, 100.0) }
}

/// Join arguments the way Python's `subprocess.list2cmdline` does for display: quote only args with spaces/tabs/quotes.
pub fn join_cmd<S: AsRef<str>>(args: &[S]) -> String {
    args.iter()
        .map(|a| {
            let a = a.as_ref();
            if a.is_empty() || a.contains([' ', '\t', '"']) { format!("\"{}\"", a.replace('"', "\\\"")) } else { a.to_string() }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
