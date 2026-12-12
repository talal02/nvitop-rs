//! Linux / macOS host info: sysinfo for the per-process numbers, /proc for the rest (parents, load, network, disk I/O).
use super::{DiskIo, DiskUse, MemInfo, NetIo, ProcInfo, ProcNode};
use sysinfo::{Disks, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind, Users};

pub struct Host {
    sys: System,
    users: Option<Users>,
}

impl Host {
    pub fn new() -> Self {
        Host { sys: System::new().expect("sysinfo init"), users: Users::new_with_refreshed_list().ok() }
    }

    pub fn refresh(&mut self, pids: &[u32]) {
        self.sys.refresh_memory_specifics(MemoryRefreshKind::everything());
        let ids: Vec<Pid> = pids.iter().map(|&p| Pid::from_u32(p)).collect();
        let kind = ProcessRefreshKind::nothing().with_cpu().with_memory().with_cmd(UpdateKind::OnlyIfNotSet).with_user(UpdateKind::OnlyIfNotSet);
        self.sys.refresh_processes_specifics(ProcessesToUpdate::Some(&ids), true, kind);
    }

    pub fn process(&self, pid: u32) -> Option<ProcInfo> {
        let p = self.sys.process(Pid::from_u32(pid))?;
        let user = p.user_id().and_then(|u| self.users.as_ref()?.get_user_by_id(u)).map_or("N/A".to_string(), |u| u.name().to_string());
        let (command, noperm) = match p.cmd() {
            [] => ("No Permissions".to_string(), true),
            c => (super::join_cmd(&c.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()), false),
        };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Some(ProcInfo {
            user,
            cpu: p.cpu_usage() as f64,
            mem_pct: 100.0 * p.memory() as f64 / self.sys.total_memory().max(1) as f64,
            rss: p.memory(),
            secs: (p.start_time() > 0).then(|| now.saturating_sub(p.start_time())),
            command,
            noperm,
        })
    }

    pub fn memory(&self) -> MemInfo {
        let (total, used) = (self.sys.total_memory().max(1), self.sys.used_memory());
        let (st, su) = (self.sys.total_swap(), self.sys.used_swap());
        MemInfo {
            total,
            used,
            free: self.sys.free_memory(),
            pct: 100.0 * used as f64 / total as f64,
            swap_total: st,
            swap_used: su,
            swap_free: st.saturating_sub(su),
            swap_pct: if st > 0 { 100.0 * su as f64 / st as f64 } else { 0.0 },
            uptime: System::uptime().unwrap_or(0),
        }
    }
}

pub fn hostname() -> String {
    let h = System::host_name().unwrap_or_else(|_| "N/A".into());
    // nvitop marks WSL hosts
    if std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|s| s.to_lowercase().contains("microsoft")) { format!("{h} (WSL)") } else { h }
}

pub fn terminate(pid: u32, force: bool) -> Result<(), String> {
    signal(pid, if force { "-KILL" } else { "-TERM" })
}

/// SIGINT, as nvitop's `I` key / Ctrl-C does.
pub fn interrupt(pid: u32) -> Result<(), String> {
    signal(pid, "-INT")
}

fn signal(pid: u32, sig: &str) -> Result<(), String> {
    match std::process::Command::new("kill").args([sig, &pid.to_string()]).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err("kill failed (permission denied or no such process)".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// (idle, total) CPU ticks since boot (Linux only; elsewhere 0 %).
pub fn cpu_sample() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let v: Vec<u64> = s.lines().next().unwrap_or("").split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    (v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0), v.iter().sum())
}

pub fn local_time_string() -> String {
    chrono::Local::now().format("%a %b %d %H:%M:%S %Y").to_string()
}

pub fn load_average() -> (f64, f64, f64) {
    System::load_average().map_or((0.0, 0.0, 0.0), |l| (l.one, l.five, l.fifteen))
}

/// Parent and thread count from `/proc/<pid>/stat` (fields after the `)` that closes the command name).
fn stat_of(pid: u32) -> Option<ProcNode> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let f: Vec<&str> = s[s.rfind(')')? + 2..].split_whitespace().collect(); // f[0] = state, f[1] = ppid, f[17] = num_threads
    Some(ProcNode { pid, ppid: f.get(1)?.parse().ok()?, threads: f.get(17)?.parse().ok()? })
}

pub fn proc_table() -> Vec<ProcNode> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok()).filter_map(stat_of).collect()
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
    let s = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
    s.lines()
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
    let s = std::fs::read_to_string("/proc/diskstats").unwrap_or_default();
    s.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            // major minor name reads merged sectors-read ms writes merged sectors-written ...
            Some(DiskIo { name: f.get(2)?.to_string(), read_bytes: f.get(5)?.parse::<u64>().ok()? * 512, write_bytes: f.get(9)?.parse::<u64>().ok()? * 512 })
        })
        .collect()
}

pub fn disk_usage() -> Vec<DiskUse> {
    let Ok(disks) = Disks::new_with_refreshed_list() else { return Vec::new() };
    // like psutil's default: only disk-backed filesystems (those /proc/filesystems does not mark "nodev")
    let phys: Vec<String> = std::fs::read_to_string("/proc/filesystems").unwrap_or_default().lines().filter(|l| !l.starts_with("nodev")).map(|l| l.trim().to_string()).collect();
    disks
        .iter()
        .filter(|d| phys.is_empty() || phys.iter().any(|f| f.as_str() == d.file_system().to_string_lossy()))
        .map(|d| DiskUse { mount: d.mount_point().to_string_lossy().into_owned(), total: d.total_space(), used: d.total_space() - d.available_space(), free: d.available_space() })
        .collect()
}
