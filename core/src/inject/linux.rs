//! Injection through uinput: a virtual keyboard and a virtual mouse.

use std::io;

use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, EventType, InputEvent, KeyCode, RelativeAxisCode};

use super::Device;
use crate::keymap::{evdev_codes, hid_to_evdev};
use crate::protocol::{Button, Event, VIRTUAL_DEVICE_PREFIX};

pub struct Native {
    keyboard: VirtualDevice,
    mouse: VirtualDevice,
}

/// The pid keeps two processes' devices apart.
pub(crate) fn device_name(kind: &str) -> String {
    format!("{VIRTUAL_DEVICE_PREFIX}-{}-{kind}", std::process::id())
}

impl Native {
    pub fn new() -> io::Result<Native> {
        let keys: AttributeSet<KeyCode> = evdev_codes().map(KeyCode).collect();
        let buttons = AttributeSet::from_iter([KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE]);
        let axes = AttributeSet::from_iter([
            RelativeAxisCode::REL_X,
            RelativeAxisCode::REL_Y,
            RelativeAxisCode::REL_WHEEL,
            RelativeAxisCode::REL_HWHEEL,
        ]);
        Ok(Native {
            keyboard: VirtualDevice::builder()?.name(&device_name("keyboard")).with_keys(&keys)?.build()?,
            mouse: VirtualDevice::builder()?
                .name(&device_name("mouse"))
                .with_keys(&buttons)?
                .with_relative_axes(&axes)?
                .build()?,
        })
    }
}

impl Device for Native {
    fn emit(&mut self, event: Event) -> io::Result<()> {
        let axes = |x: RelativeAxisCode, y: RelativeAxisCode, dx: i16, dy: i16| {
            [(x, dx), (y, dy)]
                .into_iter()
                .filter(|&(_, v)| v != 0)
                .map(|(axis, v)| InputEvent::new(EventType::RELATIVE.0, axis.0, v.into()))
                .collect::<Vec<_>>()
        };
        let key = |code: u16, down: bool| [InputEvent::new(EventType::KEY.0, code, down.into())];
        match event {
            Event::Move { dx, dy } => {
                self.mouse.emit(&axes(RelativeAxisCode::REL_X, RelativeAxisCode::REL_Y, dx, dy))
            }
            Event::Scroll { dx, dy } => {
                self.mouse.emit(&axes(RelativeAxisCode::REL_HWHEEL, RelativeAxisCode::REL_WHEEL, dx, dy))
            }
            Event::Button { button, down } => {
                let code = match button {
                    Button::Left => KeyCode::BTN_LEFT,
                    Button::Right => KeyCode::BTN_RIGHT,
                    Button::Middle => KeyCode::BTN_MIDDLE,
                };
                self.mouse.emit(&key(code.0, down))
            }
            Event::Key { hid, down } => match hid_to_evdev(hid) {
                Some(code) => self.keyboard.emit(&key(code, down)),
                None => Err(io::Error::other(format!("no key for HID usage {hid:#04x}"))),
            },
        }
    }
}

/// Conditions that make injection look broken when it isn't. None on Linux.
pub fn warnings() -> Option<&'static str> {
    None
}
