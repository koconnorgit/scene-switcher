//! The scene format, and the logic that maps saved windows and tabs onto live ones.

use crate::audio::{SavedStream, StreamLevel};
use crate::browser::Tab;
use crate::kwin::{LiveWindow, Output, Placement, Snapshot};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// What a scene covers: the windows and tabs whose state is stored when the
/// scene is captured. Choosing a window or tab also covers its audio.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Targets {
    pub windows: Vec<WindowTarget>,
    pub tabs: Vec<TabTarget>,
}

impl Targets {
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty() && self.tabs.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WindowTarget {
    pub class: String,
    /// Title when the window was chosen; only used to tell apart several windows of one app.
    pub caption: String,
    /// The window manager's id for the window, which lasts as long as the
    /// window does. The surest way to find it again; see [`pair`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TabTarget {
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Scene {
    pub name: String,
    /// Monitor layout at capture time, used to keep positions relative to their monitor.
    pub outputs: Vec<Output>,
    pub windows: Vec<SavedWindow>,
    /// Video state of browser tabs: which is showing, and popped-out videos.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<SavedTab>,
    /// Audio levels of browser tabs. Kept apart from `tabs` because the two
    /// are restored independently: moving a video never changes its level.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<SavedAudio>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedWindow {
    /// The window manager's id for the window at capture time. It identifies
    /// the same window for as long as that window stays open, whatever its
    /// title does (a browser window's title follows its showing tab).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub class: String,
    /// Title at capture time. Preferred when several windows share a class.
    pub caption: String,
    /// If set, only windows whose title contains this (case-insensitive) are eligible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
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
    /// Levels of the audio streams the window's app was playing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<SavedStream>,
}

impl SavedWindow {
    pub fn from_live(w: &LiveWindow, audio: Vec<SavedStream>) -> Self {
        Self {
            id: Some(w.id.clone()),
            class: w.class.clone(),
            caption: w.caption.clone(),
            title_contains: None,
            x: w.x,
            y: w.y,
            width: w.width,
            height: w.height,
            output: w.output.clone(),
            desktop: w.desktop.clone(),
            on_all_desktops: w.on_all_desktops,
            minimized: w.minimized,
            fullscreen: w.fullscreen,
            maximize_mode: w.maximize_mode,
            stacking: w.stacking,
            audio,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedTab {
    pub url: String,
    pub title: String,
    /// Whether this was the tab showing in its browser window.
    pub active: bool,
    /// Where the video's pop-out window sat, if the video was popped out.
    pub pip: Option<SavedPip>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedPip {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub output: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedAudio {
    pub url: String,
    pub title: String,
    /// The tab's stream in the system mixer.
    pub stream: StreamLevel,
    /// Firefox's own tab mute. Muting a stream in the system mixer never sets this.
    #[serde(default)]
    pub tab_muted: bool,
}

pub fn scene_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("scene-switcher/scenes")
}

pub fn scene_path(name: &str) -> PathBuf {
    scene_dir().join(format!("{name}.json"))
}

impl Scene {
    pub fn load(name: &str) -> Result<Self> {
        let path = scene_path(name);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading scene {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self) -> Result<PathBuf> {
        let path = scene_path(&self.name);
        std::fs::create_dir_all(scene_dir())?;
        std::fs::write(&path, serde_json::to_string_pretty(self)?)?;
        Ok(path)
    }

    /// How many things the scene holds, for display.
    pub fn item_count(&self) -> usize {
        self.windows.len() + self.tabs.len()
    }

    /// The live window each saved window should be applied to, if one is open.
    pub fn pair_windows(&self, live: &[LiveWindow]) -> Vec<Option<usize>> {
        let wanted: Vec<Wanted> = self
            .windows
            .iter()
            .map(|w| Wanted {
                id: w.id.as_deref(),
                class: &w.class,
                caption: &w.caption,
                title_contains: w.title_contains.as_deref(),
                place: Some((w.output.as_deref(), w.x, w.y, w.width, w.height)),
            })
            .collect();
        pair(&wanted, live)
    }

    /// Placements for the paired windows, ordered bottom-to-top so that
    /// raising each in turn rebuilds the stacking order.
    pub fn plan(&self, snap: &Snapshot, pairs: &[Option<usize>]) -> Vec<Placement> {
        let mut order: Vec<usize> = (0..self.windows.len()).collect();
        order.sort_by_key(|&i| self.windows[i].stacking);
        order
            .into_iter()
            .filter_map(|i| {
                let saved = &self.windows[i];
                let live = &snap.windows[pairs[i]?];
                let (x, y) = self.translate(saved.x, saved.y, saved.output.as_deref(), &snap.outputs);
                Some(Placement {
                    id: live.id.clone(),
                    x,
                    y,
                    width: saved.width,
                    height: saved.height,
                    desktop: saved.desktop.clone(),
                    on_all_desktops: saved.on_all_desktops,
                    minimized: saved.minimized,
                    fullscreen: saved.fullscreen,
                    maximize_mode: saved.maximize_mode,
                })
            })
            .collect()
    }

    /// Placement for a tab's pop-out window, which is currently window `id`.
    pub fn pip_placement(&self, pip: &SavedPip, id: String, live: &[Output]) -> Placement {
        let (x, y) = self.translate(pip.x, pip.y, pip.output.as_deref(), live);
        Placement {
            id,
            x,
            y,
            width: pip.width,
            height: pip.height,
            desktop: None,
            on_all_desktops: false,
            minimized: false,
            fullscreen: false,
            maximize_mode: 0,
        }
    }

    /// If the window's monitor has moved in the layout since capture, move the window with it.
    fn translate(&self, x: f64, y: f64, output: Option<&str>, live: &[Output]) -> (f64, f64) {
        let find = |outs: &[Output]| {
            outs.iter().find(|o| Some(o.name.as_str()) == output).map(|o| (o.x, o.y))
        };
        match (find(&self.outputs), find(live)) {
            (Some((ox, oy)), Some((nx, ny))) => (x - ox + nx, y - oy + ny),
            _ => (x, y),
        }
    }
}

struct Wanted<'a> {
    id: Option<&'a str>,
    class: &'a str,
    caption: &'a str,
    title_contains: Option<&'a str>,
    /// Where the window was when it was saved: (output, x, y, width, height).
    place: Option<(Option<&'a str>, f64, f64, f64, f64)>,
}

/// Pair wanted windows with live ones of the same app, most certain evidence
/// first:
///
///  1. the same window id: it is that very window, still open;
///  2. the same title: two windows of one app keep their roles across a restart;
///  3. whatever is left, preferring the window on the saved monitor that sits
///     closest to the saved position.
///
/// The third step is a guess, and it used to be "the first window of the app",
/// which for a browser with two windows was a coin toss: a browser window's
/// title is its showing tab's, so step 2 fails as soon as the tab changes, and
/// the scene was then applied to the other window (observed 2026-12-04).
fn pair(wanted: &[Wanted], live: &[LiveWindow]) -> Vec<Option<usize>> {
    let mut taken = vec![false; live.len()];
    let mut assigned = vec![None; wanted.len()];
    let eligible = |want: &Wanted, w: &LiveWindow| {
        w.class.eq_ignore_ascii_case(want.class)
            && want
                .title_contains
                .map_or(true, |t| w.caption.to_lowercase().contains(&t.to_lowercase()))
    };
    // How far a live window is from where the wanted one was saved; smaller is
    // a better guess. Another monitor counts as further than anything on the same one.
    let distance = |want: &Wanted, w: &LiveWindow| -> f64 {
        let Some((output, x, y, width, height)) = want.place else { return 0.0 };
        let elsewhere = if w.output.as_deref() == output { 0.0 } else { 1e9 };
        elsewhere + (w.x - x).abs() + (w.y - y).abs() + (w.width - width).abs() + (w.height - height).abs()
    };

    for pass in 0..3 {
        for (i, want) in wanted.iter().enumerate() {
            if assigned[i].is_some() {
                continue;
            }
            let mut candidates = live.iter().enumerate().filter(|(j, w)| {
                !taken[*j]
                    && eligible(want, w)
                    && match pass {
                        0 => want.id == Some(w.id.as_str()),
                        1 => w.caption == want.caption,
                        _ => true,
                    }
            });
            let hit = if pass < 2 {
                candidates.next()
            } else {
                // `min_by` keeps the first of equals, so with no saved place
                // this is still "in order".
                candidates.min_by(|a, b| distance(want, a.1).total_cmp(&distance(want, b.1)))
            };
            if let Some((j, _)) = hit {
                taken[j] = true;
                assigned[i] = Some(j);
            }
        }
    }
    assigned
}

/// The live window each window target refers to, if it is open.
pub fn resolve_windows(targets: &[WindowTarget], live: &[LiveWindow]) -> Vec<Option<usize>> {
    let wanted: Vec<Wanted> = targets
        .iter()
        .map(|t| Wanted {
            id: t.id.as_deref(),
            class: &t.class,
            caption: &t.caption,
            title_contains: None,
            place: None,
        })
        .collect();
    pair(&wanted, live)
}

/// Pair each saved address with an open tab: same address first, then the
/// same address ignoring anything after `?` or `#`.
pub fn match_tabs(saved: &[&str], live: &[Tab]) -> Vec<Option<usize>> {
    let mut taken = vec![false; live.len()];
    let mut assigned = vec![None; saved.len()];
    for exact in [true, false] {
        for (i, url) in saved.iter().enumerate() {
            if assigned[i].is_some() {
                continue;
            }
            let hit = live.iter().enumerate().find(|(j, t)| {
                !taken[*j] && if exact { t.url == *url } else { page(&t.url) == page(url) }
            });
            if let Some((j, _)) = hit {
                taken[j] = true;
                assigned[i] = Some(j);
            }
        }
    }
    assigned
}

fn page(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(id: &str, class: &str, caption: &str) -> LiveWindow {
        LiveWindow {
            id: id.into(),
            class: class.into(),
            caption: caption.into(),
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            output: Some("DP-1".into()),
            desktop: None,
            on_all_desktops: false,
            minimized: false,
            fullscreen: false,
            maximize_mode: 0,
            stacking: 0,
            active: false,
            pid: 0,
        }
    }

    fn snap(windows: Vec<LiveWindow>, ox: f64) -> Snapshot {
        Snapshot {
            windows,
            outputs: vec![Output { name: "DP-1".into(), x: ox, y: 0.0, width: 1920.0, height: 1080.0 }],
        }
    }

    fn scene_of(s: &Snapshot) -> Scene {
        Scene {
            name: "t".into(),
            outputs: s.outputs.clone(),
            windows: s.windows.iter().map(|w| SavedWindow::from_live(w, Vec::new())).collect(),
            ..Scene::default()
        }
    }

    #[test]
    fn targets_resolve_to_their_own_window_even_after_a_retitle() {
        let targets = [
            WindowTarget { class: "Firefox".into(), caption: "Mail".into(), id: None },
            WindowTarget { class: "gimp".into(), caption: String::new(), id: None },
        ];
        let windows = [live("a", "firefox", "News"), live("b", "firefox", "Mail"), live("c", "discord", "Chat")];
        assert_eq!(resolve_windows(&targets, &windows), vec![Some(1), None]);
        // "Mail" was retitled: the target falls back to the first window of the app.
        let windows = [live("a", "firefox", "News"), live("b", "firefox", "Inbox")];
        assert_eq!(resolve_windows(&targets[..1], &windows), vec![Some(0)]);
    }

    #[test]
    fn same_class_windows_pair_by_title_then_leftover() {
        let before = snap(vec![live("a", "firefox", "News"), live("b", "firefox", "Mail")], 0.0);
        let mut scene = scene_of(&before);
        scene.windows[0].x = 10.0; // News
        scene.windows[1].x = 20.0; // Mail

        // New ids, reversed order, and "Mail" has been retitled.
        let after = snap(vec![live("m", "firefox", "Inbox"), live("n", "firefox", "News")], 0.0);
        let pairs = scene.pair_windows(&after.windows);
        assert_eq!(pairs, vec![Some(1), Some(0)]);
        let placements = scene.plan(&after, &pairs);
        let x_of = |id: &str| placements.iter().find(|p| p.id == id).unwrap().x;
        assert_eq!(x_of("n"), 10.0);
        assert_eq!(x_of("m"), 20.0);
    }

    #[test]
    fn a_browser_window_is_found_again_after_its_showing_tab_changes() {
        // Two browser windows. The scene saved the one on DP-1 while it showed "Kick".
        let mut kick = live("w1", "firefox", "Kick — Mozilla Firefox");
        kick.output = Some("DP-1".into());
        kick.x = 2649.0;
        let mut reddit = live("w2", "firefox", "reddit — Mozilla Firefox");
        reddit.output = Some("DP-2".into());
        let mut scene = scene_of(&snap(vec![kick.clone()], 0.0));

        // It now shows another tab, so its title no longer matches, and the
        // other window comes first in the list. The id still says which it is.
        kick.caption = "Twitch — Mozilla Firefox".into();
        let now = [reddit.clone(), kick.clone()];
        assert_eq!(scene.pair_windows(&now), vec![Some(1)]);

        // A scene saved before ids were stored: the window on the saved
        // monitor, where the saved one sat, is the better guess.
        scene.windows[0].id = None;
        assert_eq!(scene.pair_windows(&now), vec![Some(1)]);

        // The browser was restarted (new ids) and both titles differ: still
        // the one sitting where the saved window was.
        scene.windows[0].id = Some("gone".into());
        assert_eq!(scene.pair_windows(&now), vec![Some(1)]);

        // A title match outranks position: the roles survive a restart even
        // if the windows have been moved around.
        let mut moved = kick.clone();
        moved.caption = "Kick — Mozilla Firefox".into();
        moved.output = Some("DP-2".into());
        let mut other = reddit.clone();
        other.output = Some("DP-1".into());
        other.x = 2649.0;
        assert_eq!(scene.pair_windows(&[other, moved]), vec![Some(1)]);
    }

    #[test]
    fn tabs_pair_by_address_ignoring_query_when_needed() {
        let tab = |id, url: &str| Tab {
            browser: 0,
            id,
            window_id: 0,
            url: url.into(),
            title: String::new(),
            active: false,
            audible: false,
            muted: false,
        };
        let saved = ["https://kick.com/a?x=1", "https://twitch.tv/b", "https://gone.example/"];
        let live = [tab(1, "https://twitch.tv/b"), tab(2, "https://kick.com/a")];
        assert_eq!(match_tabs(&saved, &live), vec![Some(1), Some(0), None]);
    }

    #[test]
    fn missing_windows_are_unpaired_and_positions_follow_the_monitor() {
        let before = snap(vec![live("a", "firefox", "News"), live("b", "discord", "Chat")], 0.0);
        let scene = scene_of(&before);
        let after = snap(vec![live("z", "firefox", "News")], 500.0);
        let pairs = scene.pair_windows(&after.windows);
        assert_eq!(pairs, vec![Some(0), None]);
        let placements = scene.plan(&after, &pairs);
        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].x, 500.0);
    }
}
