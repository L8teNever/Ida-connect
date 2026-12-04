//! Windows: Messwerte über sysinfo (statt /proc und /sys). Gleiches Format wie metrics.rs (siehe PROTOCOL.md).
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Instant;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, Networks, RefreshKind, System};

pub struct Sampler {
    sys: System,
    nets: Networks,
    last: Option<Instant>,
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn skip_iface(n: &str) -> bool {
    let l = n.to_lowercase();
    l.contains("loopback") || l.starts_with("vethernet") || l.contains("isatap") || l.contains("teredo")
}

impl Sampler {
    pub fn new() -> Sampler {
        let sys = System::new_with_specifics(RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing().with_cpu_usage()).with_memory(MemoryRefreshKind::everything()));
        let mut s = Sampler { sys, nets: Networks::new_with_refreshed_list(), last: Some(Instant::now()) };
        s.sys.refresh_cpu_usage();
        s
    }

    pub fn sample(&mut self) -> Value {
        let now = Instant::now();
        let dt = self.last.map(|l| now.duration_since(l).as_secs_f64()).unwrap_or(0.0);
        self.last = Some(now);
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.nets.refresh(true);
        let cores: Vec<f64> = self.sys.cpus().iter().map(|c| round1(c.cpu_usage() as f64)).collect();
        let cpu = round1(self.sys.global_cpu_usage() as f64);
        let mut net = Vec::new();
        for (name, d) in self.nets.iter() {
            if skip_iface(name) || dt <= 0.0 {
                continue;
            }
            net.push(json!([name, (d.received() as f64 / dt) as u64, (d.transmitted() as f64 / dt) as u64]));
        }
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let la = System::load_average(); // unter Windows nicht vorhanden (0)
        let _ = la;
        json!({
            "t": "m", "ts": secs, "cpu": cpu, "cores": cores,
            "mem": [self.sys.used_memory(), self.sys.total_memory()],
            "swap": [self.sys.used_swap(), self.sys.total_swap()],
            "load": [], "up": System::uptime(), "procs": 0,
            "undervolt": Value::Null, "temps": [], "fans": [], "disks": disks(), "net": net, "io": [],
            "gpus": crate::gpu::current(),
        })
    }
}

/// Belegte und gesamte Bytes je Laufwerk (Festplatten, keine Wechsel- oder Netzlaufwerke).
pub fn disks() -> Vec<Value> {
    let mut seen = HashMap::new();
    for d in Disks::new_with_refreshed_list().iter() {
        if d.is_removable() || d.total_space() == 0 {
            continue;
        }
        let m = d.mount_point().to_string_lossy().trim_end_matches('\\').to_string();
        seen.entry(m.clone()).or_insert_with(|| json!([m, d.total_space() - d.available_space(), d.total_space()]));
    }
    let mut v: Vec<(String, Value)> = seen.into_iter().collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.into_iter().map(|(_, x)| x).collect()
}

/// Temperaturen gibt es unter Windows ohne Treiber nicht – leer.
#[allow(dead_code)]
pub fn sensors(_sys: &str) -> (Vec<Value>, Vec<Value>) {
    (Vec::new(), Vec::new())
}

/// Feste Angaben zum Gerät (für hello/info).
pub fn info(mesh: Value) -> Value {
    let sys = System::new_with_specifics(RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing()).with_memory(MemoryRefreshKind::nothing().with_ram()));
    let cpu_model = sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    json!({
        "hostname": System::host_name().unwrap_or_default(), "os": crate::win::os_name(),
        "kernel": System::kernel_version().unwrap_or_default(),
        "arch": std::env::consts::ARCH, "cpu_model": cpu_model, "board": "", "cores": sys.cpus().len(),
        "mem_total": sys.total_memory(), "mode": "windows", "platform": "windows",
        "user": std::env::var("USERNAME").unwrap_or_default(), "home": std::env::var("USERPROFILE").unwrap_or_default().replace('\\', "/"),
        "mesh": mesh, "boot": now.saturating_sub(System::uptime()), "agent": env!("CARGO_PKG_VERSION"),
    })
}
