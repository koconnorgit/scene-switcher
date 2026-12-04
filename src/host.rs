//! Native messaging host. Firefox starts this process when the extension
//! connects; it relays requests from a Unix socket to the extension and back.
//! stdout carries only native-messaging frames, so nothing here may print to it.

use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>;

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("scene-switcher")
}

pub fn run() -> Result<()> {
    let dir = runtime_dir();
    std::fs::create_dir_all(&dir)?;
    // Named after the Firefox process so the name survives extension reloads.
    let sock = dir.join(format!("firefox-{}.sock", std::os::unix::process::parent_id()));
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;

    let pending: Pending = Arc::default();
    let next_id = Arc::new(AtomicU64::new(1));

    {
        let pending = pending.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (pending, next_id) = (pending.clone(), next_id.clone());
                std::thread::spawn(move || {
                    let _ = serve_client(stream, pending, next_id);
                });
            }
        });
    }

    // Replies from the extension arrive on stdin until Firefox closes it.
    let mut stdin = std::io::stdin().lock();
    loop {
        let mut len = [0u8; 4];
        if stdin.read_exact(&mut len).is_err() {
            break;
        }
        let mut body = vec![0u8; u32::from_ne_bytes(len) as usize];
        if stdin.read_exact(&mut body).is_err() {
            break;
        }
        if let Ok(msg) = serde_json::from_slice::<Value>(&body) {
            if let Some(tx) = msg["id"].as_u64().and_then(|id| pending.lock().unwrap().remove(&id)) {
                let _ = tx.send(msg);
            }
        }
    }
    let _ = std::fs::remove_file(&sock);
    Ok(())
}

fn serve_client(stream: UnixStream, pending: Pending, next_id: Arc<AtomicU64>) -> Result<()> {
    let mut out = stream.try_clone()?;
    for line in BufReader::new(stream).lines() {
        let mut req: Value = match serde_json::from_str(&line?) {
            Ok(v @ Value::Object(_)) => v,
            _ => {
                writeln!(out, r#"{{"ok":false,"error":"request must be a JSON object"}}"#)?;
                continue;
            }
        };
        let id = next_id.fetch_add(1, Ordering::Relaxed);
        req["id"] = id.into();
        let (tx, rx) = mpsc::channel();
        pending.lock().unwrap().insert(id, tx);

        let body = serde_json::to_vec(&req)?;
        {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&(body.len() as u32).to_ne_bytes())?;
            stdout.write_all(&body)?;
            stdout.flush()?;
        }

        let reply = rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| {
            pending.lock().unwrap().remove(&id);
            serde_json::json!({ "ok": false, "error": "the extension did not answer" })
        });
        writeln!(out, "{reply}")?;
    }
    Ok(())
}
