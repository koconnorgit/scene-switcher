//! Client side of the Firefox bridge: talks to every running Firefox that has
//! the extension loaded, through the sockets opened by `host.rs`.

use crate::host::runtime_dir;
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

pub struct Browser {
    /// Stable name for this Firefox process, e.g. `firefox-1234`.
    pub key: String,
    /// The Firefox process id, used to tell its windows from another Firefox's.
    pub pid: i64,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Tab {
    /// Index into the list of connected browsers.
    #[serde(skip)]
    pub browser: usize,
    pub id: i64,
    /// The browser's own id for the window holding the tab.
    #[serde(default)]
    pub window_id: i64,
    pub url: String,
    pub title: String,
    pub active: bool,
    pub audible: bool,
    pub muted: bool,
}

impl Browser {
    pub fn request(&mut self, op: &str, mut args: Value) -> Result<Value> {
        args["op"] = op.into();
        writeln!(self.writer, "{args}")?;
        let mut line = String::new();
        if self.reader.read_line(&mut line).context("waiting for Firefox")? == 0 {
            bail!("the Firefox bridge closed the connection");
        }
        let reply: Value = serde_json::from_str(&line)?;
        if reply["ok"].as_bool() != Some(true) {
            bail!("Firefox: {}", reply["error"].as_str().unwrap_or("unknown error"));
        }
        Ok(reply["result"].clone())
    }
}

/// Connect to every live bridge socket, clearing out ones left by dead processes.
pub fn connect_all() -> Vec<Browser> {
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(runtime_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let key = e.file_name().to_str()?.strip_suffix(".sock")?.to_string();
            key.starts_with("firefox-").then(|| (key, e.path()))
        })
        .collect();
    found.sort();

    let mut browsers = Vec::new();
    for (key, path) in found {
        match UnixStream::connect(&path) {
            Ok(stream) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
                if let Ok(writer) = stream.try_clone() {
                    let pid = key.trim_start_matches("firefox-").parse().unwrap_or(0);
                    browsers.push(Browser { key, pid, reader: BufReader::new(stream), writer });
                }
            }
            Err(_) => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    browsers
}

pub fn require() -> Result<Vec<Browser>> {
    let browsers = connect_all();
    if browsers.is_empty() {
        return Err(anyhow!(
            "no Firefox with the Scene Switcher extension is connected \
             (run `scene-switcher install-firefox`, then load the extension)"
        ));
    }
    Ok(browsers)
}

pub fn list_tabs(browsers: &mut [Browser]) -> Result<Vec<Tab>> {
    let mut all = Vec::new();
    for (i, b) in browsers.iter_mut().enumerate() {
        let mut tabs: Vec<Tab> = serde_json::from_value(b.request("list_tabs", json!({}))?)?;
        tabs.iter_mut().for_each(|t| t.browser = i);
        all.extend(tabs);
    }
    Ok(all)
}
