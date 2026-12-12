//! Data model and collection: one `Frame` per refresh (devices incl. MIG children, GPU processes, host numbers).
use crate::fmt::*;
use crate::host;
use crate::nvml::{Dev, Nvml};

/// (physical index, MIG index). `None` as the second part means the physical device itself.
pub type DevId = (u32, Option<u32>);

pub fn dev_label(id: DevId) -> String {
    match id.1 {
        Some(m) => format!("{}:{}", id.0, m),
        None => id.0.to_string(),
    }
}

#[derive(Clone)]
pub struct Gpu {
    pub idx: u32,
    pub mig: Option<u32>,
    pub uuid: String,
    pub name: String,
    pub bus: String,
    pub model: String, // WDDM/TCC on Windows, persistence mode elsewhere
    pub display: String,
    pub pstate: String,
    pub ecc: String,
    pub compute: String,
    pub mig_mode: String, // Enabled / Disabled / N/A
    pub gi: Option<u32>,
    pub ci: Option<u32>,
    pub bar1_used: Option<u64>,
    pub bar1_total: Option<u64>,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    pub gpu_util: Option<u32>,
    pub mem_util: Option<u32>,
    pub enc: Option<u32>,
    pub dec: Option<u32>,
    pub sm_clk: Option<u32>,
    pub mem_clk: Option<u32>,
    pub gfx_clk: Option<u32>,
    pub vid_clk: Option<u32>,
    pub fan: Option<u32>,
    pub temp: Option<u32>,
    pub power: Option<u32>,
    pub limit: Option<u32>,
    pub pcie_tx: Option<u32>, // KB/s
    pub pcie_rx: Option<u32>,
    /// NVLink throughput per link in KiB/s: (transmit, receive), since the previous snapshot.
    pub nvlink: Vec<(Option<f64>, Option<f64>)>,
    nvlink_counters: Vec<Option<(u64, i64)>>,
}

impl Gpu {
    pub fn id(&self) -> DevId {
        (self.idx, self.mig)
    }
}

pub struct Proc {
    pub dev: DevId,
    pub pid: u32,
    pub ty: &'static str,
    pub mem: Option<u64>,
    pub sm: Option<u32>,
    pub mem_util: Option<u32>,
    pub enc: Option<u32>,
    pub dec: Option<u32>,
    pub user: String,
    pub cpu: f64,
    pub mem_pct: f64,
    pub rss: u64,
    pub secs: Option<u64>,
    pub command: String,
    pub noperm: bool,
    pub gone: bool,
}

pub struct Frame {
    pub gpus: Vec<Gpu>,
    pub procs: Vec<Proc>,
    pub cpu: f64,
    pub mem: host::MemInfo,
    pub load: (f64, f64, f64),
}

pub struct Ctx {
    pub driver: String,
    pub cuda: String,
    pub user: String,
    pub hostname: String,
}

/// A device NVML knows about. `leaf` devices own processes: MIG children, or physical devices without MIG.
#[derive(Clone, Copy)]
pub struct Target {
    pub id: DevId,
    pub h: Dev,
    pub leaf: bool,
}

/// Command-line process filters (all must match, like nvitop's).
#[derive(Default, Clone)]
pub struct Filters {
    pub compute: bool,
    pub only_compute: bool,
    pub graphics: bool,
    pub only_graphics: bool,
    pub users: Option<Vec<String>>,
    pub pids: Option<Vec<u32>>,
}

impl Filters {
    pub fn keep(&self, p: &Proc) -> bool {
        let (c, g, x) = (p.ty == "C", p.ty == "G", p.ty == "X");
        (!self.compute || c || x)
            && (!self.only_compute || (!g && !x))
            && (!self.graphics || g || x)
            && (!self.only_graphics || (!c && !x))
            && self.users.as_ref().is_none_or(|u| u.contains(&p.user))
            && self.pids.as_ref().is_none_or(|v| v.contains(&p.pid))
    }
}

/// What a refresh should read beyond the core numbers.
#[derive(Clone, Copy, Default)]
pub struct Opts {
    pub slow: bool,   // fan, temperature, P-state, ... (nvitop caches these for 5 s)
    pub extras: bool, // encoder/decoder, PCIe, NVLink, graphics/video clocks: only the exporter and the library API need them
}

/// All devices (physical + MIG children) in display order, restricted to `only` (physical indices) when given.
pub fn discover(nv: &Nvml, only: Option<&[u32]>) -> Vec<Target> {
    let mut v = Vec::new();
    for i in 0..nv.device_count() {
        if only.is_some_and(|o| !o.contains(&i)) {
            continue;
        }
        let Some(h) = nv.device(i) else { continue };
        let migs = if nv.mig_enabled(h) == Some(true) { nv.mig_devices(h) } else { Vec::new() };
        v.push(Target { id: (i, None), h, leaf: migs.is_empty() });
        v.extend(migs.into_iter().enumerate().map(|(k, m)| Target { id: (i, Some(k as u32)), h: m, leaf: true }));
    }
    v
}

/// Parse `CUDA_VISIBLE_DEVICES` into physical device indices (integers, or UUID prefixes matched against `nv`).
pub fn cuda_visible(nv: &Nvml, spec: &str) -> Vec<u32> {
    let uuids: Vec<(u32, String)> = (0..nv.device_count()).filter_map(|i| Some((i, nv.uuid(nv.device(i)?)?))).collect();
    let mut out = Vec::new();
    for tok in spec.split(',').map(str::trim) {
        let idx = match tok.parse::<u32>() {
            Ok(i) => Some(i),
            Err(_) => uuids.iter().find(|(_, u)| !tok.is_empty() && u.starts_with(tok)).map(|(i, _)| *i),
        };
        match idx {
            Some(i) if !out.contains(&i) => out.push(i),
            Some(_) => {}
            None => break, // an invalid entry hides everything after it, as in CUDA
        }
    }
    out
}

/// Static fields (name, bus id, driver model) are read once; "slow" ones every few seconds; the rest on every tick.
fn snapshot(nv: &Nvml, t: &Target, old: Option<&Gpu>, o: Opts) -> Gpu {
    let (h, first) = (t.h, old.is_none());
    let mut g = old.cloned().unwrap_or_else(|| {
        let model = if cfg!(windows) {
            match nv.driver_model(h) {
                Some(0) => "WDDM",
                Some(1) => "TCC",
                Some(2) => "MCDM",
                _ => NA,
            }
        } else {
            match nv.persistence(h) {
                Some(0) => "Off",
                Some(1) => "On",
                _ => NA,
            }
        };
        let ids = t.id.1.and_then(|_| nv.mig_ids(h));
        Gpu {
            idx: t.id.0,
            mig: t.id.1,
            uuid: nv.uuid(h).unwrap_or_else(|| NA.into()),
            name: nv.name(h).unwrap_or_else(|| NA.into()),
            bus: nv.bus_id(h).unwrap_or_else(|| NA.into()),
            model: model.into(),
            mig_mode: match nv.mig_enabled(h) {
                Some(true) => "Enabled",
                Some(false) => "Disabled",
                None => NA,
            }
            .into(),
            gi: ids.map(|i| i.0),
            ci: ids.map(|i| i.1),
            display: NA.into(),
            pstate: NA.into(),
            ecc: NA.into(),
            compute: NA.into(),
            bar1_used: None,
            bar1_total: None,
            mem_used: None,
            mem_total: None,
            gpu_util: None,
            mem_util: None,
            enc: None,
            dec: None,
            sm_clk: None,
            mem_clk: None,
            gfx_clk: None,
            vid_clk: None,
            fan: None,
            temp: None,
            power: None,
            limit: None,
            pcie_tx: None,
            pcie_rx: None,
            nvlink: Vec::new(),
            nvlink_counters: Vec::new(),
        }
    });
    if first || o.slow {
        g.display = match nv.display_active(h) {
            Some(0) => "Off",
            Some(1) => "On",
            _ => NA,
        }
        .into();
        g.pstate = nv.pstate(h).map_or(NA.into(), |p| format!("P{p}"));
        g.ecc = nv.ecc_uncorrected_volatile(h).map_or(NA.into(), |e| e.to_string());
        g.compute = match nv.compute_mode(h) {
            Some(0) => "Default",
            Some(1) => "E. Thread",
            Some(2) => "Prohibited",
            Some(3) => "E. Process",
            _ => NA,
        }
        .into();
        g.fan = nv.fan(h);
        g.temp = nv.temp(h);
        g.limit = nv.power_limit(h);
        if t.id.1.is_some() || g.mig_mode == "Enabled" {
            let b = nv.bar1(h);
            (g.bar1_used, g.bar1_total) = (b.map(|b| b.used), b.map(|b| b.total));
        }
    }
    // Unified memory (GPU shares the host's RAM): report total and total - available, as nvitop does.
    let mem = nv.memory(h).map(|m| {
        if m.total > 0 {
            return m;
        }
        let (total, available) = host::mem_total_available();
        crate::nvml::Mem { total, free: available, used: total.saturating_sub(available) }
    });
    let rates = nv.rates(h);
    g.mem_used = mem.map(|m| m.used);
    g.mem_total = mem.map(|m| m.total);
    g.gpu_util = rates.map(|r| r.gpu);
    g.mem_util = rates.map(|r| r.memory);
    g.sm_clk = nv.clock(h, 1);
    g.mem_clk = nv.clock(h, 2);
    g.power = nv.power(h);
    if o.extras {
        g.enc = nv.encoder_util(h);
        g.dec = nv.decoder_util(h);
        g.gfx_clk = nv.clock(h, 0);
        g.vid_clk = nv.clock(h, 3);
        g.pcie_tx = nv.pcie_throughput(h, false);
        g.pcie_rx = nv.pcie_throughput(h, true);
        let links = nv.nvlink_count(h);
        if g.nvlink_counters.is_empty() && links > 0 {
            g.nvlink_counters = nv.nvlink_counters(h, links);
            std::thread::sleep(std::time::Duration::from_millis(20)); // the first reading needs an interval
        }
        let now = nv.nvlink_counters(h, links);
        let rate = |i: usize| match (g.nvlink_counters.get(i).copied().flatten(), now.get(i).copied().flatten()) {
            (Some((a, t0)), Some((b, t1))) if t1 > t0 && b >= a => Some(1e6 * (b - a) as f64 / (t1 - t0) as f64),
            _ => None,
        };
        let n = now.len() / 2;
        g.nvlink = (0..n).map(|i| (rate(i), rate(n + i))).collect();
        g.nvlink_counters = now;
    }
    g
}

/// Everything one refresh needs. GPU stats, NVML process lists and host process info are independent
/// slow syscalls, so the GPU snapshot runs on its own thread while the main thread does the process side.
/// `prev` is the previous frame's GPUs (for the caches).
pub fn collect(nv: &Nvml, devs: &[Target], hs: &mut host::Host, cpu: f64, prev: &[Gpu], o: Opts, f: &Filters) -> Frame {
    std::thread::scope(|s| {
        let gpus_job = s.spawn(|| devs.iter().enumerate().map(|(k, t)| snapshot(nv, t, prev.get(k), o)).collect::<Vec<Gpu>>());
        let mut procs = gather_procs(nv, devs, hs);
        procs.retain(|p| f.keep(p));
        let mem = hs.memory();
        Frame { gpus: gpus_job.join().expect("gpu snapshot thread"), procs, cpu, mem, load: host::load_average() }
    })
}

type RawProc = (DevId, u32, u8, Option<u64>, Option<u32>, Option<u32>, Option<u32>, Option<u32>);

fn gather_procs(nv: &Nvml, devs: &[Target], hs: &mut host::Host) -> Vec<Proc> {
    // (dev, pid, type flags, gpu mem, sm util, mem util, enc, dec)
    let mut raw: Vec<RawProc> = Vec::new();
    for t in devs.iter().filter(|t| t.leaf) {
        let start = raw.len();
        let mut found_na = false;
        for (flag, list) in [(1u8, nv.compute_procs(t.h)), (2u8, nv.graphics_procs(t.h))] {
            for p in list {
                let mem = (p.used != u64::MAX).then_some(p.used);
                found_na |= mem.is_none();
                match raw[start..].iter_mut().find(|e| e.1 == p.pid) {
                    Some(e) => e.2 |= flag,
                    None => raw.push((t.id, p.pid, flag, mem, None, None, None, None)),
                }
            }
        }
        if raw.len() > start {
            let since = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as u64).saturating_sub(1_000_000);
            let mut samples = nv.proc_util(t.h, since);
            samples.sort_by_key(|s| s.ts);
            for s in &samples {
                if let Some(e) = raw[start..].iter_mut().find(|e| e.1 == s.pid) {
                    (e.4, e.5, e.6, e.7) = (Some(s.sm), Some(s.mem), Some(s.enc), Some(s.dec));
                }
            }
            if !found_na {
                for e in &mut raw[start..] {
                    if !samples.iter().any(|s| s.pid == e.1) {
                        (e.4, e.5, e.6, e.7) = (Some(0), Some(0), Some(0), Some(0));
                    }
                }
            }
        }
    }
    let pids: Vec<u32> = raw.iter().map(|e| e.1).collect();
    hs.refresh(&pids);
    let mut procs: Vec<Proc> = raw
        .into_iter()
        .map(|(dev, pid, flags, mem, sm, mem_util, enc, dec)| {
            let info = hs.process(pid);
            Proc {
                dev,
                pid,
                ty: match flags {
                    3 => "X",
                    1 => "C",
                    2 => "G",
                    _ => NA,
                },
                mem,
                sm,
                mem_util,
                enc,
                dec,
                user: info.as_ref().map_or(NA.into(), |i| i.user.clone()),
                cpu: info.as_ref().map_or(0.0, |i| i.cpu),
                mem_pct: info.as_ref().map_or(0.0, |i| i.mem_pct),
                rss: info.as_ref().map_or(0, |i| i.rss),
                secs: info.as_ref().and_then(|i| i.secs),
                command: info.as_ref().map_or("No Such Process".into(), |i| i.command.clone()),
                noperm: info.as_ref().is_some_and(|i| i.noperm),
                gone: info.is_none(),
            }
        })
        .collect();
    procs.sort_by(|a, b| (a.dev, a.gone, &a.user, a.pid).cmp(&(b.dev, b.gone, &b.user, b.pid)));
    procs
}
