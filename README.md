# Scene Switcher

Store and recall desktop scenes on KDE Plasma (Wayland) from a Stream Deck: where windows sit, which browser videos are popped out, and how loud everything is.

A scene covers the windows and browser tabs you choose. Recalling it puts each one back:

- **Windows**: position, size, monitor, virtual desktop, minimized / maximized / fullscreen state and stacking order.
- **Browser tabs** (Firefox): which window the tab is in, whether the video is popped out into Picture-in-Picture and where that window sits, and which tab is showing.
- **Audio**: the PipeWire stream volume and mute of every window and tab in the scene.

Anything not in the scene is left alone, and anything in the scene that isn't open is skipped.

There are two parts:

| Part | What it is |
|---|---|
| `scene-switcher` | Command-line tool and the library everything else is built on |
| `plugin/` + `scene-switcher-plugin` | [OpenDeck](https://github.com/nekename/OpenDeck) plugin with Scene, Clear Scene and Collapse Scenes keys |

Browser tabs need [OpenDeck Link](https://github.com/koconnorgit/opendeck-link), a separate Firefox extension that acts as a browser control point for OpenDeck plugins. Everything else works without it.

## Requirements

- KDE Plasma 6 on Wayland (window control goes through KWin scripting)
- PipeWire with the PulseAudio layer, and `pactl` on `PATH`
- Rust toolchain, only to build from source
- OpenDeck, for the Stream Deck keys
- Firefox with [OpenDeck Link](https://github.com/koconnorgit/opendeck-link), for browser tabs (optional)
- Write access to `/dev/uinput`, for popping videos out (see [How it works](#how-it-works))

Developed and tested on Plasma 6.8, Firefox 161 and OpenDeck 2.14.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/koconnorgit/scene-switcher/main/plugin/install.sh | sh
```

This downloads the latest release and installs three things, for x86_64 or aarch64 Linux:

- the plugin, to `~/.config/opendeck/plugins/io.github.koconnorgit.scene-switcher.sdPlugin`
- the command-line tool, to `~/.local/bin/scene-switcher`
- the [OpenDeck Link](https://github.com/koconnorgit/opendeck-link) helper, to `~/.local/share/opendeck-link/`, registered with Firefox

Then restart OpenDeck to load the plugin. OpenDeck only refreshes its action list on start, so new actions need a restart to show up there.

### Browser tabs

Needed only for browser tabs. The installer has already set up OpenDeck Link's helper; what is left is its Firefox extension, which Firefox has to be asked to install: open the `.xpi` from OpenDeck Link's [latest release](https://github.com/koconnorgit/opendeck-link/releases/latest). `scene-switcher tabs` lists your tabs once it is connected. Moving tabs back to their windows needs OpenDeck Link 0.4.0 or newer; with an older one tabs stay in whatever window they are in.

### From source

Needs a Rust toolchain. In a checkout:

```sh
./plugin/install.sh --build
```

This installs the same three things, with the plugin and the tool built from the checkout. After a rebuild, reload the plugin without restarting OpenDeck:

```sh
opendeck --reload-plugin io.github.koconnorgit.scene-switcher.sdPlugin
```

## Using the Stream Deck keys

### Scene

- **Tap** to recall the scene.
- **Hold** for 1 second to choose what the scene covers. The key turns blue. Click the windows you want: on screen, in the taskbar, or in a taskbar hover preview. Each click toggles a window; chosen windows stay solid while the rest fade, and a panel in the corner of the screen lists what is selected, or says that nothing is. **Press the key again** to store.
- Hold and then press, without clicking anything, to store the same windows again in their current state.
- Pressing another Scene key or the Clear key, or waiting 60 seconds, backs out without storing.

Picking a Firefox window also includes its tabs that are playing audio. Picking a Picture-in-Picture window includes the tab it belongs to. Minimized windows can be picked from the taskbar and stay minimized.

The key shows its label and state: `set up` (nothing chosen), `N items`, or `loaded` for the scene last stored or recalled. Unlabelled keys are named `Scene 1`, `Scene 2`, … by their position on the deck. The key's settings in OpenDeck let you set a label, see what is stored, and tick windows and tabs by hand.

Scenes are saved in the key's own settings, so they survive restarts.

### Clear Scene

- **Press**, then tap a Scene key to erase it: what it stored and what it covered. Its label stays.
- Press again, or wait 10 seconds, to cancel.
- **Hold** for 3 seconds to erase every scene on the page.

### Collapse Scenes

Press to fold the keys away: every Scene key and the Collapse key go blank and stop responding, and the Clear Scene key reads `Expand`. Tap that to bring them back. The fold is remembered across page switches and restarts. It needs a Clear Scene key on the same page.

## Command line

```sh
scene-switcher list                            # open windows and their class names
scene-switcher tabs                            # tabs of every connected Firefox
scene-switcher capture desk Alacritty firefox  # windows, by class
scene-switcher capture desk "firefox:Twitch"   # class plus part of the title
scene-switcher capture stream --tab twitch.tv --tab kick.com
scene-switcher capture desk --pick             # click windows, then press Enter
scene-switcher capture desk --all
scene-switcher recall desk
scene-switcher scenes
```

Command-line scenes are JSON files in `~/.config/scene-switcher/scenes/`. They are separate from the scenes stored on Stream Deck keys.

## How it works

- **Windows.** Wayland does not let an application move other applications' windows, so each operation loads a short script into KWin over D-Bus. The script does the work inside the compositor and calls back with the result.
- **Finding a window again.** A scene remembers each window by the window manager's id for it, which lasts as long as the window is open, so a browser window is still recognised after its title changes with its tab. If that window has been closed while its app keeps running, nothing stands in for it: whatever the scene held for it is dropped. Only when the app itself has been restarted are its new windows considered, and then only on a sure match (the same title, or the app's single window).
- **Picking windows.** While a key is picking, a KWin script toggles every window that becomes active, then clears the active window so that the next click on any window counts again. The same script draws the panel that lists the selection; if Plasma's QML components are missing it falls back to a version without the panel. Afterwards focus, stacking order and minimized windows are put back.
- **Tabs between windows.** A scene remembers which browser window each of its tabs was in, and recall moves a tab that has since been dragged elsewhere back there, to the same place in the tab strip. Firefox and the window manager each have their own id for a window, so the two are linked by having Firefox prefix the window's title with a token for a moment. If the tab's window has been closed (dragging its last tab away closes it), recall opens a new window for the tab and treats it as the stored one, putting it where that one sat. This is the one case where a closed window is replaced, and it applies only to windows the scene stores.
- **Tabs.** Tab state comes from OpenDeck Link: the tool connects to the socket its helper opens for each Firefox process in `$XDG_RUNTIME_DIR/opendeck-link/`.
- **Picture-in-Picture.** Firefox has no API to pop a video out, for pages or for extensions. The tool focuses the tab and presses Firefox's own shortcut (Ctrl+Shift+]) from a virtual keyboard, and closes the pop-out window to pop a video back in. Pop-out windows don't say which tab they belong to, so the tool remembers the ones it opened and identifies others by toggling them once.
- **Audio.** Levels are read and set per PipeWire stream. A tab's stream is found by the Firefox process and the tab's title; an application's streams by its process and its helper processes. Popping a video in or out never changes its level. Firefox's own tab mute is left alone unless the tab really was tab-muted when the scene was stored.

## Limitations

- KDE Plasma on Wayland only.
- Firefox only, and its pop-out windows are recognised by the English title "Picture-in-Picture".
- The Picture-in-Picture shortcut is sent as a US-layout key, and briefly takes keyboard focus.
- Tabs are remembered by address, so a scene covering one stream does not follow you to another.
- Only tabs the scene covers are moved between windows. A silent tab dragged to another window stays there unless it was ticked in the key's settings.
- Clicking inside a window while picking still reaches the application; click the title bar or the taskbar entry instead.
- A popped-out video that is paused is not recognised when picked, because its tab isn't playing audio.
- A window that is minimized at recall time gets its position back but not its size.

## Development

```sh
cargo test
```

Releases: bump `version` in `Cargo.toml` and `Version` in `plugin/manifest.json` (they must match), then publish a GitHub Release tagged `vX.Y.Z`. The release workflow builds the plugin and the command-line tool for x86_64 and aarch64 and attaches `io.github.koconnorgit.scene-switcher.zip` (the plugin folder) and `scene-switcher-<target>` (the tool).

`src/engine.rs` holds capture and recall; `src/kwin/*.js` are the KWin scripts; `src/bin/scene-switcher-plugin.rs` is the OpenDeck plugin.

## License

[MIT](./LICENSE)
