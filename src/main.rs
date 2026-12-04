use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use scene_switcher::audio::StreamLevel;
use scene_switcher::engine::{Captured, Engine};
use scene_switcher::kwin::KWin;
use scene_switcher::scene::{self, Scene, TabTarget, Targets, WindowTarget};
use scene_switcher::{browser, host};
use serde_json::json;
use std::path::PathBuf;

/// Name of the native messaging host; must match `HOST` in the extension.
const HOST_NAME: &str = "scene_switcher";
const EXTENSION_ID: &str = "scene-switcher@koconnorgit";

#[derive(Parser)]
#[command(about = "Save and recall window layouts on KDE Plasma (Wayland)")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show open windows and the class names used to select them
    List,
    /// Show the tabs of every connected Firefox
    Tabs,
    /// Save the selected windows and tabs, with their audio levels, as a scene
    Capture {
        name: String,
        /// Windows to include: `class` or `class:title substring`
        windows: Vec<String>,
        /// Capture every open window
        #[arg(long, conflicts_with = "windows")]
        all: bool,
        /// Browser tab to include (part of its address or title); repeatable.
        /// Saves whether it is showing and its popped-out video.
        #[arg(long = "tab", value_name = "TEXT")]
        tabs: Vec<String>,
        /// Choose by clicking: click windows or their taskbar entries to
        /// toggle them, then press Enter here
        #[arg(long, conflicts_with_all = ["windows", "all", "tabs"])]
        pick: bool,
    },
    /// Put a scene's windows and tabs back the way they were
    Recall { name: String },
    /// Show saved scenes
    Scenes,
    /// Register this program with Firefox so the extension can reach it
    InstallFirefox,
    /// Run as the Firefox native messaging host (started by Firefox)
    #[command(hide = true)]
    NativeHost,
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::List => list(),
        Cmd::Tabs => tabs(),
        Cmd::Capture { name, windows, all, tabs, pick } => capture(&name, &windows, all, &tabs, pick),
        Cmd::Recall { name } => recall(&name),
        Cmd::Scenes => {
            let mut names: Vec<String> = std::fs::read_dir(scene::scene_dir())
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.strip_suffix(".json").map(String::from))
                .collect();
            names.sort();
            names.iter().for_each(|n| println!("{n}"));
            Ok(())
        }
        Cmd::InstallFirefox => install_firefox(),
        Cmd::NativeHost => host::run(),
    }
}

fn list() -> Result<()> {
    let snap = KWin::connect()?.snapshot()?;
    println!("{:<28} {:<10} {:>22}  {}", "CLASS", "OUTPUT", "GEOMETRY", "TITLE");
    for w in &snap.windows {
        let geo = format!("{:.0}x{:.0}+{:.0}+{:.0}", w.width, w.height, w.x, w.y);
        let state = match (w.minimized, w.fullscreen, w.maximize_mode) {
            (true, _, _) => " [minimized]",
            (_, true, _) => " [fullscreen]",
            (_, _, 3) => " [maximized]",
            _ => "",
        };
        println!(
            "{:<28} {:<10} {:>22}  {}{}",
            w.class,
            w.output.as_deref().unwrap_or("-"),
            geo,
            w.caption,
            state
        );
    }
    Ok(())
}

fn tabs() -> Result<()> {
    let mut browsers = browser::require()?;
    for t in browser::list_tabs(&mut browsers)? {
        let flags: String = [(t.active, "showing"), (t.audible, "playing"), (t.muted, "muted")]
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, name)| format!(" [{name}]"))
            .collect();
        println!("{}{}\n    {}", t.title, flags, t.url);
    }
    Ok(())
}

/// Let the user choose targets by clicking windows, until they press Enter.
fn pick(engine: &mut Engine) -> Result<Targets> {
    engine.begin_selection(&Targets::default())?;
    println!("Click windows or taskbar entries to toggle them. Press Enter here when done.");
    let (done_tx, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_line(&mut String::new());
        let _ = done_tx.send(());
    });
    while done.recv_timeout(std::time::Duration::from_millis(150)).is_err() {
        if let Some(status) = engine.poll_selection() {
            status.changes.iter().for_each(|c| println!("  {c} ({} selected)", status.count));
        }
    }
    engine.finish_selection()
}

fn capture(name: &str, windows: &[String], all: bool, tab_selectors: &[String], pick_mode: bool) -> Result<()> {
    if windows.is_empty() && !all && tab_selectors.is_empty() && !pick_mode {
        bail!("say what to capture: windows (see `list`), --tab (see `tabs`), --all, or --pick");
    }
    let mut engine = Engine::new()?;
    if pick_mode {
        let targets = pick(&mut engine)?;
        if targets.is_empty() {
            bail!("nothing was selected");
        }
        return store(&mut engine, name, &targets);
    }
    let open = engine.inventory()?;

    // Turn what was typed into concrete targets among what is open right now.
    let mut targets = Targets::default();
    let mut add_window = |w: &scene_switcher::kwin::LiveWindow| {
        let target = WindowTarget { class: w.class.clone(), caption: w.caption.clone() };
        if !targets.windows.contains(&target) {
            targets.windows.push(target);
        }
    };
    if all {
        open.windows.iter().for_each(&mut add_window);
    }
    for sel in windows {
        let (class, title) = match sel.split_once(':') {
            Some((c, t)) => (c, t.to_lowercase()),
            None => (sel.as_str(), String::new()),
        };
        let hits: Vec<_> = open
            .windows
            .iter()
            .filter(|w| w.class.eq_ignore_ascii_case(class) && w.caption.to_lowercase().contains(&title))
            .collect();
        if hits.is_empty() {
            bail!("no open window matches '{sel}'");
        }
        hits.into_iter().for_each(&mut add_window);
    }
    if !tab_selectors.is_empty() && !open.browser_connected {
        browser::require()?;
    }
    for sel in tab_selectors {
        let needle = sel.to_lowercase();
        let hits: Vec<_> = open
            .tabs
            .iter()
            .filter(|t| t.url.to_lowercase().contains(&needle) || t.title.to_lowercase().contains(&needle))
            .collect();
        if hits.is_empty() {
            bail!("no open tab matches '{sel}'");
        }
        for t in hits {
            let target = TabTarget { url: t.url.clone(), title: t.title.clone() };
            if !targets.tabs.contains(&target) {
                targets.tabs.push(target);
            }
        }
    }

    store(&mut engine, name, &targets)
}

fn store(engine: &mut Engine, name: &str, targets: &Targets) -> Result<()> {
    let Captured { scene, skipped } = engine.capture(name, targets)?;
    let path = scene.save()?;
    println!("Saved to {}", path.display());
    for w in &scene.windows {
        println!("  window: {} — {}{}", w.class, w.caption, levels(w.audio.iter().map(|s| s.level)));
    }
    for t in &scene.tabs {
        let state = match &t.pip {
            Some(p) => format!("popped out at {:.0}x{:.0}+{:.0}+{:.0}", p.width, p.height, p.x, p.y),
            None if t.active => "in its tab, showing".to_string(),
            None => "in its tab".to_string(),
        };
        let audio = scene.audio.iter().filter(|a| a.url == t.url);
        let tab_muted = if audio.clone().any(|a| a.tab_muted) { ", tab muted" } else { "" };
        println!("  tab: {} ({state}){}{tab_muted}", t.title, levels(audio.map(|a| a.stream)));
    }
    skipped.iter().for_each(|s| println!("  skipped: {s}"));
    Ok(())
}

/// " — audio 76%, 40% muted", or nothing when there are no levels.
fn levels(levels: impl Iterator<Item = StreamLevel>) -> String {
    let parts: Vec<String> = levels
        .map(|l| format!("{}%{}", l.volume_percent, if l.muted { " muted" } else { "" }))
        .collect();
    if parts.is_empty() { String::new() } else { format!(" — audio {}", parts.join(", ")) }
}

fn recall(name: &str) -> Result<()> {
    let scene = Scene::load(name)?;
    let report = Engine::new()?.recall(&scene)?;
    println!(
        "Restored {} window(s), {} video(s), {} audio level(s)",
        report.windows, report.videos, report.audio
    );
    report.skipped.iter().for_each(|s| println!("  skipped, {s}"));
    if !report.problems.is_empty() {
        report.problems.iter().for_each(|p| println!("  failed: {p}"));
        bail!("{} item(s) could not be restored", report.problems.len());
    }
    Ok(())
}

fn install_firefox() -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    let xdg = |var: &str, fallback: &str| {
        std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| home.join(fallback))
    };

    // Firefox passes its own arguments to the host, so it gets a wrapper that adds ours.
    let exe = std::env::current_exe()?;
    let data = xdg("XDG_DATA_HOME", ".local/share").join("scene-switcher");
    std::fs::create_dir_all(&data)?;
    let wrapper = data.join("firefox-host");
    std::fs::write(&wrapper, format!("#!/bin/sh\nexec '{}' native-host\n", exe.display()))?;
    std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;

    let body = serde_json::to_string_pretty(&json!({
        "name": HOST_NAME,
        "description": "Scene Switcher bridge",
        "path": wrapper,
        "type": "stdio",
        "allowed_extensions": [EXTENSION_ID],
    }))?;
    // Firefox reads per-user host manifests from ~/.mozilla even when its profiles
    // live in the XDG config dir (checked on Firefox 161; a ~/.mozilla holding only
    // this folder does not move the profiles). The XDG copy is for versions that
    // adopt the newer location.
    for base in [home.join(".mozilla"), xdg("XDG_CONFIG_HOME", ".config").join("mozilla")] {
        let dir = base.join("native-messaging-hosts");
        std::fs::create_dir_all(&dir)?;
        let manifest = dir.join(format!("{HOST_NAME}.json"));
        std::fs::write(&manifest, &body)?;
        println!("Wrote {}", manifest.display());
    }
    println!("Wrote {}", wrapper.display());
    println!("Firefox will start {} when the extension loads.", exe.display());
    Ok(())
}
