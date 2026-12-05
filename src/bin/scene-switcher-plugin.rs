//! OpenDeck plugin: Scene keys and a Clear Scene key, modelled on Stream
//! Mixer's Volume Memory keys. Tap a Scene key to recall. Hold it to start
//! picking windows on the desktop, then press it again to store them. A
//! Collapse key folds everything down to the Clear key, which then expands it again.

use async_trait::async_trait;
use openaction::*;
use scene_switcher::engine::Engine;
use scene_switcher::scene::{self, Scene, Targets};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

const SCENE_UUID: &str = "io.github.koconnorgit.scene-switcher.scene";
const CLEAR_UUID: &str = "io.github.koconnorgit.scene-switcher.scene-clear";
const COLLAPSE_UUID: &str = "io.github.koconnorgit.scene-switcher.scene-collapse";

/// How long a Scene key must be held to start picking windows instead of recalling.
const LONG_PRESS_MS: u64 = 1000;
/// Picking windows is abandoned if the key isn't pressed again within this long.
const SELECT_TIMEOUT_SECS: u64 = 60;
const SELECT_POLL_MS: u64 = 150;
/// How long the key is drawn bright after storing.
const STORE_FLASH_MS: u64 = 160;
/// How long the Clear key must be held to erase every scene on the deck.
const CLEAR_ALL_HOLD_MS: u64 = 3000;
const CLEAR_ALL_FLASH_MS: u64 = 600;
/// The Clear key disarms by itself after this long.
const ARM_TIMEOUT_SECS: u64 = 10;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct SceneSettings {
    label: String,
    /// The windows and tabs this key stores, chosen in the settings panel.
    targets: Targets,
    scene: Option<Scene>,
    /// Unix seconds of the last store.
    saved_at: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct ClearSettings {}

struct Press {
    started: Instant,
    /// Set once a hold timer has acted, so the release does nothing more.
    consumed: bool,
}

static PRESSES: LazyLock<Mutex<HashMap<String, Press>>> = LazyLock::new(Default::default);
/// Latest settings of every visible Scene key, by instance id.
static SETTINGS: LazyLock<Mutex<HashMap<String, SceneSettings>>> = LazyLock::new(Default::default);
/// The key whose scene was last stored or recalled.
static LOADED: LazyLock<Mutex<Option<String>>> = LazyLock::new(Default::default);
/// The key that is currently picking windows, if any.
static SELECTING: LazyLock<Mutex<Option<Selecting>>> = LazyLock::new(Default::default);

#[derive(Clone)]
struct Selecting {
    instance_id: String,
    count: usize,
}

static CLEAR_ARMED: AtomicBool = AtomicBool::new(false);
/// True while the keys are folded: every Scene key and the Collapse key are
/// drawn blank and ignore presses, and the Clear key is the one key left on
/// show, where a tap unfolds everything. Set by the Collapse key, cleared by
/// the Clear key.
static COLLAPSED: AtomicBool = AtomicBool::new(false);

fn is_collapsed() -> bool {
    COLLAPSED.load(Ordering::Acquire)
}

/// Bumped on every arm/disarm so a stale timeout can tell it has been superseded.
static ARM_GENERATION: AtomicU64 = AtomicU64::new(0);

/// The engine blocks (D-Bus round trips, waiting for windows), so it lives
/// behind a plain mutex and is only used from blocking tasks.
static ENGINE: LazyLock<std::sync::Mutex<Option<Engine>>> = LazyLock::new(Default::default);

async fn with_engine<T: Send + 'static>(
    work: impl FnOnce(&mut Engine) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(move || {
        let mut guard = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(Engine::new().map_err(|e| format!("{e:#}"))?);
        }
        work(guard.as_mut().expect("engine was just created")).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| format!("task failed: {e}"))?
}

// ---------------------------------------------------------------- drawing

#[derive(Clone, Copy, PartialEq)]
enum Face {
    Normal,
    Loaded,
    /// The Clear key is armed and this key holds a scene that a tap would erase.
    Armed,
    Flash,
    /// This key is picking windows.
    Selecting,
    /// The one key left on show while the others are folded away.
    Dim,
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A key face: an icon, a label and a status line, as an SVG image.
fn key_image(icon: &str, label: &str, status: &str, face: Face) -> String {
    let (background, text, dim) = match face {
        Face::Normal => ("#1c1f24", "#f2f2f2", "#9aa3ad"),
        Face::Loaded => ("#1d7a3e", "#ffffff", "#d6f5e0"),
        Face::Armed => ("#7a1f1f", "#ffffff", "#f5d6d6"),
        Face::Flash => ("#d9ffe6", "#10301c", "#10301c"),
        Face::Selecting => ("#1f4f8a", "#ffffff", "#d6e6f5"),
        Face::Dim => ("#121417", "#8a9099", "#5f656e"),
    };
    let mut label: String = label.chars().take(13).collect();
    if label.chars().count() == 13 {
        label = label.chars().take(12).chain(['…']).collect();
    }
    let size = match label.chars().count() {
        0..=7 => 28,
        8..=9 => 23,
        _ => 18,
    };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
<rect width="144" height="144" rx="16" fill="{background}"/>
<g fill="none" stroke="{dim}" stroke-width="5" stroke-linejoin="round" stroke-linecap="round">{icon}</g>
<text x="72" y="100" text-anchor="middle" font-family="Noto Sans, DejaVu Sans, sans-serif" font-weight="700" font-size="{size}" fill="{text}">{label}</text>
<text x="72" y="128" text-anchor="middle" font-family="Noto Sans, DejaVu Sans, sans-serif" font-size="19" fill="{dim}">{status}</text>
</svg>"#,
        label = escape(&label),
        status = escape(status),
    );
    format!("data:image/svg+xml;base64,{}", base64(svg.as_bytes()))
}

/// What a hidden key shows: nothing.
const BLANK: &str = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIxNDQiIGhlaWdodD0iMTQ0Ii8+";

/// Chevrons pointing at each other, and away from each other.
const COLLAPSE_ICON: &str = r#"<path d="M40 22l16 14-16 14M104 22L88 36l16 14"/>"#;
const EXPAND_ICON: &str = r#"<path d="M56 22L40 36l16 14M88 22l16 14-16 14"/>"#;

/// Two overlapping windows.
const SCENE_ICON: &str = r#"<rect x="40" y="16" width="52" height="38" rx="5"/><path d="M58 64h46a5 5 0 0 0 5-5V33"/>"#;
/// A window with a cross through it.
const CLEAR_ICON: &str = r#"<rect x="44" y="16" width="56" height="42" rx="5"/><path d="M61 27l22 20M83 27l-22 20"/>"#;

// ---------------------------------------------------------------- scene keys

fn sort_key(instance: &Instance) -> (String, bool, u8, u8) {
    match &instance.coordinates {
        Some(c) => (instance.device_id.clone(), false, c.row, c.column),
        None => (instance.device_id.clone(), true, 0, 0),
    }
}

/// The key's label, or "Scene N" by its position on the deck in reading order.
async fn display_label(instance: &Instance, settings: &SceneSettings) -> String {
    if !settings.label.trim().is_empty() {
        return settings.label.trim().to_string();
    }
    let mut keys: Vec<_> = visible_instances(SCENE_UUID)
        .await
        .iter()
        .map(|i| (sort_key(i), i.instance_id.clone()))
        .collect();
    if !keys.iter().any(|(_, id)| id == &instance.instance_id) {
        keys.push((sort_key(instance), instance.instance_id.clone()));
    }
    keys.sort();
    let n = keys.iter().position(|(_, id)| id == &instance.instance_id).unwrap_or(0) + 1;
    format!("Scene {n}")
}

async fn render(instance: &Instance, settings: &SceneSettings) {
    if is_collapsed() {
        let _ = instance.set_image(Some(BLANK), None).await;
        return;
    }
    let label = display_label(instance, settings).await;
    let loaded = LOADED.lock().await.as_deref() == Some(instance.instance_id.as_str());
    let armed = CLEAR_ARMED.load(Ordering::Acquire);
    let picking = SELECTING.lock().await.clone().filter(|s| s.instance_id == instance.instance_id);
    let (status, face) = match &settings.scene {
        _ if picking.is_some() => {
            (format!("{} picked", picking.map_or(0, |s| s.count)), Face::Selecting)
        }
        None if armed && !settings.targets.is_empty() => ("tap to clear".to_string(), Face::Armed),
        None if settings.targets.is_empty() => ("set up".to_string(), Face::Normal),
        None => ("empty".to_string(), Face::Normal),
        Some(_) if armed => ("tap to clear".to_string(), Face::Armed),
        Some(_) if loaded => ("loaded".to_string(), Face::Loaded),
        Some(scene) => {
            let n = scene.item_count();
            (format!("{n} item{}", if n == 1 { "" } else { "s" }), Face::Normal)
        }
    };
    let _ = instance.set_image(Some(key_image(SCENE_ICON, &label, &status, face)), None).await;
}

async fn refresh_scene_keys() {
    let cache = SETTINGS.lock().await.clone();
    for instance in visible_instances(SCENE_UUID).await {
        if let Some(settings) = cache.get(&instance.instance_id) {
            render(&instance, settings).await;
        }
    }
}

/// Write new settings for a key to OpenDeck and to our own cache.
async fn save(instance: &Instance, settings: &SceneSettings) {
    if let Err(e) = instance.set_settings(settings).await {
        eprintln!("Scene {}: failed to save settings: {e}", instance.instance_id);
    }
    SETTINGS.lock().await.insert(instance.instance_id.clone(), settings.clone());
}

async fn mark_loaded(instance: &Instance) {
    *LOADED.lock().await = Some(instance.instance_id.clone());
    refresh_scene_keys().await;
}

async fn unload(instance_id: &str) {
    let mut loaded = LOADED.lock().await;
    if loaded.as_deref() == Some(instance_id) {
        *loaded = None;
    }
}

async fn store(instance: &Instance) {
    let id = &instance.instance_id;
    let Some(settings) = SETTINGS.lock().await.get(id).cloned() else { return };
    if settings.targets.is_empty() {
        println!("Scene {id}: nothing chosen to store; pick windows or tabs in the key's settings");
        let _ = instance.show_alert().await;
        return;
    }
    let label = display_label(instance, &settings).await;
    let (name, targets) = (label.clone(), settings.targets.clone());
    match with_engine(move |engine| engine.capture(&name, &targets)).await {
        Ok(captured) => {
            println!(
                "Scene {id}: stored '{label}': {} window(s), {} tab(s), {} tab audio level(s){}",
                captured.scene.windows.len(),
                captured.scene.tabs.len(),
                captured.scene.audio.len(),
                if captured.skipped.is_empty() {
                    String::new()
                } else {
                    format!("; skipped: {}", captured.skipped.join("; "))
                }
            );
            let updated = SceneSettings { scene: Some(captured.scene), saved_at: now_secs(), ..settings };
            save(instance, &updated).await;
            let flash = key_image(SCENE_ICON, &label, "saved", Face::Flash);
            let _ = instance.set_image(Some(flash), None).await;
            tokio::time::sleep(Duration::from_millis(STORE_FLASH_MS)).await;
            mark_loaded(instance).await;
            let _ = instance.show_ok().await;
        }
        Err(e) => {
            eprintln!("Scene {id}: store failed: {e}");
            let _ = instance.show_alert().await;
        }
    }
}

/// Start picking windows for this key: from now until the key is pressed
/// again, every window the user activates is toggled in or out.
async fn begin_selection(instance: &Instance) {
    let id = instance.instance_id.clone();
    let Some(settings) = SETTINGS.lock().await.get(&id).cloned() else { return };
    let targets = settings.targets.clone();
    let label = display_label(instance, &settings).await;
    match with_engine(move |engine| {
        engine.begin_selection(&targets, &label, "Press the key again to store.")
    })
    .await
    {
        Ok(count) => {
            println!("Scene {id}: picking windows ({count} already chosen)");
            *SELECTING.lock().await = Some(Selecting { instance_id: id.clone(), count });
            refresh_scene_keys().await;
            tokio::spawn(watch_selection(id));
        }
        Err(e) => {
            eprintln!("Scene {id}: could not start picking windows: {e}");
            let _ = instance.show_alert().await;
        }
    }
}

/// Keeps the picking key's count current, and gives up after the timeout.
async fn watch_selection(id: String) {
    let started = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(SELECT_POLL_MS)).await;
        if SELECTING.lock().await.as_ref().map(|s| &s.instance_id) != Some(&id) {
            return;
        }
        if started.elapsed() > Duration::from_secs(SELECT_TIMEOUT_SECS) {
            println!("Scene {id}: picking timed out");
            cancel_selection().await;
            return;
        }
        let Ok(Some(count)) = with_engine(|engine| Ok(engine.poll_selection().map(|s| s.count))).await else {
            continue;
        };
        let mut selecting = SELECTING.lock().await;
        match selecting.as_mut() {
            Some(s) if s.instance_id == id && s.count != count => s.count = count,
            _ => continue,
        }
        drop(selecting);
        refresh_scene_keys().await;
    }
}

/// Stop picking and throw the picks away. Returns whether a key was picking.
async fn cancel_selection() -> bool {
    if SELECTING.lock().await.take().is_none() {
        return false;
    }
    if let Err(e) = with_engine(|engine| engine.cancel_selection()).await {
        eprintln!("Scene: leaving window picking failed: {e}");
    }
    refresh_scene_keys().await;
    true
}

/// Stop picking and store a scene of exactly the picked windows.
async fn finish_selection(instance: &Instance) {
    let id = &instance.instance_id;
    *SELECTING.lock().await = None;
    match with_engine(|engine| engine.finish_selection()).await {
        Ok(targets) if targets.is_empty() => {
            println!("Scene {id}: nothing was picked; scene left as it was");
            render_cached(instance).await;
            let _ = instance.show_alert().await;
        }
        Ok(targets) => {
            println!(
                "Scene {id}: picked {} window(s) and {} tab(s)",
                targets.windows.len(),
                targets.tabs.len()
            );
            if let Some(settings) = SETTINGS.lock().await.get_mut(id) {
                settings.targets = targets;
            }
            store(instance).await;
        }
        Err(e) => {
            eprintln!("Scene {id}: could not finish picking windows: {e}");
            render_cached(instance).await;
            let _ = instance.show_alert().await;
        }
    }
}

async fn render_cached(instance: &Instance) {
    let settings = SETTINGS.lock().await.get(&instance.instance_id).cloned();
    if let Some(settings) = settings {
        render(instance, &settings).await;
    }
}

async fn recall(instance: &Instance) {
    let id = &instance.instance_id;
    let scene = SETTINGS.lock().await.get(id).and_then(|s| s.scene.clone());
    let Some(scene) = scene else {
        println!("Scene {id}: recall on an empty key");
        let _ = instance.show_alert().await;
        return;
    };
    match with_engine(move |engine| engine.recall(&scene)).await {
        Ok(report) => {
            println!(
                "Scene {id}: recalled {} window(s), {} moved tab(s), {} video(s), {} audio level(s); skipped: [{}]; problems: [{}]; took: [{}]",
                report.windows,
                report.tabs,
                report.videos,
                report.audio,
                report.skipped.join("; "),
                report.problems.join("; "),
                report.timing_summary()
            );
            report.pip_log.iter().for_each(|line| println!("  pip: {line}"));
            // A window opened to hold the scene's tabs again is the scene's
            // window from now on, for recalling and for storing again.
            if !report.adopted.is_empty() {
                let settings = SETTINGS.lock().await.get(id).cloned();
                if let Some(mut settings) = settings {
                    if let Some(scene) = settings.scene.as_mut() {
                        for adopted in &report.adopted {
                            let old = scene.windows.get(adopted.slot).and_then(|w| w.id.clone());
                            scene.rebind(adopted.slot, &adopted.id);
                            for target in settings.targets.windows.iter_mut() {
                                if old.is_some() && target.id == old {
                                    target.id = Some(adopted.id.clone());
                                }
                            }
                        }
                        save(instance, &settings).await;
                    }
                }
            }
            // Things that simply aren't open are skipped quietly, as Volume
            // Memory does; a warning means something open could not be restored,
            // or nothing in the scene was open at all.
            if report.problems.is_empty() && report.restored() > 0 {
                mark_loaded(instance).await;
                let _ = instance.show_ok().await;
            } else {
                let _ = instance.show_alert().await;
            }
        }
        Err(e) => {
            eprintln!("Scene {id}: recall failed: {e}");
            let _ = instance.show_alert().await;
        }
    }
}

/// Erase a key's stored scene and its chosen windows and tabs, so the next
/// hold starts picking from nothing. Only the label stays.
async fn clear_scene(instance: &Instance) -> bool {
    let id = &instance.instance_id;
    let Some(settings) = SETTINGS.lock().await.get(id).cloned() else { return false };
    if settings.scene.is_none() && settings.targets.is_empty() {
        return false;
    }
    save(instance, &SceneSettings { label: settings.label, ..SceneSettings::default() }).await;
    unload(id).await;
    println!("Scene {id}: cleared");
    true
}

async fn begin_press(instance_id: &str) -> Instant {
    let started = Instant::now();
    PRESSES.lock().await.insert(instance_id.to_string(), Press { started, consumed: false });
    started
}

/// Hold-timer handshake: true if the press that began at `started` is still
/// down and nothing has acted on it yet; it is then marked as acted on.
async fn consume_hold(instance_id: &str, started: Instant) -> bool {
    match PRESSES.lock().await.get_mut(instance_id) {
        Some(p) if p.started == started && !p.consumed => {
            p.consumed = true;
            true
        }
        _ => false,
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Tell the settings panel what is open, and which of it the key covers.
async fn send_inventory(instance: &Instance, targets: Targets) {
    let payload = match with_engine(|engine| engine.inventory()).await {
        Ok(open) => {
            let windows = scene::resolve_windows(&targets.windows, &open.windows);
            let urls: Vec<&str> = targets.tabs.iter().map(|t| t.url.as_str()).collect();
            let tabs = scene::match_tabs(&urls, &open.tabs);
            let missing = |resolved: &[Option<usize>]| -> Vec<usize> {
                resolved.iter().enumerate().filter(|(_, r)| r.is_none()).map(|(i, _)| i).collect()
            };
            json!({
                "event": "inventory",
                "firefox": open.browser_connected,
                "windows": open.windows.iter().enumerate().map(|(i, w)| json!({
                    "id": w.id,
                    "pid": (w.pid > 0).then_some(w.pid),
                    "class": w.class,
                    "caption": w.caption,
                    "target": windows.iter().position(|r| *r == Some(i)),
                })).collect::<Vec<_>>(),
                "tabs": open.tabs.iter().enumerate().map(|(i, t)| json!({
                    "url": t.url,
                    "title": t.title,
                    "target": tabs.iter().position(|r| *r == Some(i)),
                })).collect::<Vec<_>>(),
                "missing_windows": missing(&windows),
                "missing_tabs": missing(&tabs),
            })
        }
        Err(e) => json!({ "event": "inventory", "error": e }),
    };
    if let Err(e) = instance.send_to_property_inspector(payload).await {
        eprintln!("Scene {}: could not reach the settings panel: {e}", instance.instance_id);
    }
}

struct SceneAction;

#[async_trait]
impl Action for SceneAction {
    const UUID: ActionUuid = SCENE_UUID;
    type Settings = SceneSettings;

    async fn will_appear(&self, instance: &Instance, settings: &Self::Settings) -> OpenActionResult<()> {
        SETTINGS.lock().await.insert(instance.instance_id.clone(), settings.clone());
        // A new key can shift the "Scene N" numbering of the others.
        refresh_scene_keys().await;
        Ok(())
    }

    async fn will_disappear(&self, instance: &Instance, _: &Self::Settings) -> OpenActionResult<()> {
        PRESSES.lock().await.remove(&instance.instance_id);
        // A key that leaves the screen (page or profile switch) can't finish picking.
        let picking = SELECTING.lock().await.as_ref().map(|s| s.instance_id.clone());
        if picking.as_ref() == Some(&instance.instance_id) {
            cancel_selection().await;
        }
        SETTINGS.lock().await.remove(&instance.instance_id);
        refresh_scene_keys().await;
        Ok(())
    }

    /// Edits from the settings panel (label, what the key covers, clear) arrive here.
    async fn did_receive_settings(&self, instance: &Instance, settings: &Self::Settings) -> OpenActionResult<()> {
        SETTINGS.lock().await.insert(instance.instance_id.clone(), settings.clone());
        if settings.scene.is_none() {
            unload(&instance.instance_id).await;
        }
        render(instance, settings).await;
        Ok(())
    }

    async fn key_down(&self, instance: &Instance, _: &Self::Settings) -> OpenActionResult<()> {
        if is_collapsed() {
            return Ok(());
        }
        let id = instance.instance_id.clone();
        let started = begin_press(&id).await;
        // While a key is picking, any press just ends that (on release); no hold.
        if !CLEAR_ARMED.load(Ordering::Acquire) && SELECTING.lock().await.is_none() {
            // Start picking while the key is still held, so its face changes under the finger.
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(LONG_PRESS_MS)).await;
                if consume_hold(&id, started).await {
                    if let Some(instance) = get_instance(id).await {
                        begin_selection(&instance).await;
                    }
                }
            });
        }
        Ok(())
    }

    async fn key_up(&self, instance: &Instance, _: &Self::Settings) -> OpenActionResult<()> {
        let press = PRESSES.lock().await.remove(&instance.instance_id);
        if is_collapsed() {
            return Ok(());
        }
        // Releasing the hold that started (or is about to start) picking does nothing more.
        if matches!(press, Some(Press { consumed: true, .. })) {
            return Ok(());
        }
        let picking = SELECTING.lock().await.as_ref().map(|s| s.instance_id.clone());
        if let Some(picking) = picking {
            if picking == instance.instance_id {
                finish_selection(instance).await;
            } else {
                // Another scene key backs out of picking, and does nothing else.
                println!("Scene {picking}: picking cancelled from another key");
                cancel_selection().await;
            }
            return Ok(());
        }
        if CLEAR_ARMED.load(Ordering::Acquire) {
            // Armed by the Clear key: this press picks the scene to erase.
            clear_scene(instance).await;
            set_armed(false).await;
            return Ok(());
        }
        match press {
            // Held long enough but the release beat the timer: start picking anyway.
            Some(p) if p.started.elapsed() >= Duration::from_millis(LONG_PRESS_MS) => {
                begin_selection(instance).await
            }
            _ => recall(instance).await,
        }
        Ok(())
    }

    async fn property_inspector_did_appear(&self, instance: &Instance, settings: &Self::Settings) -> OpenActionResult<()> {
        send_inventory(instance, settings.targets.clone()).await;
        Ok(())
    }

    async fn send_to_plugin(&self, instance: &Instance, settings: &Self::Settings, payload: &Value) -> OpenActionResult<()> {
        if payload["request"] == "inventory" {
            // The panel sends the targets it is showing, which may be newer than ours.
            let targets = serde_json::from_value(payload["targets"].clone())
                .unwrap_or_else(|_| settings.targets.clone());
            send_inventory(instance, targets).await;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- clear key

async fn render_clear(instance: &Instance, flash: Option<&str>) {
    if is_collapsed() {
        // Folded: this key is the way back, and does nothing else.
        let image = key_image(EXPAND_ICON, "Expand", "scenes", Face::Dim);
        let _ = instance.set_image(Some(image), None).await;
        return;
    }
    let image = match flash {
        Some(text) => key_image(CLEAR_ICON, text, "", Face::Armed),
        None if CLEAR_ARMED.load(Ordering::Acquire) => key_image(CLEAR_ICON, "Tap a scene", "to clear it", Face::Armed),
        None => key_image(CLEAR_ICON, "Clear", "scene", Face::Normal),
    };
    let _ = instance.set_image(Some(image), None).await;
}

async fn set_armed(armed: bool) {
    CLEAR_ARMED.store(armed, Ordering::Release);
    let generation = ARM_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    for instance in visible_instances(CLEAR_UUID).await {
        render_clear(&instance, None).await;
    }
    refresh_scene_keys().await;
    if armed {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(ARM_TIMEOUT_SECS)).await;
            if ARM_GENERATION.load(Ordering::Acquire) == generation {
                set_armed_without_timeout(false).await;
            }
        });
    }
}

/// Disarm from the timeout task. Separate from [`set_armed`] so the two
/// async functions don't call each other recursively.
async fn set_armed_without_timeout(armed: bool) {
    CLEAR_ARMED.store(armed, Ordering::Release);
    ARM_GENERATION.fetch_add(1, Ordering::AcqRel);
    for instance in visible_instances(CLEAR_UUID).await {
        render_clear(&instance, None).await;
    }
    refresh_scene_keys().await;
}

async fn clear_all(button: &Instance) {
    let mut cleared = 0;
    for instance in visible_instances(SCENE_UUID).await {
        if clear_scene(&instance).await {
            cleared += 1;
        }
    }
    println!("Clear scene: erased all {cleared} scene(s)");
    set_armed_without_timeout(false).await;
    render_clear(button, Some("ALL cleared")).await;
    tokio::time::sleep(Duration::from_millis(CLEAR_ALL_FLASH_MS)).await;
    render_clear(button, None).await;
}

struct ClearAction;

#[async_trait]
impl Action for ClearAction {
    const UUID: ActionUuid = CLEAR_UUID;
    type Settings = ClearSettings;

    async fn will_appear(&self, instance: &Instance, _: &Self::Settings) -> OpenActionResult<()> {
        render_clear(instance, None).await;
        Ok(())
    }

    async fn will_disappear(&self, instance: &Instance, _: &Self::Settings) -> OpenActionResult<()> {
        PRESSES.lock().await.remove(&instance.instance_id);
        if visible_instances(CLEAR_UUID).await.is_empty() {
            // With no Clear key on screen there is no way to unfold the keys,
            // or to see or cancel the armed state.
            if is_collapsed() {
                set_collapsed(false, false).await;
            } else if CLEAR_ARMED.load(Ordering::Acquire) {
                set_armed_without_timeout(false).await;
            }
        }
        Ok(())
    }

    async fn key_down(&self, instance: &Instance, _: &Self::Settings) -> OpenActionResult<()> {
        if is_collapsed() {
            return Ok(());
        }
        let id = instance.instance_id.clone();
        let started = begin_press(&id).await;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(CLEAR_ALL_HOLD_MS)).await;
            if consume_hold(&id, started).await {
                if let Some(button) = get_instance(id).await {
                    clear_all(&button).await;
                }
            }
        });
        Ok(())
    }

    async fn key_up(&self, instance: &Instance, _: &Self::Settings) -> OpenActionResult<()> {
        let press = PRESSES.lock().await.remove(&instance.instance_id);
        if is_collapsed() {
            // Folded: a tap only unfolds; it never arms or clears.
            set_collapsed(false, true).await;
            return Ok(());
        }
        if matches!(press, Some(Press { consumed: true, .. })) {
            return Ok(());
        }
        // While a scene key is picking windows, this key only backs out of that.
        if cancel_selection().await {
            println!("Clear scene: picking cancelled");
            return Ok(());
        }
        set_armed(!CLEAR_ARMED.load(Ordering::Acquire)).await;
        Ok(())
    }
}

// ---------------------------------------------------------------- collapse key

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct CollapseSettings {
    /// What this key last set, so it comes back after a page switch or a
    /// restart. `None` until the key has been pressed once.
    collapsed: Option<bool>,
}

/// The Collapse key is blank while folded: the Clear key is the way back.
async fn render_collapse(instance: &Instance) {
    let image = if is_collapsed() {
        BLANK.to_string()
    } else {
        key_image(COLLAPSE_ICON, "Collapse", "scenes", Face::Normal)
    };
    let _ = instance.set_image(Some(image), None).await;
}

/// Fold the keys down to the Clear key, or unfold them. With `persist`, the
/// state is saved on every visible Collapse key so it survives a page switch
/// or a restart (an unfold from the Clear key is saved the same way, so the
/// Collapse key can't fold them again on its next appearance).
async fn set_collapsed(collapsed: bool, persist: bool) {
    if COLLAPSED.swap(collapsed, Ordering::AcqRel) != collapsed {
        println!("Collapse scenes: {}", if collapsed { "folded down to the Clear key" } else { "unfolded" });
        if collapsed {
            // Whatever was in progress on the keys ends when they vanish.
            PRESSES.lock().await.clear();
            cancel_selection().await;
        }
        // Disarms a pending clear, and redraws the Scene and Clear keys.
        set_armed_without_timeout(false).await;
    }
    for instance in visible_instances(COLLAPSE_UUID).await {
        render_collapse(&instance).await;
        if persist {
            let settings = CollapseSettings { collapsed: Some(collapsed) };
            if let Err(e) = instance.set_settings(&settings).await {
                eprintln!("Collapse scenes: failed to save state on {}: {e}", instance.instance_id);
            }
        }
    }
}

struct CollapseAction;

#[async_trait]
impl Action for CollapseAction {
    const UUID: ActionUuid = COLLAPSE_UUID;
    type Settings = CollapseSettings;

    async fn will_appear(&self, instance: &Instance, settings: &Self::Settings) -> OpenActionResult<()> {
        if let Some(collapsed) = settings.collapsed {
            set_collapsed(collapsed, false).await;
        }
        // The host may not list this key as visible yet, so draw it directly too.
        render_collapse(instance).await;
        Ok(())
    }

    async fn will_disappear(&self, _: &Instance, _: &Self::Settings) -> OpenActionResult<()> {
        // The last Collapse key leaving unfolds the keys, as in Stream Mixer.
        // Its settings fold them again when it comes back.
        if visible_instances(Self::UUID).await.is_empty() {
            set_collapsed(false, false).await;
        }
        Ok(())
    }

    async fn did_receive_settings(&self, instance: &Instance, settings: &Self::Settings) -> OpenActionResult<()> {
        if let Some(collapsed) = settings.collapsed {
            set_collapsed(collapsed, false).await;
        }
        render_collapse(instance).await;
        Ok(())
    }

    async fn key_up(&self, instance: &Instance, _: &Self::Settings) -> OpenActionResult<()> {
        if is_collapsed() {
            // Blank while folded; the Clear key is the way back.
            return Ok(());
        }
        if visible_instances(CLEAR_UUID).await.is_empty() {
            // With no Clear key on screen there'd be no key left to unfold with.
            println!("Collapse scenes: no Clear Scene key on screen to fold down to");
            let _ = instance.show_alert().await;
            return Ok(());
        }
        set_collapsed(true, true).await;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> OpenActionResult<()> {
    println!("Starting Scene Switcher plugin");
    // Connect and create the virtual keyboard now, so the first pop-out is not delayed.
    tokio::spawn(async {
        if let Err(e) = with_engine(|engine| engine.warm_up()).await {
            eprintln!("Scene Switcher: not ready yet ({e}); will retry on first use");
        }
    });
    register_action(SceneAction).await;
    register_action(ClearAction).await;
    register_action(CollapseAction).await;
    run(std::env::args().collect()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn key_image_escapes_labels() {
        let uri = key_image(SCENE_ICON, "a<b&c", "1 item", Face::Normal);
        assert!(uri.starts_with("data:image/svg+xml;base64,"));
    }
}
