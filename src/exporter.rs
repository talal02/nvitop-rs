//! Prometheus exporter (port of `nvitop-exporter`): host, GPU and per-process gauges on `/metrics`, served with std only.
use crate::collect::{dev_label, Ctx, Frame};
use crate::host;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};

const MIB: f64 = (1u64 << 20) as f64;

/// Text-format builder: families keep their registration order, like a Prometheus client registry.
#[derive(Default)]
pub struct Registry {
    families: Vec<(String, String, Vec<String>)>, // (name, help, sample lines)
}

fn esc(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

fn num(v: f64) -> String {
    if v.is_nan() {
        "NaN".into()
    } else if v.is_infinite() {
        if v > 0.0 { "+Inf".into() } else { "-Inf".into() }
    } else if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{v:.1}")
    } else {
        format!("{v}")
    }
}

impl Registry {
    /// `name` already carries the unit suffix (`_MiB`, `_Percentage`, ...), as prometheus_client builds it.
    pub fn gauge(&mut self, name: &str, help: &str, labels: &[(&str, String)], v: f64) {
        let mut sorted: Vec<_> = labels.iter().collect(); // prometheus_client prints labels in name order
        sorted.sort_by_key(|l| l.0);
        let l = sorted.iter().map(|(k, v)| format!("{k}=\"{}\"", esc(v))).collect::<Vec<_>>().join(",");
        let line = if l.is_empty() { format!("{name} {}", num(v)) } else { format!("{name}{{{l}}} {}", num(v)) };
        match self.families.iter_mut().find(|f| f.0 == name) {
            Some(f) => f.2.push(line),
            None => self.families.push((name.to_string(), help.to_string(), vec![line])),
        }
    }

    pub fn render(&self) -> String {
        let mut s = String::new();
        for (name, help, lines) in &self.families {
            s.push_str(&format!("# HELP {name} {}\n# TYPE {name} gauge\n", help.replace('\\', "\\\\").replace('\n', "\\n")));
            for l in lines {
                s.push_str(l);
                s.push('\n');
            }
        }
        s
    }
}

pub struct Static {
    pub hostname: String,
    pub device_count: u32,
    pub driver: String,
    pub cuda: String,
}

fn f(v: Option<u32>) -> f64 {
    v.map_or(f64::NAN, f64::from)
}

/// Everything one scrape reports. `frame` must have been collected with `extras` (encoder, PCIe, extra clocks).
pub fn build(frame: &Frame, st: &Static) -> String {
    let mut r = Registry::default();
    let h = st.hostname.clone();
    let hl = || [("hostname", h.clone())];
    r.gauge(
        "nvitop_info",
        "NVITOP Prometheus Exporter.",
        &[("hostname", h.clone()), ("device_count", st.device_count.to_string()), ("driver_version", st.driver.clone()), ("cuda_driver_version", st.cuda.clone())],
        1.0,
    );
    let m = &frame.mem;
    for (name, help, v) in [
        ("host_uptime_Second", "Host uptime (s).", m.uptime as f64),
        ("host_cpu_percent_Percentage", "Host CPU percent (%).", frame.cpu),
        ("host_virtual_memory_total_MiB", "Host virtual memory total (MiB).", m.total as f64 / MIB),
        ("host_virtual_memory_used_MiB", "Host virtual memory used (MiB).", m.used as f64 / MIB),
        ("host_virtual_memory_free_MiB", "Host virtual memory free (MiB).", m.free as f64 / MIB),
        ("host_virtual_memory_percent_Percentage", "Host virtual memory percent (%).", m.pct),
        ("host_swap_memory_total_MiB", "Host swap total (MiB).", m.swap_total as f64 / MIB),
        ("host_swap_memory_used_MiB", "Host swap used (MiB).", m.swap_used as f64 / MIB),
        ("host_swap_memory_free_MiB", "Host swap free (MiB).", m.swap_free as f64 / MIB),
        ("host_swap_memory_percent_Percentage", "Host swap percent (%).", m.swap_pct),
        ("host_load_average_1m_Percentage", "Host load average for the last minute.", frame.load.0),
        ("host_load_average_5m_Percentage", "Host load average for the last 5 minutes.", frame.load.1),
        ("host_load_average_15m_Percentage", "Host load average for the last 15 minutes.", frame.load.2),
    ] {
        r.gauge(name, help, &hl(), v);
    }
    for n in host::net_io() {
        let l = [("hostname", h.clone()), ("interface", n.name.clone())];
        r.gauge("host_net_io_tx_data_MiB", "Host network I/O transmitted data (MiB).", &l, n.tx_bytes as f64 / MIB);
        r.gauge("host_net_io_rx_data_MiB", "Host network I/O received data (MiB).", &l, n.rx_bytes as f64 / MIB);
        r.gauge("host_net_io_tx_packets_Packet", "Host network I/O transmitted packets.", &l, n.tx_packets as f64);
        r.gauge("host_net_io_rx_packets_Packet", "Host network I/O received packets.", &l, n.rx_packets as f64);
    }
    for d in host::disk_io() {
        let l = [("hostname", h.clone()), ("partition", d.name.clone())];
        r.gauge("host_disk_io_read_data_MiB", "Host disk I/O read data (MiB).", &l, d.read_bytes as f64 / MIB);
        r.gauge("host_disk_io_write_data_MiB", "Host disk I/O write data (MiB).", &l, d.write_bytes as f64 / MIB);
    }
    for d in host::disk_usage() {
        let l = [("hostname", h.clone()), ("mountpoint", d.mount.clone())];
        r.gauge("host_disk_usage_total_MiB", "Host disk usage total (MiB).", &l, d.total as f64 / MIB);
        r.gauge("host_disk_usage_used_MiB", "Host disk usage used (MiB).", &l, d.used as f64 / MIB);
        r.gauge("host_disk_usage_free_MiB", "Host disk usage free (MiB).", &l, d.free as f64 / MIB);
        r.gauge("host_disk_usage_percent_Percentage", "Host disk usage percent (%).", &l, if d.used + d.free > 0 { 100.0 * d.used as f64 / (d.used + d.free) as f64 } else { 0.0 });
    }
    // like the Python exporter, MIG-enabled devices appear both themselves and through their MIG instances
    let leaf: Vec<_> = frame.gpus.iter().collect();
    for g in &leaf {
        let name = g.name.clone();
        let l = [("hostname", h.clone()), ("index", dev_label(g.id())), ("devicename", name), ("uuid", g.uuid.clone())];
        let mem_pct = match (g.mem_used, g.mem_total) {
            (Some(u), Some(t)) if t > 0 => 100.0 * u as f64 / t as f64,
            _ => f64::NAN,
        };
        let mib = |v: Option<u64>| v.map_or(f64::NAN, |v| v as f64 / MIB);
        let free = g.mem_total.zip(g.mem_used).map(|(t, u)| t.saturating_sub(u));
        for (name, help, v) in [
            ("gpu_utilization_Percentage", "GPU utilization (%).", f(g.gpu_util)),
            ("gpu_memory_utilization_Percentage", "GPU memory utilization (%).", f(g.mem_util)),
            ("gpu_encoder_utilization_Percentage", "GPU encoder utilization (%).", f(g.enc)),
            ("gpu_decoder_utilization_Percentage", "GPU decoder utilization (%).", f(g.dec)),
            ("gpu_memory_total_MiB", "GPU memory total (MiB).", mib(g.mem_total)),
            ("gpu_memory_used_MiB", "GPU memory used (MiB).", mib(g.mem_used)),
            ("gpu_memory_free_MiB", "GPU memory free (MiB).", mib(free)),
            ("gpu_memory_percent_Percentage", "GPU memory percent (%).", mem_pct),
            ("gpu_clock_sm_MHz", "GPU SM clock (MHz).", f(g.sm_clk)),
            ("gpu_clock_memory_MHz", "GPU memory clock (MHz).", f(g.mem_clk)),
            ("gpu_clock_graphics_MHz", "GPU graphics clock (MHz).", f(g.gfx_clk)),
            ("gpu_clock_video_MHz", "GPU video clock (MHz).", f(g.vid_clk)),
            ("gpu_power_usage_W", "GPU power usage (W).", g.power.map_or(f64::NAN, |p| p as f64 / 1000.0)),
            ("gpu_power_limit_W", "GPU power limit (W).", g.limit.map_or(f64::NAN, |p| p as f64 / 1000.0)),
            ("gpu_temperature_C", "GPU temperature (C).", f(g.temp)),
            ("gpu_fan_speed_Percentage", "GPU fan speed (%).", f(g.fan)),
            ("gpu_pcie_tx_throughput_MiBps", "GPU PCIe transmit throughput (MiB/s).", g.pcie_tx.map_or(f64::NAN, |v| v as f64 / 1024.0)),
            ("gpu_pcie_rx_throughput_MiBps", "GPU PCIe receive throughput (MiB/s).", g.pcie_rx.map_or(f64::NAN, |v| v as f64 / 1024.0)),
        ] {
            r.gauge(name, help, &l, v);
        }
        // NVLink, KiB/s -> MiB/s: total and mean over the links that report, then each link
        let tx: Vec<f64> = g.nvlink.iter().filter_map(|l| l.0).map(|v| v / 1024.0).collect();
        let rx: Vec<f64> = g.nvlink.iter().filter_map(|l| l.1).map(|v| v / 1024.0).collect();
        let total = |v: &[f64]| if v.is_empty() { f64::NAN } else { v.iter().sum() };
        let mean = |v: &[f64]| total(v) / v.len().max(1) as f64;
        r.gauge("gpu_nvlink_total_tx_throughput_MiBps", "GPU total NVLink transmit throughput (MiB/s).", &l, total(&tx));
        r.gauge("gpu_nvlink_total_rx_throughput_MiBps", "GPU total NVLink receive throughput (MiB/s).", &l, total(&rx));
        r.gauge("gpu_nvlink_mean_tx_throughput_MiBps", "GPU mean NVLink transmit throughput (MiB/s).", &l, mean(&tx));
        r.gauge("gpu_nvlink_mean_rx_throughput_MiBps", "GPU mean NVLink receive throughput (MiB/s).", &l, mean(&rx));
        for (k, link) in g.nvlink.iter().enumerate() {
            let mut l = l.to_vec();
            l.push(("link", k.to_string()));
            r.gauge("gpu_nvlink_tx_throughput_MiBps", "GPU NVLink transmit throughput (MiB/s).", &l, link.0.map_or(f64::NAN, |v| v / 1024.0));
            r.gauge("gpu_nvlink_rx_throughput_MiBps", "GPU NVLink receive throughput (MiB/s).", &l, link.1.map_or(f64::NAN, |v| v / 1024.0));
        }
    }
    for p in &frame.procs {
        let Some(g) = leaf.iter().find(|g| g.id() == p.dev) else { continue };
        let name = g.name.clone();
        let l = [
            ("hostname", h.clone()),
            ("index", dev_label(p.dev)),
            ("devicename", name),
            ("uuid", g.uuid.clone()),
            ("pid", p.pid.to_string()),
            ("username", p.user.clone()),
        ];
        let mut info = l.to_vec();
        info.push(("status", proc_status(p.pid, p.gone)));
        info.push(("command", p.command.clone()));
        r.gauge("process_info_info", "Process information.", &info, 1.0);
        for (name, help, v) in [
            ("process_running_time_Second", "Process running time (s).", p.secs.map_or(f64::NAN, |s| s as f64)),
            ("process_cpu_percent_Percentage", "Process CPU percent (%).", p.cpu),
            ("process_rss_memory_MiB", "Process memory resident set size (MiB).", p.rss as f64 / MIB),
            ("process_memory_percent_Percentage", "Process memory percent (%).", p.mem_pct),
            ("process_gpu_memory_MiB", "Process GPU memory (MiB).", p.mem.map_or(f64::NAN, |m| m as f64 / MIB)),
            ("process_gpu_sm_utilization_Percentage", "Process GPU SM utilization (%).", f(p.sm)),
            ("process_gpu_memory_utilization_Percentage", "Process GPU memory utilization (%).", f(p.mem_util)),
            ("process_gpu_encoder_utilization_Percentage", "Process GPU encoder utilization (%).", f(p.enc)),
            ("process_gpu_decoder_utilization_Percentage", "Process GPU decoder utilization (%).", f(p.dec)),
        ] {
            r.gauge(name, help, &l, v);
        }
    }
    r.render()
}

/// psutil's process status names; only Linux has more than "running".
fn proc_status(pid: u32, gone: bool) -> String {
    if gone {
        return "zombie".into();
    }
    #[cfg(target_os = "linux")]
    if let Some(c) = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| s.rsplit_once(')').and_then(|(_, r)| r.trim_start().chars().next())) {
        return match c {
            'R' => "running",
            'S' => "sleeping",
            'D' => "disk-sleep",
            'Z' => "zombie",
            'T' => "stopped",
            't' => "tracing-stop",
            'X' | 'x' => "dead",
            'I' => "idle",
            _ => "running",
        }
        .into();
    }
    let _ = pid;
    "running".into()
}

/// Local IP address used for outbound traffic (no packet is sent), else the host name.
pub fn default_hostname(ctx_host: &str) -> String {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("10.255.255.255:1").map(|_| s))
        .and_then(|s| s.local_addr())
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| ctx_host.to_string())
}

fn serve(mut s: TcpStream, body: &Mutex<String>) {
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let mut buf = [0u8; 2048];
    let n = s.read(&mut buf).unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req.split_whitespace().nth(1).unwrap_or("/");
    let (status, ctype, payload) = match path.split('?').next().unwrap_or("/") {
        "/metrics" | "/" => ("200 OK", "text/plain; version=0.0.4; charset=utf-8", body.lock().map(|b| b.clone()).unwrap_or_default()),
        _ => ("404 Not Found", "text/plain; charset=utf-8", "not found\n".to_string()),
    };
    let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len());
}

/// Bind and serve forever: `collect` is called every `interval` seconds and returns the metrics text.
pub fn run(bind: &str, port: u16, interval: f64, ctx: &Ctx, mut collect: impl FnMut() -> String) -> Result<(), String> {
    let listener = TcpListener::bind((bind, port)).map_err(|e| format!("cannot bind {bind}:{port}: {e}"))?;
    let body = Arc::new(Mutex::new(collect()));
    eprintln!("INFO: Start the exporter on {} at http://{bind}:{port}/metrics.", ctx.hostname);
    let shared = Arc::clone(&body);
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let b = Arc::clone(&shared);
            std::thread::spawn(move || serve(s, &b));
        }
    });
    loop {
        std::thread::sleep(std::time::Duration::from_secs_f64(interval));
        let text = collect();
        if let Ok(mut b) = body.lock() {
            *b = text;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_format() {
        let mut r = Registry::default();
        r.gauge("gpu_memory_used_MiB", "GPU memory used (MiB).", &[("hostname", "h\"1".into()), ("index", "0".into())], 445.5);
        r.gauge("gpu_memory_used_MiB", "GPU memory used (MiB).", &[("hostname", "h".into()), ("index", "1".into())], f64::NAN);
        r.gauge("host_uptime_Second", "Host uptime (s).", &[], 3.0);
        let t = r.render();
        assert_eq!(t.matches("# TYPE gpu_memory_used_MiB gauge").count(), 1);
        assert!(t.contains("gpu_memory_used_MiB{hostname=\"h\\\"1\",index=\"0\"} 445.5\n"));
        assert!(t.contains("index=\"1\"} NaN\n"));
        assert!(t.contains("host_uptime_Second 3.0\n"));
    }
}
