//! Linux / macOS host info via sysinfo. (Not exercised on this Windows machine: only `cargo check`-ed.)
use super::ProcInfo;
use sysinfo::{MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind, Users};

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
            secs: (p.start_time() > 0).then(|| now.saturating_sub(p.start_time())),
            command,
            noperm,
        })
    }

    /// (used bytes, used %, swap %, uptime secs)
    pub fn memory(&self) -> (u64, f64, f64, u64) {
        let (t, u) = (self.sys.total_memory().max(1), self.sys.used_memory());
        let swap = if self.sys.total_swap() > 0 { 100.0 * self.sys.used_swap() as f64 / self.sys.total_swap() as f64 } else { 0.0 };
        (u, 100.0 * u as f64 / t as f64, swap, System::uptime().unwrap_or(0))
    }
}

pub fn hostname() -> String {
    System::host_name().unwrap_or_else(|_| "N/A".into())
}

pub fn terminate(pid: u32, force: bool) -> Result<(), String> {
    let sig = if force { "-KILL" } else { "-TERM" };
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
