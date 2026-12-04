//! Windows: interaktive Shell (PowerShell) über ConPTY (portable-pty). Gleiche Schnittstelle wie pty.rs.
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::json;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedSender;

pub const MAX_SESSIONS: usize = 8;

struct Session {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
}

#[derive(Clone, Default)]
pub struct Ptys(Arc<Mutex<HashMap<String, Session>>>);

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { rows: rows.clamp(2, 500), cols: cols.clamp(10, 1000), pixel_width: 0, pixel_height: 0 }
}

impl Ptys {
    pub fn open(&self, sid: &str, cols: u16, rows: u16, out: UnboundedSender<String>) -> Result<(), String> {
        let mut map = self.0.lock().unwrap();
        if map.len() >= MAX_SESSIONS {
            return Err("zu viele offene Shells".into());
        }
        if map.contains_key(sid) {
            return Err("Shell gibt es schon".into());
        }
        let pair = native_pty_system().openpty(size(cols, rows)).map_err(|e| e.to_string())?;
        let mut cmd = CommandBuilder::new("powershell.exe");
        cmd.arg("-NoLogo");
        if let Ok(home) = std::env::var("USERPROFILE") {
            cmd.cwd(home);
        }
        let mut child = pair.slave.spawn_command(cmd).map_err(|e| format!("Shell startet nicht: {e}"))?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let killer = child.clone_killer();
        map.insert(sid.to_string(), Session { master: pair.master, writer, killer });
        drop(map);

        let sid2 = sid.to_string();
        let me = self.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out.send(json!({"t": "pty_out", "sid": sid2, "d": B64.encode(&buf[..n])}).to_string()).is_err() {
                            break;
                        }
                    }
                }
            }
            let code = child.wait().map(|s| s.exit_code() as i64).unwrap_or(-1);
            me.0.lock().unwrap().remove(&sid2);
            let _ = out.send(json!({"t": "pty_exit", "sid": sid2, "code": code}).to_string());
        });
        Ok(())
    }

    pub fn input(&self, sid: &str, d: &str) {
        let Ok(data) = B64.decode(d) else { return };
        if let Some(s) = self.0.lock().unwrap().get_mut(sid) {
            let _ = s.writer.write_all(&data);
            let _ = s.writer.flush();
        }
    }

    pub fn resize(&self, sid: &str, cols: u16, rows: u16) {
        if let Some(s) = self.0.lock().unwrap().get(sid) {
            let _ = s.master.resize(size(cols, rows));
        }
    }

    pub fn close(&self, sid: &str) {
        if let Some(mut s) = self.0.lock().unwrap().remove(sid) {
            let _ = s.killer.kill();
        }
    }

    pub fn close_all(&self) {
        let ids: Vec<String> = self.0.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.close(&id);
        }
    }
}
