//! Library API, the Rust counterpart of nvitop's Python API (`Device`, `GpuProcess`, `select_devices`,
//! `ResourceMetricCollector`): open a [`Session`], take [`Frame`] snapshots, select devices, aggregate metrics.
//!
//! ```no_run
//! let mut s = nvitop_rs::api::Session::new(None).unwrap();
//! let frame = s.snapshot();
//! for g in &frame.gpus {
//!     println!("GPU {} {}: {:?}/{:?} bytes used, {:?}% util", g.idx, g.name, g.mem_used, g.mem_total, g.gpu_util);
//! }
//! let ids = nvitop_rs::api::select_devices(&frame, None, &nvitop_rs::api::SelectOpts { min_free_memory: Some(8 << 30), ..Default::default() });
//! println!("CUDA_VISIBLE_DEVICES={}", ids.join(","));
//! ```
pub use crate::collect::{dev_label, DevId, Filters, Frame, Gpu, Proc};
pub use crate::select::{human2bytes, select_devices, SelectOpts};

use crate::collect::{self, Ctx, Opts, Target};
use crate::{host, nvml::Nvml};
use std::collections::BTreeMap;

/// An initialised NVML plus the host-side state needed to turn it into [`Frame`]s.
pub struct Session {
    nv: Nvml,
    targets: Vec<Target>,
    host: host::Host,
    prev: Vec<Gpu>,
    cpu: (u64, u64),
    n: u32,
    pub driver_version: String,
    pub cuda_driver_version: String,
    pub hostname: String,
}

impl Session {
    /// `only`: restrict to these physical device indices.
    pub fn new(only: Option<&[u32]>) -> Result<Self, String> {
        let nv = Nvml::init()?;
        let targets = collect::discover(&nv, only);
        let (driver_version, cuda_driver_version) = (nv.driver_version().unwrap_or_else(|| "N/A".into()), nv.cuda_version().unwrap_or_else(|| "N/A".into()));
        Ok(Session { nv, targets, host: host::Host::new(), prev: Vec::new(), cpu: host::cpu_sample(), n: 0, driver_version, cuda_driver_version, hostname: host::hostname() })
    }

    /// Number of physical devices.
    pub fn device_count(&self) -> usize {
        self.targets.iter().filter(|t| t.id.1.is_none()).count()
    }

    /// Devices (and MIG children), their processes and host numbers right now. CPU utilisation is measured since the previous call.
    pub fn snapshot(&mut self) -> Frame {
        let now = host::cpu_sample();
        let cpu = host::cpu_percent(self.cpu, now);
        self.cpu = now;
        let o = Opts { slow: self.n % 5 == 0, extras: true };
        self.n += 1;
        let f = collect::collect(&self.nv, &self.targets, &mut self.host, cpu, &self.prev, o, &Filters::default());
        self.prev = f.gpus.clone();
        f
    }

    /// Physical device indices named by a `CUDA_VISIBLE_DEVICES` value (indices or UUID prefixes).
    pub fn cuda_visible_devices(&self, spec: &str) -> Vec<u32> {
        collect::cuda_visible(&self.nv, spec)
    }

    pub fn context(&self) -> Ctx {
        Ctx { driver: self.driver_version.clone(), cuda: self.cuda_driver_version.clone(), user: host::username(), hostname: self.hostname.clone() }
    }
}

/// Summary of the samples of one metric.
#[derive(Clone, Debug, PartialEq)]
pub struct Stat {
    pub last: f64,
    pub mean: f64,
    pub min: f64,
    pub max: f64,
    pub count: usize,
}

/// Samples GPU / host metrics on demand and reports last / mean / min / max per metric (nvitop's `ResourceMetricCollector`).
/// Keys look like `gpu:0/memory_used_MiB` and `host/cpu_percent`.
pub struct ResourceMetricCollector {
    pub session: Session,
    samples: BTreeMap<String, Vec<f64>>,
}

impl ResourceMetricCollector {
    pub fn new(session: Session) -> Self {
        ResourceMetricCollector { session, samples: BTreeMap::new() }
    }

    /// Take one sample.
    pub fn sample(&mut self) {
        let f = self.session.snapshot();
        let mut put = |k: String, v: Option<f64>| {
            if let Some(v) = v.filter(|v| v.is_finite()) {
                self.samples.entry(k).or_default().push(v);
            }
        };
        put("host/cpu_percent".into(), Some(f.cpu));
        put("host/memory_percent".into(), Some(f.mem.pct));
        put("host/swap_percent".into(), Some(f.mem.swap_pct));
        for g in &f.gpus {
            let p = format!("gpu:{}", dev_label(g.id()));
            put(format!("{p}/memory_used_MiB"), g.mem_used.map(|v| v as f64 / 1048576.0));
            put(format!("{p}/gpu_utilization"), g.gpu_util.map(f64::from));
            put(format!("{p}/memory_utilization"), g.mem_util.map(f64::from));
            put(format!("{p}/power_W"), g.power.map(|v| v as f64 / 1000.0));
            put(format!("{p}/temperature_C"), g.temp.map(f64::from));
        }
    }

    /// Aggregate everything sampled so far.
    pub fn collect(&self) -> BTreeMap<String, Stat> {
        self.samples
            .iter()
            .map(|(k, v)| {
                let (min, max) = v.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |a, &x| (a.0.min(x), a.1.max(x)));
                (k.clone(), Stat { last: *v.last().unwrap(), mean: v.iter().sum::<f64>() / v.len() as f64, min, max, count: v.len() })
            })
            .collect()
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }
}
