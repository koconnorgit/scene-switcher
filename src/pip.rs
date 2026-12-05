//! Picture-in-Picture control. Firefox offers no API for this, so a video is
//! popped out by focusing its tab and pressing the built-in shortcut, and
//! popped back in by closing the pop-out window.
//!
//! Pop-out windows carry no hint of which tab they belong to. We remember the
//! ones we created ("claims"); for any others we find out by pressing the
//! shortcut and watching whether a pop-out appears or disappears.

use crate::browser::{Browser, Tab};
use crate::browser::runtime_dir;
use crate::keys::Keyboard;
use crate::kwin::{KWin, LiveWindow, Placement, Snapshot};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// How long a key press is given to change the set of pop-outs.
const SETTLE: Duration = Duration::from_secs(3);
/// The same when another press follows if nothing happens. A pop-out shows
/// up within about 70 ms of a press that works.
const QUICK: Duration = Duration::from_millis(500);
/// How many presses a video gets to pop out.
const PRESSES: u32 = 6;

/// Title Firefox gives its pop-out windows (English locale).
pub const PIP_TITLE: &str = "Picture-in-Picture";

/// What was done to pop-outs since [`take_log`] was last called, for
/// working out afterwards why a recall was slow.
static LOG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn note(line: String) {
    if let Ok(mut log) = LOG.lock() {
        log.push(line);
    }
}

pub fn take_log() -> Vec<String> {
    LOG.lock().map(|mut log| std::mem::take(&mut *log)).unwrap_or_default()
}

#[derive(Debug, Serialize, Deserialize)]
struct Claim {
    window: String,
    browser: String,
    tab: i64,
}

#[derive(Debug)]
enum Toggle {
    Appeared(String),
    Vanished(String),
    NoChange,
}

pub struct Pip<'a> {
    kwin: &'a mut KWin,
    browsers: &'a mut [Browser],
    keyboard: &'a mut Option<Keyboard>,
    claims: Vec<Claim>,
    counter: u32,
}

/// Is this a pop-out window belonging to the Firefox process `pid`?
fn is_pip(w: &LiveWindow, pid: i64) -> bool {
    is_pip_window(w) && w.pid == pid
}

/// Is this any Firefox's pop-out window?
pub fn is_pip_window(w: &LiveWindow) -> bool {
    w.caption == PIP_TITLE
}

fn pip_ids(snap: &Snapshot, pid: i64) -> HashSet<String> {
    snap.windows.iter().filter(|w| is_pip(w, pid)).map(|w| w.id.clone()).collect()
}

pub(crate) fn wait_for<T>(
    kwin: &mut KWin,
    timeout: Duration,
    mut check: impl FnMut(&Snapshot) -> Option<T>,
) -> Result<Option<T>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(found) = check(&kwin.snapshot()?) {
            return Ok(Some(found));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

impl<'a> Pip<'a> {
    /// `keyboard` is created on first use and left in place for the caller to reuse.
    pub fn new(
        kwin: &'a mut KWin,
        browsers: &'a mut [Browser],
        keyboard: &'a mut Option<Keyboard>,
    ) -> Self {
        let claims = std::fs::read_to_string(runtime_dir().join("pip.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self { kwin, browsers, keyboard, claims, counter: 0 }
    }

    /// Make the tab's video popped out (or not). Returns the pop-out window id.
    pub fn ensure(&mut self, tab: &Tab, want: bool) -> Result<Option<String>> {
        let (mine, unclaimed) = self.lookup(tab)?;
        note(format!(
            "'{}': want {}, {}, {} unclaimed",
            tab.title,
            if want { "out" } else { "in" },
            if mine.is_some() { "known pop-out" } else { "no known pop-out" },
            unclaimed.len()
        ));
        match (mine, want) {
            (Some(w), true) => Ok(Some(w.id)),
            (Some(w), false) => {
                self.close(&w.id)?;
                Ok(None)
            }
            // Every pop-out is accounted for, so this tab can't have one.
            (None, false) if unclaimed.is_empty() => Ok(None),
            (None, false) => {
                if let Toggle::Appeared(id) = self.toggle(tab, SETTLE)? {
                    self.close(&id)?;
                }
                Ok(None)
            }
            (None, true) => {
                // Firefox ignores the shortcut on a tab for a while after the
                // tab has changed windows (measured 2026-12-05: the press right
                // after a move did nothing every time, one 3 s later worked),
                // and a press is now and then lost while the desktop is in use.
                // So a press that does nothing is soon followed by another.
                let mut outcome = self.toggle(tab, QUICK)?;
                for _ in 1..PRESSES {
                    if !matches!(outcome, Toggle::NoChange) {
                        break;
                    }
                    outcome = self.toggle(tab, QUICK)?;
                }
                if matches!(outcome, Toggle::Vanished(_)) {
                    // It was already popped out by hand, so pop it out again
                    // to learn its window.
                    outcome = self.toggle(tab, SETTLE)?;
                }
                match outcome {
                    Toggle::Appeared(id) => {
                        self.claim(tab, &id);
                        Ok(Some(id))
                    }
                    _ => bail!("no video popped out of '{}'", tab.title),
                }
            }
        }
    }

    /// The tab's pop-out window, if it has one. Keeps the pop-out where it is,
    /// though identifying one opened by hand makes it blink.
    pub fn status(&mut self, tab: &Tab) -> Result<Option<LiveWindow>> {
        let (mine, unclaimed) = self.lookup(tab)?;
        if mine.is_some() || unclaimed.is_empty() {
            return Ok(mine);
        }
        match self.toggle(tab, SETTLE)? {
            Toggle::NoChange => Ok(None),
            Toggle::Appeared(id) => {
                self.close(&id)?;
                Ok(None)
            }
            Toggle::Vanished(old) => {
                let was = unclaimed
                    .into_iter()
                    .find(|w| w.id == old)
                    .ok_or_else(|| anyhow!("lost track of the pop-out for '{}'", tab.title))?;
                let Toggle::Appeared(new) = self.toggle(tab, SETTLE)? else {
                    bail!("could not pop '{}' back out", tab.title);
                };
                self.claim(tab, &new);
                self.kwin.apply(&[Placement {
                    id: new.clone(),
                    x: was.x,
                    y: was.y,
                    width: was.width,
                    height: was.height,
                    desktop: None,
                    on_all_desktops: false,
                    minimized: false,
                    fullscreen: false,
                    maximize_mode: 0,
                }])?;
                Ok(Some(LiveWindow { id: new, ..was }))
            }
        }
    }

    /// The pop-out we already know belongs to this tab, without testing anything.
    pub fn known(&mut self, tab: &Tab) -> Result<Option<LiveWindow>> {
        Ok(self.lookup(tab)?.0)
    }

    /// Returns this tab's claimed pop-out (if any) and the pop-outs nobody has claimed.
    fn lookup(&mut self, tab: &Tab) -> Result<(Option<LiveWindow>, Vec<LiveWindow>)> {
        let pid = self.browsers[tab.browser].pid;
        let windows = self.kwin.snapshot()?.windows;
        let before = self.claims.len();
        self.claims.retain(|c| windows.iter().any(|w| w.id == c.window));
        if self.claims.len() != before {
            self.save();
        }
        let pips: Vec<LiveWindow> = windows.into_iter().filter(|w| is_pip(w, pid)).collect();
        let key = &self.browsers[tab.browser].key;
        let mine = self
            .claims
            .iter()
            .find(|c| c.browser == *key && c.tab == tab.id)
            .and_then(|c| pips.iter().find(|p| p.id == c.window).cloned());
        let unclaimed =
            pips.into_iter().filter(|p| !self.claims.iter().any(|c| c.window == p.id)).collect();
        Ok((mine, unclaimed))
    }

    fn claim(&mut self, tab: &Tab, window: &str) {
        let browser = self.browsers[tab.browser].key.clone();
        self.claims.retain(|c| !(c.browser == browser && c.tab == tab.id));
        self.claims.push(Claim { window: window.into(), browser, tab: tab.id });
        self.save();
    }

    fn save(&self) {
        let _ = std::fs::create_dir_all(runtime_dir());
        if let Ok(text) = serde_json::to_string(&self.claims) {
            let _ = std::fs::write(runtime_dir().join("pip.json"), text);
        }
    }

    /// Close a pop-out and wait until it is really gone, so later
    /// before/after comparisons don't mistake it for a change.
    fn close(&mut self, id: &str) -> Result<()> {
        self.kwin.close(id)?;
        wait_for(self.kwin, Duration::from_secs(2), |s| {
            (!s.windows.iter().any(|w| w.id == id)).then_some(())
        })?;
        self.claims.retain(|c| c.window != id);
        self.save();
        Ok(())
    }

    /// Press the shortcut on this tab and report what happened to the set of
    /// pop-outs within `patience`. Focus and the previously showing tab are
    /// put back afterwards.
    fn toggle(&mut self, tab: &Tab, patience: Duration) -> Result<Toggle> {
        let snap = self.kwin.snapshot()?;
        let pid = self.browsers[tab.browser].pid;
        let before = pip_ids(&snap, pid);
        let previously_active = snap.windows.iter().find(|w| w.active).map(|w| w.id.clone());

        self.counter += 1;
        let token = format!("[scene-{}-{}]", std::process::id(), self.counter);
        let focus = self.browsers[tab.browser]
            .request("focus_tab", json!({ "tab_id": tab.id, "token": token }))?;

        let started = Instant::now();
        let outcome = self.press_in_window(&token, pid, &before, patience);
        note(format!("  pressed on '{}': {outcome:?} after {} ms", tab.title, started.elapsed().as_millis()));

        let _ = self.browsers[tab.browser].request(
            "release_window",
            json!({ "window_id": focus["window_id"], "tab_id": focus["previous_tab_id"] }),
        );
        if let Some(id) = previously_active {
            let _ = self.kwin.activate(&id);
        }
        outcome
    }

    fn press_in_window(
        &mut self,
        token: &str,
        pid: i64,
        before: &HashSet<String>,
        patience: Duration,
    ) -> Result<Toggle> {
        let window = wait_for(self.kwin, Duration::from_secs(2), |s| {
            s.windows.iter().find(|w| w.caption.starts_with(token)).map(|w| w.id.clone())
        })?
        .ok_or_else(|| anyhow!("could not find the Firefox window holding the tab"))?;

        self.kwin.activate(&window)?;
        // Never type unless Firefox really has focus; the keys would land elsewhere.
        wait_for(self.kwin, Duration::from_secs(1), |s| {
            s.windows.iter().any(|w| w.id == window && w.active).then_some(())
        })?
        .ok_or_else(|| anyhow!("could not give the Firefox window focus"))?;

        if self.keyboard.is_none() {
            *self.keyboard = Some(Keyboard::new()?);
        }
        self.keyboard.as_mut().unwrap().press_pip_shortcut()?;

        let after = wait_for(self.kwin, patience, |s| {
            let now = pip_ids(s, pid);
            (now != *before).then_some(now)
        })?;
        Ok(match after {
            None => Toggle::NoChange,
            Some(now) => match now.difference(before).next() {
                Some(id) => Toggle::Appeared(id.clone()),
                None => match before.difference(&now).next() {
                    Some(id) => Toggle::Vanished(id.clone()),
                    None => Toggle::NoChange,
                },
            },
        })
    }
}
