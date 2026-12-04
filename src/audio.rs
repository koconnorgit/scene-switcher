//! Per-stream volume and mute, read and set through PipeWire's PulseAudio
//! interface. A tab's audio is the stream Firefox names after the tab's title.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::process::Command;

/// Volume and mute of a tab's audio stream, as set in the system mixer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StreamLevel {
    pub muted: bool,
    pub volume_percent: u32,
}

#[derive(Debug, Clone)]
pub struct Stream {
    pub index: u64,
    pub pid: i64,
    pub name: String,
    pub level: StreamLevel,
}

/// A stream's name and level, as stored for a window's app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedStream {
    pub name: String,
    #[serde(flatten)]
    pub level: StreamLevel,
}

fn pactl() -> Command {
    let mut cmd = Command::new("pactl");
    // When started by an AppImage (OpenDeck), the inherited library path
    // points at bundled libraries that pactl must not load.
    cmd.env_remove("LD_LIBRARY_PATH");
    cmd
}

pub fn list_streams() -> Result<Vec<Stream>> {
    let out = pactl()
        .args(["-f", "json", "list", "sink-inputs"])
        .output()
        .context("running pactl")?;
    if !out.status.success() {
        bail!("pactl failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let raw: Vec<Value> = serde_json::from_slice(&out.stdout)?;
    Ok(raw.iter().filter_map(parse).collect())
}

fn parse(s: &Value) -> Option<Stream> {
    let props = &s["properties"];
    let percent = s["volume"]
        .as_object()?
        .values()
        .next()?
        .get("value_percent")?
        .as_str()?
        .trim_end_matches('%')
        .parse()
        .ok()?;
    Some(Stream {
        index: s["index"].as_u64()?,
        pid: props["application.process.id"].as_str()?.parse().ok()?,
        name: props["media.name"].as_str()?.to_string(),
        level: StreamLevel { muted: s["mute"].as_bool()?, volume_percent: percent },
    })
}

/// The streams a tab is playing through: same Firefox process, named after the tab.
pub fn for_tab<'a>(streams: &'a [Stream], pid: i64, title: &str) -> Vec<&'a Stream> {
    streams.iter().filter(|s| s.pid == pid && s.name == title).collect()
}

/// The streams played by the process `pid` or by its helper processes.
pub fn owned_by(streams: &[Stream], pid: i64) -> Vec<&Stream> {
    if pid <= 1 {
        return Vec::new();
    }
    streams.iter().filter(|s| descends_from(s.pid, pid)).collect()
}

fn descends_from(mut pid: i64, ancestor: i64) -> bool {
    for _ in 0..8 {
        if pid == ancestor {
            return true;
        }
        match parent_of(pid) {
            Some(parent) if parent > 1 => pid = parent,
            _ => return false,
        }
    }
    false
}

fn parent_of(pid: i64) -> Option<i64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The process name sits in parentheses and may itself contain spaces.
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// Pair saved streams with live ones: by name first, then, if exactly one of
/// each is left over, with each other (an app whose stream was renamed).
pub fn pair_saved<'a>(saved: &'a [SavedStream], live: &[&'a Stream]) -> Vec<(&'a SavedStream, &'a Stream)> {
    let mut free: Vec<&Stream> = live.to_vec();
    let mut pairs = Vec::new();
    let mut unmatched = Vec::new();
    for s in saved {
        match free.iter().position(|l| l.name == s.name) {
            Some(i) => pairs.push((s, free.remove(i))),
            None => unmatched.push(s),
        }
    }
    if let ([s], [l]) = (unmatched.as_slice(), free.as_slice()) {
        pairs.push((*s, *l));
    }
    pairs
}

pub fn set_level(index: u64, level: StreamLevel) -> Result<()> {
    let index = index.to_string();
    let volume = format!("{}%", level.volume_percent);
    let mute = if level.muted { "1" } else { "0" };
    for args in [["set-sink-input-volume", &index, &volume], ["set-sink-input-mute", &index, mute]] {
        let status = pactl().args(args).status().context("running pactl")?;
        if !status.success() {
            bail!("pactl {} failed", args[0]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pactl_output_and_finds_a_tabs_stream() {
        let raw: Vec<Value> = serde_json::from_str(
            r#"[{"index":7,"mute":true,
                 "volume":{"front-left":{"value_percent":"56%"},"front-right":{"value_percent":"56%"}},
                 "properties":{"application.process.id":"1964","media.name":"Ludwig - Twitch"}},
                {"index":8,"mute":false,"volume":{"mono":{"value_percent":"100%"}},
                 "properties":{"application.process.id":"42","media.name":"Ludwig - Twitch"}},
                {"index":9,"properties":{}}]"#,
        )
        .unwrap();
        let streams: Vec<Stream> = raw.iter().filter_map(parse).collect();
        assert_eq!(streams.len(), 2);
        let mine = for_tab(&streams, 1964, "Ludwig - Twitch");
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].index, 7);
        assert_eq!(mine[0].level, StreamLevel { muted: true, volume_percent: 56 });
    }

    #[test]
    fn saved_streams_pair_by_name_then_by_being_the_only_ones_left() {
        let level = StreamLevel { muted: false, volume_percent: 40 };
        let stream = |index, name: &str| Stream { index, pid: 1, name: name.into(), level };
        let saved = |name: &str| SavedStream { name: name.into(), level };
        let live = [stream(1, "Song B"), stream(2, "Effects")];
        let live: Vec<&Stream> = live.iter().collect();
        let saved = [saved("Effects"), saved("Song A")];
        let pairs = pair_saved(&saved, &live);
        let indexes: Vec<(String, u64)> = pairs.iter().map(|(s, l)| (s.name.clone(), l.index)).collect();
        assert_eq!(indexes, vec![("Effects".to_string(), 2), ("Song A".to_string(), 1)]);
    }

    #[test]
    fn a_process_owns_its_own_streams() {
        let me = std::process::id() as i64;
        assert!(descends_from(me, me));
        assert!(descends_from(me, parent_of(me).unwrap()));
        assert!(!descends_from(me, me + 1));
    }
}
