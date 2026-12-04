//! Windows: was dort anders ist als unter Linux.
//! * Das Programm liegt mit Config und Log in `%LOCALAPPDATA%\Programs\ida-connect` und läuft als **der Benutzer**
//!   (Aufgabe „ida-connect“ in der Aufgabenplanung, ab Systemstart, ohne Fenster) – Befehle der KI laufen so mit dessen
//!   git, node, PATH usw., nicht als SYSTEM.
//! * `ida-connect service` ist ein kleiner Wächter: startet `ida-connect run`, startet es nach Absturz oder Update neu und
//!   holt nach einem Update, das dreimal gleich wieder abstürzt, die alte Version zurück.
//! * Befehle (`exec`) laufen in Windows PowerShell 5.1 (gibt es auf jedem Windows).
use serde_json::{Value, json};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Exit-Code von `run`, wenn es neu gestartet werden will (Update, neue Kopplung) – kein Absturz
pub const RESTART_CODE: i32 = 75;
pub const ASSET: &str = "ida-connect-windows-x86_64.exe";
const OUT_MAX: usize = 256 * 1024;

/// Ordner des Programms (dort liegen auch config.json, das Log und die alte Version nach einem Update).
pub fn install_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Pfad in Windows-Form. Erlaubt: `C:\x`, `C:/x`, `/C:/x` (Schreibweise des Datei-Browsers von Health), `\\server\share`.
pub fn path(p: &str) -> Option<PathBuf> {
    let p = p.trim();
    if p.starts_with("\\\\") || p.starts_with("//") {
        return Some(PathBuf::from(p.replace('/', "\\")));
    }
    let q = p.strip_prefix('/').unwrap_or(p);
    let b = q.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let rest = q[2..].trim_start_matches(['/', '\\']);
        return Some(PathBuf::from(format!("{}:\\{}", (b[0] as char).to_ascii_uppercase(), rest.replace('/', "\\"))));
    }
    None
}

/// Laufwerke (für `fs_list /`): [[„C:“, „d“, 0, 0, „“], …]
pub fn drives() -> Vec<Value> {
    (b'A'..=b'Z')
        .filter(|l| Path::new(&format!("{}:\\", *l as char)).exists())
        .map(|l| json!([format!("{}:", l as char), "d", 0, 0, ""]))
        .collect()
}

fn cut(b: &[u8]) -> String {
    let s = String::from_utf8_lossy(&b[..b.len().min(OUT_MAX)]).to_string();
    if b.len() > OUT_MAX { s + "\n… (gekürzt)" } else { s }
}

/// PowerShell-Skript um einen Befehl: UTF-8-Ausgabe, kein Fortschrittsbalken, Exit-Code wie bei sh
/// (letztes Programm, sonst 1 bei Fehler).
pub fn ps_script(cmd: &str) -> String {
    format!(
        "$ProgressPreference='SilentlyContinue'\r\n\
         [Console]::OutputEncoding=[System.Text.Encoding]::UTF8\r\n\
         $OutputEncoding=[System.Text.Encoding]::UTF8\r\n\
         $global:LASTEXITCODE=0\r\n\
         & {{\r\n{cmd}\r\n}}\r\n\
         if ($global:LASTEXITCODE) {{ exit $global:LASTEXITCODE }} elseif (-not $?) {{ exit 1 }} else {{ exit 0 }}\r\n"
    )
}

/// Befehl in PowerShell mit Zeitlimit (wie `sh -c` unter Linux). Das Skript kommt als Datei (BOM, damit Umlaute stimmen),
/// nicht in der Befehlszeile – so gibt es keine Probleme mit Anführungszeichen und Länge.
pub async fn exec(cmd: &str, timeout: u64) -> Result<Value, String> {
    use tokio::io::AsyncReadExt;
    let file = std::env::temp_dir().join(format!("ida-connect-{}.ps1", crate::config::random_hex(8)));
    let mut body = vec![0xEF, 0xBB, 0xBF];
    body.extend_from_slice(ps_script(cmd).as_bytes());
    std::fs::write(&file, body).map_err(|e| format!("Skript nicht schreibbar: {e}"))?;
    struct Rm(PathBuf);
    impl Drop for Rm {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _rm = Rm(file.clone());
    let mut c = tokio::process::Command::new("powershell.exe");
    c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(&file);
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    c.creation_flags(CREATE_NO_WINDOW);
    if let Ok(home) = std::env::var("USERPROFILE") {
        c.current_dir(home);
    }
    let mut child = c.spawn().map_err(|e| format!("Start fehlgeschlagen: {e}"))?;
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let read_out = async move {
        let mut b = Vec::new();
        let _ = (&mut so).take(OUT_MAX as u64 + 1).read_to_end(&mut b).await;
        let _ = tokio::io::copy(&mut so, &mut tokio::io::sink()).await;
        b
    };
    let read_err = async move {
        let mut b = Vec::new();
        let _ = (&mut se).take(OUT_MAX as u64 + 1).read_to_end(&mut b).await;
        let _ = tokio::io::copy(&mut se, &mut tokio::io::sink()).await;
        b
    };
    let pid = child.id();
    let run = async { tokio::join!(read_out, read_err, child.wait()) };
    match tokio::time::timeout(Duration::from_secs(timeout), run).await {
        Ok((o, e, st)) => Ok(json!({"code": st.ok().and_then(|s| s.code()).unwrap_or(-1), "stdout": cut(&o), "stderr": cut(&e), "timeout": false})),
        Err(_) => {
            if let Some(p) = pid {
                kill_tree(p);
            }
            Ok(json!({"code": -1, "stdout": "", "stderr": format!("Abbruch nach {timeout} s"), "timeout": true}))
        }
    }
}

/// Prozess samt Kindern beenden.
pub fn kill_tree(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

// ---------------- Updates ----------------

/// curl.exe (seit Windows 10 1803 dabei) direkt, ohne Shell: (Exit-Code, stdout, stderr)
async fn curl(args: &[&str], secs: u64) -> Result<(i32, String, String), String> {
    let mut c = tokio::process::Command::new("curl.exe");
    c.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true).creation_flags(CREATE_NO_WINDOW);
    let o = tokio::time::timeout(Duration::from_secs(secs), c.output())
        .await
        .map_err(|_| format!("Zeitüberschreitung nach {secs} s"))?
        .map_err(|e| format!("curl.exe fehlt? {e}"))?;
    Ok((o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).trim().to_string()))
}

/// Version über Health (`hdr` = Datei mit den Anmelde-Köpfen, für curl -H @datei).
pub async fn health_release(base: &str, hdr: &str) -> Result<String, String> {
    let h = format!("@{hdr}");
    let url = format!("{base}/api/v1/agent/release");
    let (code, out, err) = curl(&["-fsS", "--connect-timeout", "5", "--max-time", "25", "-H", &h, &url], 35).await?;
    if code != 0 {
        return Err(err);
    }
    let v: Value = serde_json::from_str(&out).map_err(|_| "unerwartete Antwort".to_string())?;
    let ver = v["version"].as_str().unwrap_or("");
    crate::update::parse_version(ver).map(|(a, b, c)| format!("{a}.{b}.{c}")).ok_or_else(|| format!("unerwartete Version {ver}"))
}

/// Neueste Version auf GitHub (Weiterleitung von …/releases/latest).
pub async fn github_latest(url: &str) -> Result<String, String> {
    let (_, loc, _) = curl(&["-s", "-o", "NUL", "--max-time", "20", "-w", "%{redirect_url}", url], 30).await?;
    if loc.is_empty() {
        return Err("GitHub nicht erreichbar (oder noch kein Release)".into());
    }
    if loc.trim_end_matches('/').ends_with("/releases") {
        return Err("auf GitHub gibt es noch kein Release".into());
    }
    crate::update::tag_from_url(&loc).ok_or_else(|| format!("unerwartete Antwort von GitHub: {loc}"))
}

/// Neue Version laden (über Health, sonst GitHub) und gegen die laufende tauschen. Neu gestartet wird über
/// `request_restart` – der Wächter (`service`) startet dann die neue Datei.
pub async fn install() -> Result<Value, String> {
    let dir = install_dir();
    let new = dir.join("ida-connect.new.exe");
    let _ = std::fs::remove_file(&new);
    let target = new.to_string_lossy().to_string();
    let mut why = String::new();
    let mut ok = false;
    if let Some((bases, hdr)) = crate::update::via_health() {
        let h = format!("@{hdr}");
        for b in &bases {
            let url = format!("{b}/api/v1/agent/download/windows-x86_64");
            match curl(&["-fsS", "--connect-timeout", "5", "--max-time", "300", "-H", &h, "-o", &target, &url], 320).await {
                Ok((0, _, _)) => {
                    ok = true;
                    break;
                }
                Ok((_, _, e)) | Err(e) => why = e,
            }
        }
    }
    if !ok {
        let url = std::env::var("IDA_CONNECT_DOWNLOAD")
            .unwrap_or_else(|_| format!("https://github.com/{}/releases/latest/download/{ASSET}", crate::update::REPO));
        match curl(&["-fsSL", "--max-time", "300", "-o", &target, &url], 320).await? {
            (0, _, _) => {}
            (_, _, e) => return Err(format!("Download fehlgeschlagen: {e} {why}").trim().to_string()),
        }
    }
    swap_in(&dir, &new)?;
    request_restart();
    Ok(json!({"started": true, "output": "neue Version geladen – ida-connect startet neu"}))
}

/// Neue Datei prüfen (Windows-Programm, nicht winzig) und einsetzen. Die laufende Datei darf umbenannt werden,
/// sie bleibt als ida-connect.old.exe für den Rückweg liegen.
pub fn swap_in(dir: &Path, new: &Path) -> Result<(), String> {
    let data = std::fs::read(new).map_err(|e| format!("Download fehlt: {e}"))?;
    if data.len() < 200_000 || !data.starts_with(b"MZ") {
        let _ = std::fs::remove_file(new);
        return Err("Download ist kein Windows-Programm".into());
    }
    let exe = dir.join("ida-connect.exe");
    let old = dir.join("ida-connect.old.exe");
    set_aside(&old);
    std::fs::rename(&exe, &old).map_err(|e| format!("Alte Version lässt sich nicht verschieben: {e}"))?;
    if let Err(e) = std::fs::rename(new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(format!("Neue Version lässt sich nicht einsetzen: {e}"));
    }
    Ok(())
}

/// Datei aus dem Weg räumen. Läuft sie noch (der Wächter läuft nach einem Update aus ida-connect.old.exe weiter), lässt sie
/// sich nicht löschen, wohl aber umbenennen – dann als ida-connect.trash-<zufall>.exe, die räumt der nächste Start weg.
fn set_aside(p: &Path) {
    if !p.exists() || std::fs::remove_file(p).is_ok() {
        return;
    }
    let trash = p.with_file_name(format!("ida-connect.trash-{}.exe", crate::config::random_hex(4)));
    let _ = std::fs::rename(p, trash);
}

/// Reste alter Updates löschen (geht nur für Dateien, die nicht mehr laufen).
fn clean_trash(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with("ida-connect.trash-") && n.ends_with(".exe") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn restart_marker() -> PathBuf {
    crate::config::path().with_file_name("restart")
}

/// Laufenden Agenten bitten, neu zu starten (er sieht alle paar Sekunden nach).
pub fn request_restart() {
    let _ = std::fs::write(restart_marker(), b"1");
}

/// Beim Start: alte Neustart-Wünsche gelten nicht mehr (sonst startet der frische Agent gleich wieder neu).
pub fn clear_restart() {
    let _ = std::fs::remove_file(restart_marker());
}

/// Im Agenten: wartet, bis jemand einen Neustart will (Update, `ida-connect pair` im Terminal).
pub async fn restart_requested() {
    let m = restart_marker();
    loop {
        if m.exists() {
            let _ = std::fs::remove_file(&m);
            return;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

// ---------------- Wächter ----------------

/// Prozess in einen Job, der alle Kinder mitbeendet, wenn der Wächter endet (Aufgabe gestoppt, Deinstallation) –
/// sonst liefen `run`, Shells und Befehle verwaist weiter.
fn kill_children_with_me() {
    use windows_sys::Win32::System::JobObjects::*;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        AssignProcessToJobObject(job, GetCurrentProcess());
        // Handle bewusst offen lassen: es schließt sich mit dem Prozess, dann endet alles darin
    }
}

fn log_file() -> Option<std::fs::File> {
    let p = install_dir().join("ida-connect.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 5 * 1024 * 1024) {
        let _ = std::fs::rename(&p, install_dir().join("ida-connect.log.1"));
    }
    std::fs::OpenOptions::new().create(true).append(true).open(p).ok()
}

fn log(msg: &str) {
    use std::io::Write;
    if let Some(mut f) = log_file() {
        let _ = writeln!(f, "ida-connect service: {msg}");
    }
}

/// `ida-connect service`: läuft in der Aufgabe „ida-connect“ und hält `ida-connect run` am Leben.
pub fn service() -> ! {
    kill_children_with_me();
    let dir = install_dir();
    let exe = dir.join("ida-connect.exe");
    let old = dir.join("ida-connect.old.exe");
    clean_trash(&dir);
    let mut quick = 0u32;
    loop {
        let started = Instant::now();
        let mut c = std::process::Command::new(&exe);
        c.arg("run").creation_flags(CREATE_NO_WINDOW).stdin(std::process::Stdio::null());
        if let (Some(o), Some(e)) = (log_file(), log_file()) {
            c.stdout(o).stderr(e);
        }
        let code = match c.status() {
            Ok(s) => s.code().unwrap_or(-1),
            Err(e) => {
                log(&format!("Start fehlgeschlagen: {e}"));
                -1
            }
        };
        if code == RESTART_CODE {
            log("Neustart (Update oder neue Einstellungen)");
            quick = 0;
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        quick = if started.elapsed() < Duration::from_secs(30) { quick + 1 } else { 0 };
        log(&format!("beendet mit Code {code}"));
        if quick >= 3 && old.exists() {
            // neue Version startet nicht: alte zurück
            set_aside(&dir.join("ida-connect.bad.exe"));
            if std::fs::rename(&exe, dir.join("ida-connect.bad.exe")).is_ok() && std::fs::rename(&old, &exe).is_ok() {
                log("neue Version stürzt ab – alte Version wiederhergestellt");
            }
            quick = 0;
        }
        std::thread::sleep(Duration::from_secs((2 + 5 * quick as u64).min(60)));
    }
}

/// Feste Angaben zum Gerät (für hello/info).
pub fn os_name() -> String {
    sysinfo::System::long_os_version().unwrap_or_else(|| "Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(path("C:/Users/x"), Some(PathBuf::from("C:\\Users\\x")));
        assert_eq!(path("/c:/Users"), Some(PathBuf::from("C:\\Users")));
        assert_eq!(path("/C:"), Some(PathBuf::from("C:\\")));
        assert_eq!(path("D:\\a\\b"), Some(PathBuf::from("D:\\a\\b")));
        assert_eq!(path("relativ"), None);
        assert_eq!(path("/"), None);
    }

    #[tokio::test]
    async fn exec_powershell() {
        let r = exec("Write-Output 'hallo ä'; [Console]::Error.WriteLine('fehler')", 60).await.unwrap();
        assert_eq!(r["code"], 0);
        assert_eq!(r["stdout"].as_str().unwrap().trim(), "hallo ä");
        assert!(r["stderr"].as_str().unwrap().contains("fehler"));
        assert_eq!(exec("exit 3", 60).await.unwrap()["code"], 3);
        assert_eq!(exec("cmd /c exit 5", 60).await.unwrap()["code"], 5);
        assert_eq!(exec("throw 'kaputt'", 60).await.unwrap()["code"], 1);
        assert_eq!(exec("Start-Sleep 30", 2).await.unwrap()["timeout"], true);
    }

    #[test]
    fn swap_keeps_old_and_rejects_junk() {
        let d = std::env::temp_dir().join(format!("idac-swap-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("ida-connect.exe"), b"MZalt").unwrap();
        std::fs::write(d.join("ida-connect.old.exe"), b"MZganzalt").unwrap();
        std::fs::write(d.join("neu.exe"), b"kaputt").unwrap();
        assert!(swap_in(&d, &d.join("neu.exe")).is_err());
        let mut big = b"MZ".to_vec();
        big.resize(300_000, 0);
        std::fs::write(d.join("neu.exe"), &big).unwrap();
        swap_in(&d, &d.join("neu.exe")).unwrap();
        assert_eq!(std::fs::read(d.join("ida-connect.old.exe")).unwrap(), b"MZalt");
        assert_eq!(std::fs::read(d.join("ida-connect.exe")).unwrap().len(), 300_000);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
