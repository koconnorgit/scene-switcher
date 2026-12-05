//! Capturing and recalling whole scenes. Holds the connections that are worth
//! keeping open between operations (KWin, the virtual keyboard).

use crate::audio::{self, SavedStream, Stream, StreamLevel};
use crate::browser::{self, Browser, Tab};
use crate::homes::Homes;
use crate::keys::Keyboard;
use crate::kwin::{KWin, LiveWindow, SelectionPanel};
use crate::pip::{is_pip_window, Pip, PIP_TITLE};
use crate::scene::{self, SavedAudio, SavedPip, SavedTab, SavedWindow, Scene, Targets};
use anyhow::{anyhow, bail, Result};
use serde_json::json;

pub struct Engine {
    kwin: KWin,
    keyboard: Option<Keyboard>,
    selection: Option<Selection>,
}

/// What is open right now and could be put in a scene.
pub struct Inventory {
    pub windows: Vec<LiveWindow>,
    pub tabs: Vec<Tab>,
    pub browser_connected: bool,
}

pub struct Captured {
    pub scene: Scene,
    /// Targets that could not be stored, e.g. because they are not open.
    pub skipped: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub windows: usize,
    pub videos: usize,
    pub audio: usize,
    /// Tabs moved back into the browser window the scene has them in.
    pub tabs: usize,
    /// Windows now standing in for saved windows that had been closed. The
    /// caller should [`Scene::rebind`] its copy of the scene to them.
    pub adopted: Vec<Adopted>,
    /// How long each part of the recall took, in the order they ran.
    pub timings: Vec<(&'static str, std::time::Duration)>,
    /// What was done to popped-out videos, step by step.
    pub pip_log: Vec<String>,
    /// Parts of the scene that are not open right now.
    pub skipped: Vec<String>,
    /// Parts that are open but could not be restored.
    pub problems: Vec<String>,
}

/// Saved window `slot` of the scene is now the window with this id.
#[derive(Debug, Clone)]
pub struct Adopted {
    pub slot: usize,
    pub id: String,
}

impl Report {
    /// Note that the part of the recall called `step` ran from `since` until now.
    fn timed(&mut self, step: &'static str, since: &mut std::time::Instant) {
        self.timings.push((step, since.elapsed()));
        *since = std::time::Instant::now();
    }

    /// The timings as text, e.g. `videos 2100 ms, windows 12 ms`.
    pub fn timing_summary(&self) -> String {
        let parts: Vec<String> =
            self.timings.iter().map(|(step, took)| format!("{step} {} ms", took.as_millis())).collect();
        parts.join(", ")
    }

    pub fn restored(&self) -> usize {
        self.windows + self.videos + self.audio + self.tabs
    }
}

impl Engine {
    pub fn new() -> Result<Self> {
        Ok(Self { kwin: KWin::connect()?, keyboard: None, selection: None })
    }

    /// Create the virtual keyboard ahead of time, so the first pop-out
    /// doesn't wait for the desktop to notice it.
    pub fn warm_up(&mut self) -> Result<()> {
        if self.keyboard.is_none() {
            self.keyboard = Some(Keyboard::new()?);
        }
        Ok(())
    }

    pub fn inventory(&mut self) -> Result<Inventory> {
        let windows =
            self.kwin.snapshot()?.windows.into_iter().filter(|w| !is_pip_window(w)).collect();
        let mut browsers = browser::connect_all();
        let tabs = browser::list_tabs(&mut browsers).unwrap_or_default();
        Ok(Inventory { windows, tabs, browser_connected: !browsers.is_empty() })
    }

    /// Store the current state of every target that is open.
    pub fn capture(&mut self, name: &str, targets: &Targets) -> Result<Captured> {
        let mut skipped = Vec::new();
        let mut browsers = browser::connect_all();
        let live_tabs =
            if browsers.is_empty() { Vec::new() } else { browser::list_tabs(&mut browsers)? };
        let browser_pids: Vec<i64> = browsers.iter().map(|b| b.pid).collect();
        // Levels are read before anything is touched, so they are what you hear now.
        let streams = audio::list_streams().unwrap_or_else(|e| {
            skipped.push(format!("audio levels ({e})"));
            Vec::new()
        });

        let urls: Vec<&str> = targets.tabs.iter().map(|t| t.url.as_str()).collect();
        let matched = scene::match_tabs(&urls, &live_tabs);
        // Which window holds each tab, so that recall can put it back there.
        // An OpenDeck Link too old to say fails on the first ask; then the
        // tabs are stored without it, as they used to be.
        let mut homes = Homes::load();
        let mut tab_homes: Vec<Option<String>> = Vec::new();
        let mut can_ask = true;
        for tab in matched.iter().map(|i| i.map(|i| &live_tabs[i])) {
            let home = tab.filter(|_| can_ask).and_then(|tab| {
                let asked =
                    homes.desktop_window(&mut self.kwin, &mut browsers, tab.browser, tab.window_id);
                can_ask = asked.is_ok();
                asked.ok().flatten()
            });
            tab_homes.push(home);
        }

        let mut tabs = Vec::new();
        let mut tab_audio = Vec::new();
        {
            let mut pip = Pip::new(&mut self.kwin, &mut browsers, &mut self.keyboard);
            for ((target, live_index), home) in targets.tabs.iter().zip(&matched).zip(tab_homes) {
                let Some(tab) = live_index.map(|i| &live_tabs[i]) else {
                    skipped.push(format!("tab not open: {}", label(&target.title, &target.url)));
                    continue;
                };
                let stream = audio::for_tab(&streams, browser_pids[tab.browser], &tab.title)
                    .first()
                    .map(|s| s.level);
                if let Some(stream) = stream {
                    tab_audio.push(SavedAudio {
                        url: tab.url.clone(),
                        title: tab.title.clone(),
                        stream,
                        tab_muted: tab.muted,
                    });
                }
                let window = pip.status(tab)?;
                tabs.push(SavedTab {
                    url: tab.url.clone(),
                    title: tab.title.clone(),
                    active: tab.active,
                    pip: window.map(|w| SavedPip {
                        x: w.x,
                        y: w.y,
                        width: w.width,
                        height: w.height,
                        output: w.output,
                    }),
                    index: home.as_ref().and(tab.index),
                    home,
                });
            }
        }

        // Taken after the tabs: identifying a pop-out can recreate its window.
        // Pop-outs themselves are stored with their tab, never as plain windows.
        let snap = self.kwin.snapshot()?;
        let candidates: Vec<LiveWindow> =
            snap.windows.iter().filter(|w| !is_pip_window(w)).cloned().collect();
        let resolved = scene::resolve_windows(&targets.windows, &candidates);
        let mut windows = Vec::new();
        let mut apps_with_audio = Vec::new();
        for (target, live_index) in targets.windows.iter().zip(&resolved) {
            let Some(w) = live_index.map(|i| &candidates[i]) else {
                skipped.push(format!("window not open: {}", label(&target.caption, &target.class)));
                continue;
            };
            // A browser's audio belongs to its tabs, and an app with several
            // windows has its audio stored once.
            let own_audio = if browser_pids.contains(&w.pid) || apps_with_audio.contains(&w.pid) {
                Vec::new()
            } else {
                apps_with_audio.push(w.pid);
                audio::owned_by(&streams, w.pid)
                    .into_iter()
                    .map(|s| SavedStream { name: s.name.clone(), level: s.level })
                    .collect()
            };
            windows.push(SavedWindow::from_live(w, own_audio));
        }

        if windows.is_empty() && tabs.is_empty() {
            bail!("none of the chosen windows or tabs are open");
        }
        let scene =
            Scene { name: name.into(), outputs: snap.outputs, windows, tabs, audio: tab_audio };
        Ok(Captured { scene, skipped })
    }

    /// Put everything in the scene that is currently open back the way it was stored.
    pub fn recall(&mut self, scene: &Scene) -> Result<Report> {
        let mut report = Report::default();
        let mut pip_placements = Vec::new();

        if !scene.tabs.is_empty() || !scene.audio.is_empty() {
            let mut browsers = browser::connect_all();
            if browsers.is_empty() {
                report.problems.push("Firefox is not connected, so tabs were left alone".into());
            } else {
                self.recall_tabs(scene, &mut browsers, &mut report, &mut pip_placements)?;
            }
        }

        let mut clock = std::time::Instant::now();
        let mut snap = self.kwin.snapshot()?;
        // Pop-out windows are placed through their tab. They share the
        // browser's window class, so left in they could be mistaken for one of
        // its ordinary windows and have that window's placement applied.
        snap.windows.retain(|w| !is_pip_window(w));
        let mut pairs = scene.pair_windows(&snap.windows);
        // A window opened to hold the scene's tabs again stands in for the
        // closed one they were stored in.
        for adopted in &report.adopted {
            let live = snap.windows.iter().position(|w| w.id == adopted.id);
            if let (Some(None), Some(j)) = (pairs.get(adopted.slot), live) {
                if !pairs.contains(&Some(j)) {
                    pairs[adopted.slot] = Some(j);
                }
            }
        }
        let mut placements = scene.plan(&snap, &pairs);
        report.windows = placements.len();
        placements.extend(
            pip_placements.into_iter().map(|(pip, id)| scene.pip_placement(pip, id, &snap.outputs)),
        );
        for r in self.kwin.apply(&placements)?.iter().filter(|r| !r.ok) {
            report.problems.push(format!(
                "window {}: {}",
                r.id,
                r.error.as_deref().unwrap_or("unknown error")
            ));
        }

        report.timed("windows", &mut clock);

        let wants_audio = scene.windows.iter().any(|w| !w.audio.is_empty());
        let streams = if wants_audio { self.streams(&mut report) } else { Vec::new() };
        for (saved, pair) in scene.windows.iter().zip(&pairs) {
            let Some(j) = *pair else {
                report.skipped.push(format!("window not open: {}", label(&saved.caption, &saved.class)));
                continue;
            };
            let live = audio::owned_by(&streams, snap.windows[j].pid);
            for (want, stream) in audio::pair_saved(&saved.audio, &live) {
                self.set_level(stream, want.level, &mut report);
            }
        }
        report.timed("window audio", &mut clock);
        Ok(report)
    }

    fn recall_tabs<'s>(
        &mut self,
        scene: &'s Scene,
        browsers: &mut [browser::Browser],
        report: &mut Report,
        pip_placements: &mut Vec<(&'s SavedPip, String)>,
    ) -> Result<()> {
        let mut clock = std::time::Instant::now();
        let mut live = browser::list_tabs(browsers)?;
        let pids: Vec<i64> = browsers.iter().map(|b| b.pid).collect();
        let level_of = |streams: &[Stream], tab: &Tab| -> Option<StreamLevel> {
            audio::for_tab(streams, pids[tab.browser], &tab.title).first().map(|s| s.level)
        };

        // Video state. Levels are noted first: moving a video in or out of its
        // tab must never change how loud it is.
        let urls: Vec<&str> = scene.tabs.iter().map(|t| t.url.as_str()).collect();
        let matched = scene::match_tabs(&urls, &live);
        let streams_before = self.streams(report);
        crate::pip::take_log();
        report.timed("reading tabs and levels", &mut clock);

        // Videos before tabs are moved: Firefox ignores the pop-out shortcut on
        // a tab for a while after the tab has changed windows (measured
        // 2026-12-05, about half a second and sometimes more).
        let mut popped: Vec<Option<String>> = vec![None; scene.tabs.len()];
        for (n, (saved, live_index)) in scene.tabs.iter().zip(&matched).enumerate() {
            let Some(tab) = live_index.map(|i| &live[i]) else {
                report.skipped.push(format!("tab not open: {}", label(&saved.title, &saved.url)));
                continue;
            };
            match Pip::new(&mut self.kwin, browsers, &mut self.keyboard).ensure(tab, saved.pip.is_some()) {
                Ok(window) => {
                    popped[n] = window;
                    report.videos += 1;
                }
                Err(e) => report.problems.push(format!("{}: {e}", saved.title)),
            }
        }
        report.timed("videos", &mut clock);

        let was_in: Vec<i64> = live.iter().map(|t| t.window_id).collect();
        self.rehome_tabs(scene, browsers, &mut live, &matched, report);
        // A pop-out is expected to stay with its tab through the move. If one
        // didn't, it is popped out again here, the slow way.
        for (n, (saved, live_index)) in scene.tabs.iter().zip(&matched).enumerate() {
            let Some(i) = *live_index else { continue };
            if live[i].window_id == was_in[i] || saved.pip.is_none() || popped[n].is_none() {
                continue;
            }
            match Pip::new(&mut self.kwin, browsers, &mut self.keyboard).ensure(&live[i], true) {
                Ok(window) => popped[n] = window,
                Err(e) => {
                    popped[n] = None;
                    report.problems.push(format!("{}: {e}", saved.title));
                }
            }
        }
        for (saved, window) in scene.tabs.iter().zip(popped) {
            if let (Some(pip), Some(window)) = (&saved.pip, window) {
                pip_placements.push((pip, window));
            }
        }
        report.pip_log = crate::pip::take_log();
        report.timed("moving tabs", &mut clock);
        // Popping videos in and out flips through tabs; finish on the ones the scene shows.
        for (saved, live_index) in scene.tabs.iter().zip(&matched) {
            if let (true, Some(i)) = (saved.active, live_index) {
                let tab = &live[*i];
                browsers[tab.browser].request("activate_tab", json!({ "tab_id": tab.id }))?;
            }
        }
        if !streams_before.is_empty() {
            let streams_after = self.streams(report);
            for tab in matched.iter().flatten().map(|i| &live[*i]) {
                let Some(before) = level_of(&streams_before, tab) else { continue };
                for s in audio::for_tab(&streams_after, pids[tab.browser], &tab.title) {
                    // Putting a level back is not part of the scene, so it isn't counted.
                    if s.level != before {
                        if let Err(e) = audio::set_level(s.index, before) {
                            report.problems.push(format!("audio for {}: {e}", s.name));
                        }
                    }
                }
            }
        }

        report.timed("showing tabs and keeping levels", &mut clock);

        // Audio levels the scene stores for tabs.
        let urls: Vec<&str> = scene.audio.iter().map(|a| a.url.as_str()).collect();
        let matched = scene::match_tabs(&urls, &live);
        for (saved, live_index) in scene.audio.iter().zip(&matched) {
            // A tab that isn't open was already reported by the video pass, if it is in both.
            let Some(tab) = live_index.map(|i| &live[i]) else {
                if !scene.tabs.iter().any(|t| t.url == saved.url) {
                    report.skipped.push(format!("tab not open: {}", label(&saved.title, &saved.url)));
                }
                continue;
            };
            if tab.muted != saved.tab_muted {
                browsers[tab.browser]
                    .request("set_muted", json!({ "tab_id": tab.id, "muted": saved.tab_muted }))?;
            }
            let streams = self.streams(report);
            let mine = audio::for_tab(&streams, pids[tab.browser], &tab.title);
            if mine.is_empty() {
                report.skipped.push(format!("not playing audio: {}", saved.title));
            }
            for s in mine {
                self.set_level(s, saved.stream, report);
            }
        }
        report.timed("tab audio", &mut clock);
        Ok(())
    }

    /// Move the scene's tabs back into the browser windows that held them.
    /// `matched[i]` is the open tab (in `live`) that is the scene's tab `i`.
    ///
    /// A tab whose window has been closed gets a new window, which then
    /// stands in for the closed one: the one case where a closed window is
    /// replaced (see `scene::pair`). It is only done for a window the scene
    /// stores and whose browser is still the same process, so that the
    /// window is known to be closed rather than merely unrecognised.
    fn rehome_tabs(
        &mut self,
        scene: &Scene,
        browsers: &mut [Browser],
        live: &mut [Tab],
        matched: &[Option<usize>],
        report: &mut Report,
    ) {
        let mut order: Vec<(usize, usize)> = scene
            .tabs
            .iter()
            .zip(matched)
            .enumerate()
            .filter_map(|(i, (tab, open))| tab.home.as_ref().and(*open).map(|j| (i, j)))
            .collect();
        if order.is_empty() {
            return;
        }
        // Left to right, so that each lands where it was among the others.
        order.sort_by_key(|&(i, _)| scene.tabs[i].index.unwrap_or(i64::MAX));

        let windows: Vec<LiveWindow> = match self.kwin.snapshot() {
            Ok(snap) => snap.windows.into_iter().filter(|w| !is_pip_window(w)).collect(),
            Err(e) => return report.problems.push(format!("moving tabs: {e}")),
        };
        let pairs = scene.pair_windows(&windows);
        let mut homes = Homes::load();
        let mut opened = false;

        for (i, j) in order {
            let saved = &scene.tabs[i];
            let home = saved.home.as_deref().unwrap_or_default();
            let (b, tab_id, from) = (live[j].browser, live[j].id, live[j].window_id);
            let slot = scene.windows.iter().position(|w| w.id.as_deref() == Some(home));
            // The open window the tab belongs in.
            let target = match slot {
                Some(s) => report
                    .adopted
                    .iter()
                    .find(|a| a.slot == s)
                    .map(|a| a.id.clone())
                    .or_else(|| pairs[s].map(|k| windows[k].id.clone())),
                None => windows.iter().find(|w| w.id == home).map(|w| w.id.clone()),
            };

            let outcome = (|| -> Result<()> {
                let current = homes.desktop_window(&mut self.kwin, browsers, b, from)?;
                if let Some(target) = target {
                    if current.as_deref() == Some(target.as_str()) {
                        return Ok(());
                    }
                    // Not found among this browser's windows: it is another browser's.
                    let Some(to) = homes.browser_window(&mut self.kwin, browsers, live, b, &target)?
                    else {
                        return Ok(());
                    };
                    let room = live.iter().filter(|t| t.browser == b && t.window_id == to).count();
                    let index = saved.index.map_or(-1, |at| at.min(room as i64));
                    browsers[b].request(
                        "move_tab",
                        json!({ "tab_id": tab_id, "window_id": to, "index": index }),
                    )?;
                    live[j].window_id = to;
                    live[j].active = false;
                    report.tabs += 1;
                    return Ok(());
                }

                // Its window is gone. Without a stored window there is no
                // saying where a new one would go, so the tab stays put.
                let Some(s) = slot else { return Ok(()) };
                if scene.windows[s].pid != Some(browsers[b].pid) {
                    return Ok(());
                }
                // A window holding nothing but tabs bound for the closed one
                // (the one opened on an earlier recall, say) already is what a
                // new window would be.
                let bound_here = |k: usize| {
                    scene.tabs.iter().zip(matched).any(|(t, open)| *open == Some(k) && t.home.as_deref() == Some(home))
                };
                let only_these = live
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.browser == b && t.window_id == from)
                    .all(|(k, _)| bound_here(k));
                let spoken_for = |id: &str| {
                    pairs.iter().flatten().any(|&k| windows[k].id == id)
                        || report.adopted.iter().any(|a| a.id == id)
                };
                let id = match current {
                    Some(id) if only_these && !spoken_for(&id) => id,
                    _ => {
                        let reply = browsers[b].request("open_window", json!({ "tab_id": tab_id }))?;
                        let to = reply["window_id"]
                            .as_i64()
                            .ok_or_else(|| anyhow!("Firefox did not say which window it opened"))?;
                        live[j].window_id = to;
                        live[j].active = true;
                        report.tabs += 1;
                        opened = true;
                        homes
                            .desktop_window(&mut self.kwin, browsers, b, to)?
                            .ok_or_else(|| anyhow!("could not find the window opened for it"))?
                    }
                };
                report.adopted.push(Adopted { slot: s, id });
                Ok(())
            })();
            if let Err(e) = outcome {
                report.problems.push(format!("moving tab {}: {e}", label(&saved.title, &saved.url)));
            }
        }

        // A new window takes focus; give it back.
        if let (true, Some(active)) = (opened, windows.iter().find(|w| w.active)) {
            let _ = self.kwin.activate(&active.id);
        }
    }

    fn streams(&self, report: &mut Report) -> Vec<Stream> {
        audio::list_streams().unwrap_or_else(|e| {
            let problem = format!("audio levels: {e}");
            if !report.problems.contains(&problem) {
                report.problems.push(problem);
            }
            Vec::new()
        })
    }

    fn set_level(&self, stream: &Stream, level: StreamLevel, report: &mut Report) {
        if stream.level != level {
            if let Err(e) = audio::set_level(stream.index, level) {
                report.problems.push(format!("audio for {}: {e}", stream.name));
                return;
            }
        }
        report.audio += 1;
    }
}

/// A name for messages: the title if there is one, else the fallback.
fn label<'a>(title: &'a str, fallback: &'a str) -> &'a str {
    if title.is_empty() { fallback } else { title }
}

// ---------------------------------------------------------------- selection mode

/// Selection mode in progress: the user is picking windows by activating them.
struct Selection {
    handle: String,
    /// The desktop as it was when selection started, to put back afterwards.
    before: crate::kwin::Snapshot,
    /// Window ids picked so far, in the order they were picked.
    selected: Vec<String>,
    /// Whether the on-screen panel is showing the selection.
    panel: bool,
}

pub struct SelectionStatus {
    pub count: usize,
    /// What changed since the last poll, e.g. "Added Dolphin", for display.
    pub changes: Vec<String>,
}

impl Engine {
    /// Enter selection mode, starting from the windows `targets` already
    /// covers. `title` heads the on-screen panel that lists the selection, and
    /// `how_to_finish` is its last line (how depends on who is asking).
    pub fn begin_selection(&mut self, targets: &Targets, title: &str, how_to_finish: &str) -> Result<usize> {
        self.cancel_selection()?;
        let before = self.kwin.snapshot()?;
        let plain: Vec<LiveWindow> =
            before.windows.iter().filter(|w| !is_pip_window(w)).cloned().collect();
        let mut selected: Vec<String> = scene::resolve_windows(&targets.windows, &plain)
            .into_iter()
            .flatten()
            .map(|i| plain[i].id.clone())
            .collect();

        // A chosen tab is shown as selected through its pop-out, where we know
        // it. Known pop-outs are also named in the panel after their tab.
        let mut browsers = browser::connect_all();
        let browser_pids: Vec<i64> = browsers.iter().map(|b| b.pid).collect();
        let mut pip_names = std::collections::HashMap::new();
        if !browsers.is_empty() {
            let live = browser::list_tabs(&mut browsers).unwrap_or_default();
            let urls: Vec<&str> = targets.tabs.iter().map(|t| t.url.as_str()).collect();
            let matched = scene::match_tabs(&urls, &live);
            let mut pip = Pip::new(&mut self.kwin, &mut browsers, &mut self.keyboard);
            for (i, tab) in live.iter().enumerate() {
                let chosen = matched.contains(&Some(i));
                // Only tabs that could have a pop-out are worth asking about.
                if !(chosen || tab.audible) {
                    continue;
                }
                if let Some(window) = pip.known(tab)? {
                    pip_names.insert(window.id.clone(), tab.title.clone());
                    if chosen {
                        selected.push(window.id);
                    }
                }
            }
        }

        let minimized: Vec<String> =
            before.windows.iter().filter(|w| w.minimized).map(|w| w.id.clone()).collect();
        let panel = SelectionPanel {
            title: format!("{title}: selecting windows"),
            hint: vec![
                "Click a window or its taskbar entry to add or remove it.".to_string(),
                how_to_finish.to_string(),
            ],
            browser_pids,
            pip_title: PIP_TITLE.to_string(),
            pip_names,
        };
        let (handle, panel) = self.kwin.start_selecting(&selected, &minimized, &panel)?;
        let count = selected.len();
        self.selection = Some(Selection { handle, before, selected, panel });
        Ok(count)
    }

    /// Take in what the user has picked since the last call. `None` when not selecting.
    pub fn poll_selection(&mut self) -> Option<SelectionStatus> {
        let selection = self.selection.as_mut()?;
        let mut changes = Vec::new();
        for event in self.kwin.drain_events() {
            let Some(id) = event["id"].as_str() else { continue };
            let on = event["on"].as_bool().unwrap_or(false);
            selection.selected.retain(|s| s != id);
            if on {
                selection.selected.push(id.to_string());
            }
            let name = label(event["caption"].as_str().unwrap_or(""), event["class"].as_str().unwrap_or("window"));
            changes.push(format!("{} {name}", if on { "Added" } else { "Removed" }));
        }
        let count = selection.selected.len();
        // Without the panel, a passing message is the only on-screen confirmation.
        if let (Some(last), false) = (changes.last(), selection.panel) {
            self.kwin.show_message(&format!("{last} — {count} selected"));
        }
        Some(SelectionStatus { count, changes })
    }

    /// Leave selection mode without keeping what was picked.
    pub fn cancel_selection(&mut self) -> Result<()> {
        match self.selection.take() {
            Some(selection) => self.kwin.stop_selecting(&selection.handle, &selection.before),
            None => Ok(()),
        }
    }

    /// Leave selection mode and turn the picked windows into targets.
    ///
    /// A picked browser window brings along its tabs that are playing audio,
    /// and a picked pop-out stands for the tab it belongs to.
    pub fn finish_selection(&mut self) -> Result<Targets> {
        self.poll_selection();
        let Some(selection) = self.selection.take() else { bail!("not selecting") };
        self.kwin.stop_selecting(&selection.handle, &selection.before)?;

        let snap = self.kwin.snapshot()?;
        let mut browsers = browser::connect_all();
        let tabs = browser::list_tabs(&mut browsers).unwrap_or_default();
        let browser_of = |pid: i64| browsers.iter().position(|b| b.pid == pid);

        let mut targets = Targets::default();
        let add_tab = |targets: &mut Targets, tab: &Tab| {
            let target = scene::TabTarget { url: tab.url.clone(), title: tab.title.clone() };
            if !targets.tabs.contains(&target) {
                targets.tabs.push(target);
            }
        };
        let mut popouts: Vec<(usize, LiveWindow)> = Vec::new();
        for id in &selection.selected {
            let Some(w) = snap.windows.iter().find(|w| &w.id == id) else { continue };
            let browser = browser_of(w.pid);
            if is_pip_window(w) {
                popouts.extend(browser.map(|b| (b, w.clone())));
                continue;
            }
            targets.windows.push(scene::WindowTarget::of(w));
            // The browser window is recognised by its title, which leads with its showing tab's.
            let showing = tabs.iter().find(|t| {
                Some(t.browser) == browser && t.active && !t.title.is_empty() && w.caption.starts_with(&t.title)
            });
            if let Some(showing) = showing {
                for tab in tabs.iter().filter(|t| {
                    t.browser == showing.browser && t.window_id == showing.window_id && t.audible
                }) {
                    add_tab(&mut targets, tab);
                }
            }
        }

        // Find the tab behind each picked pop-out among the tabs playing audio.
        if !popouts.is_empty() {
            let mut pip = Pip::new(&mut self.kwin, &mut browsers, &mut self.keyboard);
            for tab in tabs.iter().filter(|t| t.audible) {
                if popouts.is_empty() {
                    break;
                }
                if !popouts.iter().any(|(b, _)| *b == tab.browser) {
                    continue;
                }
                let Some(found) = pip.status(tab)? else { continue };
                // Identifying a pop-out can recreate it under a new id in the same place.
                let near = |a: f64, b: f64| (a - b).abs() < 3.0;
                let hit = popouts.iter().position(|(b, w)| {
                    *b == tab.browser
                        && (w.id == found.id
                            || (near(w.x, found.x) && near(w.y, found.y) && near(w.width, found.width)))
                });
                if let Some(i) = hit {
                    popouts.remove(i);
                    add_tab(&mut targets, tab);
                }
            }
        }
        Ok(targets)
    }
}
