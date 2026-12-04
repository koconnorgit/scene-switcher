//! A virtual keyboard, used to press Firefox's Picture-in-Picture shortcut.

use anyhow::{Context, Result};
use evdev::uinput::{VirtualDevice, VirtualDeviceBuilder};
use evdev::{AttributeSet, EventType, InputEvent, Key};
use std::thread::sleep;
use std::time::Duration;

/// Ctrl+Shift+] on a US layout.
const PIP_CHORD: [Key; 3] = [Key::KEY_LEFTCTRL, Key::KEY_LEFTSHIFT, Key::KEY_RIGHTBRACE];

pub struct Keyboard(VirtualDevice);

impl Keyboard {
    pub fn new() -> Result<Self> {
        let mut keys = AttributeSet::<Key>::new();
        PIP_CHORD.iter().for_each(|k| keys.insert(*k));
        let dev = VirtualDeviceBuilder::new()
            .context("opening /dev/uinput")?
            .name("scene-switcher virtual keyboard")
            .with_keys(&keys)?
            .build()?;
        // The compositor needs a moment to pick up a newly plugged keyboard.
        sleep(Duration::from_millis(500));
        Ok(Self(dev))
    }

    pub fn press_pip_shortcut(&mut self) -> Result<()> {
        for k in PIP_CHORD {
            self.0.emit(&[InputEvent::new(EventType::KEY, k.code(), 1)])?;
            sleep(Duration::from_millis(10));
        }
        for k in PIP_CHORD.iter().rev() {
            self.0.emit(&[InputEvent::new(EventType::KEY, k.code(), 0)])?;
            sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
