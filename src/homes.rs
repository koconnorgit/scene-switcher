//! Which desktop window each browser window is.
//!
//! The browser and the window manager each have their own id for a browser
//! window and neither knows the other's. To link the two, the browser briefly
//! prefixes the window's title with a token and the window manager is asked
//! which window carries it. Both ids last as long as the window does, so each
//! answer is remembered for next time.

use crate::browser::{runtime_dir, Browser, Tab};
use crate::kwin::KWin;
use crate::pip::wait_for;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize)]
struct Link {
    browser: String,
    /// The browser's id for the window.
    window: i64,
    /// The window manager's id for it.
    desktop: String,
}

pub struct Homes {
    links: Vec<Link>,
    counter: u32,
}

fn file() -> std::path::PathBuf {
    runtime_dir().join("windows.json")
}

impl Homes {
    pub fn load() -> Self {
        let links = std::fs::read_to_string(file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self { links, counter: 0 }
    }

    fn save(&self) {
        let _ = std::fs::create_dir_all(runtime_dir());
        if let Ok(text) = serde_json::to_string(&self.links) {
            let _ = std::fs::write(file(), text);
        }
    }

    /// The desktop window that is browser window `window` of `browsers[browser]`.
    /// `None` if the window manager shows no such window.
    pub fn desktop_window(
        &mut self,
        kwin: &mut KWin,
        browsers: &mut [Browser],
        browser: usize,
        window: i64,
    ) -> Result<Option<String>> {
        let key = browsers[browser].key.clone();
        if let Some(i) = self.links.iter().position(|l| l.browser == key && l.window == window) {
            let desktop = self.links[i].desktop.clone();
            if kwin.snapshot()?.windows.iter().any(|w| w.id == desktop) {
                return Ok(Some(desktop));
            }
            self.links.remove(i);
        }

        self.counter += 1;
        let token = format!("[scene-w{}-{}]", std::process::id(), self.counter);
        browsers[browser].request("tag_window", json!({ "window_id": window, "token": token }))?;
        // A window that has only just been opened takes a moment to show up.
        let found = wait_for(kwin, Duration::from_secs(2), |s| {
            s.windows.iter().find(|w| w.caption.starts_with(&token)).map(|w| w.id.clone())
        });
        let _ = browsers[browser].request("release_window", json!({ "window_id": window }));
        let found = found?;
        if let Some(desktop) = &found {
            // Links of browsers that have exited go when the file is next written.
            self.links.retain(|l| l.desktop != *desktop && browsers.iter().any(|b| b.key == l.browser));
            self.links.push(Link { browser: key, window, desktop: desktop.clone() });
            self.save();
        }
        Ok(found)
    }

    /// The browser's id for desktop window `desktop`, looked for among the
    /// windows of `browsers[browser]` that hold `tabs`.
    pub fn browser_window(
        &mut self,
        kwin: &mut KWin,
        browsers: &mut [Browser],
        tabs: &[Tab],
        browser: usize,
        desktop: &str,
    ) -> Result<Option<i64>> {
        let mut windows: Vec<i64> =
            tabs.iter().filter(|t| t.browser == browser).map(|t| t.window_id).collect();
        windows.sort();
        windows.dedup();
        let key = &browsers[browser].key;
        // What is already known says where to look first, and is checked like the rest.
        let known = |w: &i64| !self.links.iter().any(|l| l.browser == *key && l.window == *w && l.desktop == desktop);
        windows.sort_by_key(known);
        for window in windows {
            if self.desktop_window(kwin, browsers, browser, window)?.as_deref() == Some(desktop) {
                return Ok(Some(window));
            }
        }
        Ok(None)
    }
}
