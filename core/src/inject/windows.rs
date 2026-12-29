//! Injection through SendInput. From an ordinary program it can't reach UAC
//! prompts, the lock screen, or elevated programs: see `service` for that.

use std::io;

use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_MOUSEPRESENT, WHEEL_DELTA};

use super::Device;
use crate::keymap::hid_to_vk;
use crate::protocol::{Button, Event};

pub struct Native;

impl Native {
    pub fn new() -> io::Result<Native> {
        Ok(Native)
    }
}

impl Device for Native {
    fn emit(&mut self, event: Event) -> io::Result<()> {
        let mouse = |dx: i16, dy: i16, data: i32, flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: dx.into(),
                    dy: dy.into(),
                    mouseData: data as u32,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        match event {
            Event::Move { dx, dy } => send(mouse(dx, dy, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE)),
            Event::Button { button, down } => send(mouse(
                0,
                0,
                0,
                match (button, down) {
                    (Button::Left, true) => MOUSEEVENTF_LEFTDOWN,
                    (Button::Left, false) => MOUSEEVENTF_LEFTUP,
                    (Button::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                    (Button::Right, false) => MOUSEEVENTF_RIGHTUP,
                    (Button::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (Button::Middle, false) => MOUSEEVENTF_MIDDLEUP,
                },
            )),
            Event::Scroll { dx, dy } => {
                if dy != 0 {
                    send(mouse(0, 0, i32::from(dy) * WHEEL_DELTA as i32, MOUSEEVENTF_WHEEL))?;
                }
                if dx != 0 {
                    send(mouse(0, 0, i32::from(dx) * WHEEL_DELTA as i32, MOUSEEVENTF_HWHEEL))?;
                }
                Ok(())
            }
            Event::Key { hid, down } => {
                let (vk, extended) = hid_to_vk(hid)
                    .ok_or_else(|| io::Error::other(format!("no key for HID usage {hid:#04x}")))?;
                let mut flags = KEYBD_EVENT_FLAGS(0);
                if extended {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if !down {
                    flags |= KEYEVENTF_KEYUP;
                }
                send(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: flags, ..Default::default() },
                    },
                })
            }
        }
    }
}

/// The service's helper for as long as it lasts, then plain input: losing the
/// lock screen shouldn't end the session.
pub struct WithFallback(pub Option<Box<dyn Device>>);

impl Device for WithFallback {
    fn emit(&mut self, event: Event) -> io::Result<()> {
        if let Some(helper) = &mut self.0 {
            match helper.emit(event) {
                Ok(()) => return Ok(()),
                Err(e) => log::warn!("Lost the lock screen and permission prompts: {e}"),
            }
            self.0 = None;
        }
        Native.emit(event)
    }
}

fn send(input: INPUT) -> io::Result<()> {
    // SAFETY: one fully initialised INPUT, with its real size.
    match unsafe { SendInput(&[input], size_of::<INPUT>() as i32) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Conditions that make injection look broken when it isn't.
pub fn warnings() -> Option<&'static str> {
    // SAFETY: takes a constant and returns a number.
    let mouse = unsafe { GetSystemMetrics(SM_MOUSEPRESENT) } != 0;
    // With no mouse installed Windows never draws a cursor, though movement
    // and clicks work. Nothing in a program can change that.
    (!mouse).then_some(
        "No mouse is attached to this machine, so Windows will not draw a cursor. \
         Movement and clicks still work. Attach any mouse, or add a \
         “Microsoft PS/2 Mouse” via Device Manager → Add legacy hardware.",
    )
}
