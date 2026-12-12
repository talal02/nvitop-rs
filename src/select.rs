//! `nvisel`: pick GPUs by free memory / utilisation and print them as `CUDA_VISIBLE_DEVICES` (port of nvitop's `select_devices`).
use crate::collect::{Frame, Gpu};
use std::collections::HashMap;

#[derive(Clone)]
pub struct SelectOpts {
    pub uuid_format: bool,
    pub force_index: bool,
    pub min_count: usize,
    pub max_count: Option<usize>,
    pub min_free_memory: Option<u64>,
    pub min_total_memory: Option<u64>,
    pub max_gpu_utilization: Option<u32>,
    pub max_memory_utilization: Option<u32>,
    pub tolerance: u32, // percent
    pub free_accounts: Vec<String>,
    pub sort: bool,
}

impl Default for SelectOpts {
    fn default() -> Self {
        SelectOpts {
            uuid_format: false,
            force_index: false,
            min_count: 0,
            max_count: None,
            min_free_memory: None,
            min_total_memory: None,
            max_gpu_utilization: None,
            max_memory_utilization: None,
            tolerance: 0,
            free_accounts: Vec::new(),
            sort: true,
        }
    }
}

/// "8GiB", "512MiB", "4G", "1.5T", "100" (bytes): binary units, like nvitop's `human2bytes`.
pub fn human2bytes(s: &str) -> Result<u64, String> {
    let t = s.trim();
    let split = t.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(t.len());
    let num: f64 = t[..split].parse().map_err(|_| format!("invalid size {s:?}"))?;
    let unit = t[split..].trim().to_ascii_lowercase();
    let unit = unit.strip_suffix('b').unwrap_or(&unit);
    let unit = unit.strip_suffix('i').unwrap_or(unit);
    let shift = match unit {
        "" => 0,
        "k" => 10,
        "m" => 20,
        "g" => 30,
        "t" => 40,
        "p" => 50,
        _ => return Err(format!("invalid size {s:?}")),
    };
    Ok((num * (1u64 << shift) as f64) as u64)
}

/// Leaf devices of a frame: MIG children, or physical devices that have none.
pub fn leaf_gpus(f: &Frame) -> Vec<&Gpu> {
    f.gpus.iter().filter(|g| g.mig.is_some() || !f.gpus.iter().any(|o| o.idx == g.idx && o.mig.is_some())).collect()
}

/// Identifiers (indices, or UUIDs for MIG devices / `uuid_format`) of the devices that fit the constraints.
/// `f` is a current frame; `candidates` optionally restricts the superset (physical indices).
pub fn select_devices(f: &Frame, candidates: Option<&[u32]>, o: &SelectOpts) -> Vec<String> {
    if o.max_count == Some(0) {
        return Vec::new();
    }
    let tol = o.tolerance as f64 / 100.0;
    // (gpu, free, used, loosened constraints)
    let mut av: Vec<(&Gpu, f64, f64, u32)> = leaf_gpus(f)
        .into_iter()
        .filter(|g| candidates.is_none_or(|c| c.contains(&g.idx)))
        .map(|g| {
            let used = g.mem_used.map_or(f64::NAN, |v| v as f64);
            let free = g.mem_total.zip(g.mem_used).map_or(f64::NAN, |(t, u)| t.saturating_sub(u) as f64);
            (g, free, used, 0)
        })
        .collect();
    if !o.free_accounts.is_empty() {
        let mut extra: HashMap<crate::collect::DevId, u64> = HashMap::new();
        for p in f.procs.iter().filter(|p| o.free_accounts.contains(&p.user)) {
            *extra.entry(p.dev).or_default() += p.mem.unwrap_or(0);
        }
        for a in &mut av {
            let e = extra.get(&a.0.id()).copied().unwrap_or(0) as f64;
            a.1 += e;
            a.2 -= e;
        }
    }
    // A constraint is checked against the loosened bound; failing the strict bound is counted for the sort order.
    let apply = |av: &mut Vec<(&Gpu, f64, f64, u32)>, strict: &dyn Fn(&(&Gpu, f64, f64, u32)) -> bool, loose: &dyn Fn(&(&Gpu, f64, f64, u32)) -> bool| {
        av.retain_mut(|a| {
            a.3 += u32::from(!strict(a));
            loose(a)
        });
    };
    if let Some(m) = o.min_free_memory {
        apply(&mut av, &|a| a.1 >= m as f64, &|a| a.1 >= m as f64 * (1.0 - tol));
    }
    if let Some(m) = o.min_total_memory {
        apply(&mut av, &|a| a.0.mem_total.is_some_and(|t| t as f64 >= m as f64), &|a| a.0.mem_total.is_some_and(|t| t as f64 >= m as f64 * (1.0 - tol)));
    }
    if let Some(m) = o.max_gpu_utilization {
        apply(&mut av, &|a| a.0.gpu_util.is_some_and(|u| u <= m), &|a| a.0.gpu_util.is_some_and(|u| u as f64 <= m as f64 + 100.0 * tol));
    }
    if let Some(m) = o.max_memory_utilization {
        apply(&mut av, &|a| a.0.mem_util.is_some_and(|u| u <= m), &|a| a.0.mem_util.is_some_and(|u| u as f64 <= m as f64 + 100.0 * tol));
    }
    if o.sort {
        let nan_last = |v: f64, desc: bool| -> (bool, f64) { (!v.is_nan(), if v.is_nan() { 0.0 } else if desc { -v } else { v }) };
        av.sort_by(|a, b| {
            let key = |x: &(&Gpu, f64, f64, u32)| {
                (x.3, nan_last(x.1, true), nan_last(x.2, true), nan_last(x.0.gpu_util.map_or(f64::NAN, f64::from), false), nan_last(x.0.mem_util.map_or(f64::NAN, f64::from), false), -(x.0.idx as i64))
            };
            key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    let mut uuid_format = o.uuid_format;
    if av.iter().any(|a| a.0.mig.is_some()) {
        let non_mig = av.iter().filter(|a| a.0.mig.is_none()).count();
        if (non_mig >= o.min_count && o.min_count > 0) || av[0].0.mig.is_none() {
            av.retain(|a| a.0.mig.is_none());
        } else {
            av.retain(|a| a.0.mig.is_some());
            av.truncate(1); // at most one MIG device is visible
            uuid_format |= !o.force_index;
        }
    }
    av.truncate(o.max_count.unwrap_or(usize::MAX));
    av.into_iter().map(|a| if uuid_format { a.0.uuid.clone() } else { crate::collect::dev_label(a.0.id()) }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(human2bytes("8GiB").unwrap(), 8 << 30);
        assert_eq!(human2bytes("512 MiB").unwrap(), 512 << 20);
        assert_eq!(human2bytes("4G").unwrap(), 4 << 30);
        assert_eq!(human2bytes("1.5k").unwrap(), 1536);
        assert_eq!(human2bytes("100").unwrap(), 100);
        assert!(human2bytes("lots").is_err());
    }
}
