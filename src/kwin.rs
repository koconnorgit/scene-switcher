//! Talks to KWin by loading a short-lived script over D-Bus. The script does
//! its work inside the compositor and calls back into this process with JSON.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::sync::mpsc;
use std::time::Duration;
use zbus::blocking::{connection::Builder, Connection};

const LIST_JS: &str = include_str!("kwin/list.js");
const APPLY_JS: &str = include_str!("kwin/apply.js");
const CONTROL_JS: &str = include_str!("kwin/control.js");
const SELECT_JS: &str = include_str!("kwin/select.js");
const RESTORE_JS: &str = include_str!("kwin/restore.js");
const SELECTION_QML: &str = include_str!("kwin/Selection.qml");

#[derive(Debug, Clone, Deserialize)]
pub struct LiveWindow {
    pub id: String,
    pub class: String,
    pub caption: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub output: Option<String>,
    pub desktop: Option<String>,
    pub on_all_desktops: bool,
    pub minimized: bool,
    pub fullscreen: bool,
    pub maximize_mode: u8,
    pub stacking: i64,
    #[serde(default)]
    pub active: bool,
    /// Process that owns the window.
    #[serde(default)]
    pub pid: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Output {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Snapshot {
    pub windows: Vec<LiveWindow>,
    pub outputs: Vec<Output>,
}

/// One window placement to apply, addressed by KWin's internal window id.
#[derive(Debug, Serialize)]
pub struct Placement {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub desktop: Option<String>,
    pub on_all_desktops: bool,
    pub minimized: bool,
    pub fullscreen: bool,
    pub maximize_mode: u8,
}

#[derive(Debug, Deserialize)]
pub struct ApplyResult {
    pub id: String,
    pub ok: bool,
    pub error: Option<String>,
}

struct Callback {
    tx: mpsc::Sender<String>,
    events: mpsc::Sender<String>,
}

#[zbus::interface(name = "io.github.sceneswitcher.Callback")]
impl Callback {
    fn result(&self, payload: String) {
        let _ = self.tx.send(payload);
    }

    /// Unprompted messages from a script that stays loaded (selection mode).
    fn event(&self, payload: String) {
        let _ = self.events.send(payload);
    }
}

/// What the on-screen panel shows while windows are being selected.
pub struct SelectionPanel {
    /// Heading, e.g. the scene's name.
    pub title: String,
    /// Short instructions under the list, one per line.
    pub hint: Vec<String>,
    /// Processes that are connected browsers: their windows bring tabs along.
    pub browser_pids: Vec<i64>,
    /// The title browsers give a popped-out video's window.
    pub pip_title: String,
    /// Pop-out window id → the title of the tab it belongs to, where known.
    pub pip_names: std::collections::HashMap<String, String>,
}

pub struct KWin {
    conn: Connection,
    rx: mpsc::Receiver<String>,
    events: mpsc::Receiver<String>,
    counter: u32,
}

impl KWin {
    pub fn connect() -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let conn = Builder::session()?
            .serve_at("/Callback", Callback { tx, events: event_tx })?
            .build()
            .context("connecting to the session bus")?;
        Ok(Self { conn, rx, events, counter: 0 })
    }

    pub fn snapshot(&mut self) -> Result<Snapshot> {
        let reply = self.run(LIST_JS, None)?;
        Ok(serde_json::from_value(reply)?)
    }

    pub fn apply(&mut self, placements: &[Placement]) -> Result<Vec<ApplyResult>> {
        let reply = self.run(APPLY_JS, Some(&serde_json::to_string(placements)?))?;
        Ok(serde_json::from_value(reply["results"].clone())?)
    }

    /// Give a window keyboard focus.
    pub fn activate(&mut self, id: &str) -> Result<()> {
        self.control("activate", id)
    }

    /// Ask a window to close, as if its close button were clicked.
    pub fn close(&mut self, id: &str) -> Result<()> {
        self.control("close", id)
    }

    fn control(&mut self, op: &str, id: &str) -> Result<()> {
        let payload = serde_json::json!({ "op": op, "id": id }).to_string();
        self.run(CONTROL_JS, Some(&payload)).map(|_| ())
    }

    /// Start selection mode: from now on every window the user activates is
    /// toggled and reported through [`KWin::drain_events`]. `selected` start
    /// out selected; `minimized` are minimized again whenever picking them
    /// restores them. Returns a handle for [`KWin::stop_selecting`].
    ///
    /// A panel listing the selection is shown on screen while it lasts; `panel`
    /// says what to put in it. If the panel can't be shown (it needs Plasma's
    /// QML components), selection still works without it, and the second
    /// value returned is false.
    pub fn start_selecting(
        &mut self,
        selected: &[String],
        minimized: &[String],
        panel: &SelectionPanel,
    ) -> Result<(String, bool)> {
        let payload = serde_json::json!({
            "selected": selected,
            "minimized": minimized,
            "dim": 0.55,
            "title": panel.title,
            "hint": panel.hint,
            "browser_pids": panel.browser_pids,
            "pip_title": panel.pip_title,
            "pip_names": panel.pip_names,
        })
        .to_string();

        for (template, declarative) in [(SELECTION_QML, true), (SELECT_JS, false)] {
            while self.events.try_recv().is_ok() {}
            let (name, path) = self.write_script(template, Some(&payload), declarative)?;
            let method = if declarative { "loadDeclarativeScript" } else { "loadScript" };
            let started = self.load(&name, &path, method).and_then(|()| {
                self.events
                    .recv_timeout(Duration::from_secs(4))
                    .map_err(|_| anyhow!("timed out waiting for KWin to enter selection mode"))
            });
            let _ = std::fs::remove_file(&path);
            if declarative {
                let _ = path.parent().map(std::fs::remove_dir);
            }
            match started {
                Ok(_) => return Ok((name, declarative)),
                Err(e) => {
                    self.unload(&name);
                    if !declarative {
                        return Err(e);
                    }
                    eprintln!("Selection panel unavailable ({e:#}); selecting without it");
                }
            }
        }
        unreachable!("the loop returns on its last pass")
    }

    /// Leave selection mode and put the desktop back as `before` describes it.
    pub fn stop_selecting(&mut self, handle: &str, before: &Snapshot) -> Result<()> {
        self.unload(handle);
        let mut by_stacking: Vec<&LiveWindow> = before.windows.iter().collect();
        by_stacking.sort_by_key(|w| w.stacking);
        let ids = |keep: fn(&LiveWindow) -> bool| -> Vec<&str> {
            by_stacking.iter().filter(|w| keep(w)).map(|w| w.id.as_str()).collect()
        };
        let payload = serde_json::json!({
            "stacking": ids(|_| true),
            "minimized": ids(|w| w.minimized),
            "active": ids(|w| w.active).first(),
        })
        .to_string();
        self.run(RESTORE_JS, Some(&payload)).map(|_| ())
    }

    /// Selection changes reported since the last call.
    pub fn drain_events(&mut self) -> Vec<serde_json::Value> {
        std::iter::from_fn(|| self.events.try_recv().ok())
            .filter_map(|raw| serde_json::from_str(&raw).ok())
            .collect()
    }

    /// Show a short message in Plasma's on-screen display (the volume-change popup).
    pub fn show_message(&self, text: &str) {
        let _ = self.conn.call_method(
            Some("org.kde.plasmashell"),
            "/org/kde/osdService",
            Some("org.kde.osdService"),
            "showText",
            &("window-duplicate", text),
        );
    }

    fn write_script(
        &mut self,
        template: &str,
        payload: Option<&str>,
        declarative: bool,
    ) -> Result<(String, std::path::PathBuf)> {
        let service = self
            .conn
            .unique_name()
            .ok_or_else(|| anyhow!("no unique bus name"))?
            .to_string();
        let mut script = template.replace("__SERVICE__", &service);
        if let Some(p) = payload {
            // Encode the JSON as a JS string literal so it can't break out of the script.
            script = script.replace("__PAYLOAD__", &serde_json::to_string(p)?);
        }
        self.counter += 1;
        let name = format!("scene-switcher-{}-{}", std::process::id(), self.counter);
        let path = if declarative {
            // QML caches each folder's listing, and then rejects a file added
            // to a folder it has seen ("File name case mismatch"), so every
            // QML script gets a folder of its own.
            let dir = std::env::temp_dir().join(&name);
            std::fs::create_dir_all(&dir)?;
            dir.join("Main.qml")
        } else {
            std::env::temp_dir().join(format!("{name}.js"))
        };
        std::fs::write(&path, script)?;
        Ok((name, path))
    }

    fn unload(&self, name: &str) {
        let _ = self.conn.call_method(
            Some("org.kde.KWin"),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "unloadScript",
            &(name,),
        );
    }

    fn run(&mut self, template: &str, payload: Option<&str>) -> Result<serde_json::Value> {
        let (name, path) = self.write_script(template, payload, false)?;
        let result = self.load(&name, &path, "loadScript").and_then(|()| {
            self.rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| anyhow!("timed out waiting for KWin to answer"))
        });
        self.unload(&name);
        let _ = std::fs::remove_file(&path);

        let reply: serde_json::Value = serde_json::from_str(&result?)?;
        if reply["ok"].as_bool() != Some(true) {
            bail!("KWin script failed: {}", reply["error"].as_str().unwrap_or("unknown error"));
        }
        Ok(reply)
    }

    fn load(&self, name: &str, path: &std::path::Path, method: &str) -> Result<()> {
        let path = path.to_string_lossy();
        let path = path.as_ref();
        let id: i32 = self
            .conn
            .call_method(
                Some("org.kde.KWin"),
                "/Scripting",
                Some("org.kde.kwin.Scripting"),
                method,
                &(path, name),
            )
            .context("loading script into KWin (is KWin running?)")?
            .body()
            .deserialize()?;
        if id < 0 {
            bail!("KWin refused to load the script");
        }
        self.conn
            .call_method(
                Some("org.kde.KWin"),
                format!("/Scripting/Script{id}"),
                Some("org.kde.kwin.Script"),
                "run",
                &(),
            )
            .context("running script in KWin")?;
        Ok(())
    }
}
