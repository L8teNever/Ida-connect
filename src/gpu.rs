//! GPU-Auslastung für die Messwerte („gpus“, siehe PROTOCOL.md): je Grafikkarte
//! `[Name, Auslastung %, VRAM belegt (Bytes), VRAM gesamt (Bytes), Temperatur °C]`, Unbekanntes ist `null`.
//!
//! * NVIDIA (Linux und Windows): `nvidia-smi`. Fehlt es, wird nur alle 10 Minuten neu gesucht.
//! * AMD unter Linux: `/sys/class/drm/card*/device` (gpu_busy_percent, mem_info_vram_*, hwmon).
//! * Windows (jede GPU): Leistungsindikatoren „GPU Engine“ und „GPU Adapter Memory“ wie im Task-Manager,
//!   Namen und VRAM-Größe aus der Registry (`HKLM\SOFTWARE\Microsoft\DirectX`).
//!
//! Abgefragt wird in einem eigenen Thread alle paar Sekunden: `nvidia-smi` oder PowerShell dürfen die Messwerte
//! (und damit die Verbindung) nie aufhalten. `current()` liefert nur den letzten Stand.
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(5);
const SMI_RETRY: Duration = Duration::from_secs(600);

static LAST: OnceLock<Mutex<Vec<Value>>> = OnceLock::new();

/// Letzter Stand aller GPUs (leer, wenn keine gefunden). Startet beim ersten Aufruf den Abfrage-Thread.
pub fn current() -> Vec<Value> {
    let m = LAST.get_or_init(|| {
        let _ = std::thread::Builder::new().name("gpu".into()).spawn(worker);
        Mutex::new(Vec::new())
    });
    m.lock().map(|v| v.clone()).unwrap_or_default()
}

fn worker() {
    let mut s = State::default();
    loop {
        let v = s.sample();
        if let Some(m) = LAST.get()
            && let Ok(mut g) = m.lock() {
                *g = v;
            }
        std::thread::sleep(EVERY);
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[derive(Clone, Debug, PartialEq)]
struct Smi {
    name: String,
    util: Option<f64>,
    used: Option<u64>,
    total: Option<u64>,
    temp: Option<f64>,
}

impl Smi {
    fn to_json(&self) -> Value {
        json!([self.name, self.util.map(round1), self.used, self.total, self.temp])
    }
}

/// Ausgabe von `nvidia-smi --query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu
/// --format=csv,noheader,nounits` (MiB; „[N/A]“ / „[Not Supported]“ = unbekannt).
fn parse_smi(out: &str) -> Vec<Smi> {
    out.lines()
        .filter_map(|l| {
            let mut v: Vec<&str> = l.rsplitn(5, ',').map(str::trim).collect();
            if v.len() != 5 {
                return None;
            }
            v.reverse();
            let f = |s: &str| s.parse::<f64>().ok();
            let mib = |s: &str| s.parse::<u64>().ok().map(|x| x * 1024 * 1024);
            Some(Smi { name: v[0].to_string(), util: f(v[1]), used: mib(v[2]), total: mib(v[3]), temp: f(v[4]) })
        })
        .filter(|s| !s.name.is_empty())
        .collect()
}

/// Befehl ausführen, Ausgabe nur bei Exit 0; hängt er länger als `secs`, wird er beendet.
fn run(mut c: Command, secs: u64) -> Result<String, std::io::Error> {
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(crate::win::CREATE_NO_WINDOW);
    }
    let mut ch = c.spawn()?;
    let mut out = ch.stdout.take();
    // Ausgabe parallel lesen, damit ein voller Puffer den Prozess nicht festhält
    let rd = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            let _ = std::io::Read::read_to_string(o, &mut s);
        }
        s
    });
    let start = Instant::now();
    let st = loop {
        if let Some(st) = ch.try_wait()? {
            break st;
        }
        if start.elapsed() > Duration::from_secs(secs) {
            let _ = ch.kill();
            let _ = ch.wait();
            return Err(std::io::Error::other("Zeitüberschreitung"));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let s = rd.join().unwrap_or_default();
    if st.success() { Ok(s) } else { Err(std::io::Error::other("Fehler")) }
}

#[derive(Default)]
struct State {
    smi_missing: Option<Instant>,
    #[cfg(windows)]
    pdh: Option<pdh::Pdh>,
    #[cfg(windows)]
    pdh_tried: bool,
}

impl State {
    fn nvidia(&mut self) -> Vec<Smi> {
        if self.smi_missing.is_some_and(|t| t.elapsed() < SMI_RETRY) {
            return Vec::new();
        }
        let mut c = Command::new("nvidia-smi");
        c.args(["--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu", "--format=csv,noheader,nounits"]);
        match run(c, 4) {
            Ok(out) => {
                self.smi_missing = None;
                parse_smi(&out)
            }
            Err(_) => {
                self.smi_missing = Some(Instant::now());
                Vec::new()
            }
        }
    }

    #[cfg(unix)]
    fn sample(&mut self) -> Vec<Value> {
        let mut out: Vec<Value> = self.nvidia().iter().map(Smi::to_json).collect();
        out.extend(amd(&crate::host::get().sys_dir));
        out
    }

    #[cfg(windows)]
    fn sample(&mut self) -> Vec<Value> {
        if !self.pdh_tried {
            self.pdh_tried = true;
            self.pdh = pdh::Pdh::open();
        }
        let smi = self.nvidia();
        let mut out = Vec::new();
        if let Some(p) = self.pdh.as_mut() {
            for a in p.sample() {
                // NVIDIA: VRAM und Temperatur genauer aus nvidia-smi (gleicher Name wie in der Registry)
                let s = smi.iter().find(|s| s.name.eq_ignore_ascii_case(&a.name));
                out.push(json!([
                    a.name,
                    round1(a.util),
                    s.and_then(|s| s.used).or(a.used),
                    s.and_then(|s| s.total).or(a.total),
                    s.and_then(|s| s.temp)
                ]));
            }
        }
        if out.is_empty() {
            out = smi.iter().map(Smi::to_json).collect();
        }
        out
    }
}

/// AMD (amdgpu) unter Linux – andere Treiber liefern hier keine Auslastung.
#[cfg(unix)]
fn amd(sys_dir: &str) -> Vec<Value> {
    let read = |p: &std::path::Path| std::fs::read_to_string(p).ok().map(|s| s.trim().to_string());
    let Ok(rd) = std::fs::read_dir(format!("{sys_dir}/class/drm")) else { return Vec::new() };
    let mut cards: Vec<String> =
        rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("card") && !n.contains('-')).collect();
    cards.sort();
    let mut out = Vec::new();
    for c in cards {
        let dev = std::path::Path::new(sys_dir).join("class/drm").join(&c).join("device");
        let Some(util) = read(&dev.join("gpu_busy_percent")).and_then(|s| s.parse::<f64>().ok()) else { continue };
        let num = |f: &str| read(&dev.join(f)).and_then(|s| s.parse::<u64>().ok());
        let temp = std::fs::read_dir(dev.join("hwmon"))
            .ok()
            .and_then(|mut r| r.find_map(|e| e.ok().and_then(|e| read(&e.path().join("temp1_input")))))
            .and_then(|s| s.parse::<f64>().ok())
            .map(|t| round1(t / 1000.0));
        let name = read(&dev.join("product_name")).filter(|s| !s.is_empty()).unwrap_or_else(|| "AMD Radeon".into());
        out.push(json!([name, round1(util), num("mem_info_vram_used"), num("mem_info_vram_total"), temp]));
    }
    out
}

/// LUID aus einem Instanznamen der Leistungsindikatoren („…luid_0x00000000_0x0000D1A5_…“) und der Engine-Typ.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_instance(name: &str) -> Option<(u64, String)> {
    let i = name.find("luid_0x")? + 7;
    let rest = &name[i..];
    let (hi, rest) = rest.split_once("_0x")?;
    let lo: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    let luid = (u64::from_str_radix(hi, 16).ok()? << 32) | u64::from_str_radix(&lo, 16).ok()?;
    let eng = name.split_once("engtype_").map(|(_, e)| e.to_string()).unwrap_or_default();
    Some((luid, eng))
}

#[cfg(windows)]
mod pdh {
    use super::{parse_instance, run};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::Performance::*;

    pub struct Adapter {
        pub name: String,
        pub util: f64,
        pub used: Option<u64>,
        pub total: Option<u64>,
    }

    pub struct Pdh {
        query: PDH_HQUERY,
        eng: PDH_HCOUNTER,
        mem: Option<PDH_HCOUNTER>,
        names: HashMap<u64, (String, Option<u64>)>,
        names_at: Option<Instant>,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl Drop for Pdh {
        fn drop(&mut self) {
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    /// Werte eines Zählers mit Platzhalter-Instanz: (Instanzname, Wert)
    unsafe fn values(c: PDH_HCOUNTER, large: bool) -> Vec<(String, f64)> {
        let fmt = if large { PDH_FMT_LARGE } else { PDH_FMT_DOUBLE };
        let (mut size, mut count) = (0u32, 0u32);
        let st = unsafe { PdhGetFormattedCounterArrayW(c, fmt, &mut size, &mut count, std::ptr::null_mut()) };
        if st as u32 != PDH_MORE_DATA as u32 || size == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        if unsafe { PdhGetFormattedCounterArrayW(c, fmt, &mut size, &mut count, items) } != 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let it = unsafe { &*items.add(i) };
            if it.FmtValue.CStatus > 1 {
                continue; // nur PDH_CSTATUS_VALID_DATA / NEW_DATA
            }
            let mut n = 0;
            while unsafe { *it.szName.add(n) } != 0 {
                n += 1;
            }
            let name = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(it.szName, n) });
            let v = unsafe { if large { it.FmtValue.Anonymous.largeValue as f64 } else { it.FmtValue.Anonymous.doubleValue } };
            out.push((name, v));
        }
        out
    }

    /// Namen und VRAM-Größe je LUID aus der Registry (DirectX-Adapterliste, ab Windows 10).
    fn adapter_names() -> HashMap<u64, (String, Option<u64>)> {
        let ps = "Get-ChildItem 'HKLM:\\SOFTWARE\\Microsoft\\DirectX' -ErrorAction SilentlyContinue | ForEach-Object { \
                  $p = Get-ItemProperty $_.PSPath; if ($p.AdapterLuid -ne $null -and $p.Description) { \
                  '{0}|{1}|{2}' -f $p.AdapterLuid, $p.DedicatedVideoMemory, $p.Description } }";
        let mut c = std::process::Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-Command", ps]);
        let mut m = HashMap::new();
        for l in run(c, 20).unwrap_or_default().lines() {
            let mut p = l.trim().splitn(3, '|');
            let (Some(luid), Some(mem), Some(name)) = (p.next(), p.next(), p.next()) else { continue };
            let Ok(luid) = luid.parse::<i64>() else { continue };
            m.insert(luid as u64, (name.trim().to_string(), mem.parse::<u64>().ok().filter(|&x| x > 0)));
        }
        m
    }

    impl Pdh {
        pub fn open() -> Option<Pdh> {
            unsafe {
                let mut q: PDH_HQUERY = std::mem::zeroed();
                if PdhOpenQueryW(std::ptr::null(), 0, &mut q) != 0 {
                    return None;
                }
                let mut eng: PDH_HCOUNTER = std::mem::zeroed();
                if PdhAddEnglishCounterW(q, wide("\\GPU Engine(*)\\Utilization Percentage").as_ptr(), 0, &mut eng) != 0 {
                    PdhCloseQuery(q);
                    return None; // Windows ohne GPU-Indikatoren (vor 10 1709 oder ohne WDDM-2-Treiber)
                }
                let mut mem: PDH_HCOUNTER = std::mem::zeroed();
                let mem = (PdhAddEnglishCounterW(q, wide("\\GPU Adapter Memory(*)\\Dedicated Usage").as_ptr(), 0, &mut mem) == 0).then_some(mem);
                PdhCollectQueryData(q); // Ausgangswert für die Raten
                Some(Pdh { query: q, eng, mem, names: HashMap::new(), names_at: None })
            }
        }

        pub fn sample(&mut self) -> Vec<Adapter> {
            // Namen beim Start holen, danach alle 10 min (neue GPU, eGPU, Treiberwechsel ändern die LUID)
            if self.names_at.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) {
                self.names = adapter_names();
                self.names_at = Some(Instant::now());
            }
            if unsafe { PdhCollectQueryData(self.query) } != 0 {
                return Vec::new();
            }
            // Wie der Task-Manager: je Adapter und Engine-Typ (3D, Copy, VideoDecode …) über alle Prozesse summieren,
            // die Auslastung des Adapters ist der höchste Engine-Typ.
            let mut per: HashMap<(u64, String), f64> = HashMap::new();
            for (n, v) in unsafe { values(self.eng, false) } {
                if let Some(k) = parse_instance(&n) {
                    *per.entry(k).or_default() += v;
                }
            }
            let mut util: HashMap<u64, f64> = HashMap::new();
            for ((luid, _), v) in per {
                let e = util.entry(luid).or_default();
                *e = e.max(v.min(100.0));
            }
            let mut used: HashMap<u64, u64> = HashMap::new();
            if let Some(c) = self.mem {
                for (n, v) in unsafe { values(c, true) } {
                    if let Some((luid, _)) = parse_instance(&n) {
                        *used.entry(luid).or_default() += v.max(0.0) as u64;
                    }
                }
            }
            let mut luids: Vec<u64> = util.keys().chain(used.keys()).copied().collect();
            luids.sort();
            luids.dedup();
            let mut out = Vec::new();
            let mut unknown = 0;
            for l in luids {
                let (name, total) = match self.names.get(&l) {
                    Some((n, _)) if n.contains("Basic Render") || n.contains("Basic Display") => continue,
                    Some((n, t)) => (n.clone(), *t),
                    // ohne Registry-Eintrag nur echte Karten (mit belegtem VRAM), nicht virtuelle Adapter
                    None if used.get(&l).copied().unwrap_or(0) == 0 => continue,
                    None => {
                        unknown += 1;
                        (format!("GPU {unknown}"), None)
                    }
                };
                out.push(Adapter { name, util: util.get(&l).copied().unwrap_or(0.0), used: used.get(&l).copied(), total });
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smi_lines() {
        let v = parse_smi("NVIDIA GeForce RTX 3070, 12, 1024, 8192, 45\nTesla, Inc. X, [N/A], 10, 20, [Not Supported]\n\n");
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], Smi { name: "NVIDIA GeForce RTX 3070".into(), util: Some(12.0), used: Some(1024 << 20), total: Some(8192 << 20), temp: Some(45.0) });
        assert_eq!(v[1].name, "Tesla, Inc. X"); // Komma im Namen
        assert_eq!((v[1].util, v[1].temp), (None, None));
        assert_eq!(v[0].to_json(), json!(["NVIDIA GeForce RTX 3070", 12.0, 1024u64 << 20, 8192u64 << 20, 45.0]));
    }

    #[test]
    fn instance_names() {
        assert_eq!(
            parse_instance("pid_1234_luid_0x00000001_0x0000D1A5_phys_0_eng_3_engtype_VideoDecode"),
            Some(((1u64 << 32) | 0xD1A5, "VideoDecode".into()))
        );
        assert_eq!(parse_instance("luid_0x00000000_0x0000C3F2_phys_0"), Some((0xC3F2, String::new())));
        assert_eq!(parse_instance("_Total"), None);
    }

    #[cfg(unix)]
    #[test]
    fn amd_sysfs() {
        let d = std::env::temp_dir().join(format!("ida-gpu-{}", std::process::id()));
        let dev = d.join("class/drm/card1/device");
        std::fs::create_dir_all(dev.join("hwmon/hwmon3")).unwrap();
        std::fs::create_dir_all(d.join("class/drm/card1-DP-1")).unwrap();
        std::fs::create_dir_all(d.join("class/drm/card0/device")).unwrap(); // ohne gpu_busy_percent (z. B. Intel, Pi)
        std::fs::write(dev.join("gpu_busy_percent"), "37\n").unwrap();
        std::fs::write(dev.join("mem_info_vram_used"), "1000\n").unwrap();
        std::fs::write(dev.join("mem_info_vram_total"), "8000\n").unwrap();
        std::fs::write(dev.join("hwmon/hwmon3/temp1_input"), "51000\n").unwrap();
        let v = amd(d.to_str().unwrap());
        std::fs::remove_dir_all(&d).ok();
        assert_eq!(v, vec![json!(["AMD Radeon", 37.0, 1000, 8000, 51.0])]);
    }
}
