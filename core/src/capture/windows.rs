//! Capture through low-level hooks, on a thread of their own.
//!
//! Windows calls the hooks on the thread that installed them, and only while
//! it pumps messages. They must return quickly or Windows quietly removes
//! them, so nothing here blocks.

use std::cell::RefCell;
use std::sync::{Arc, mpsc};

use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::Shared;
use crate::Error;
use crate::keymap::vk_to_hid;
use crate::protocol::{Button, Event};

/// Dropping this ends the hook thread, which removes the hooks.
pub struct Hold(u32);

impl Drop for Hold {
    fn drop(&mut self) {
        // SAFETY: posts a plain message to a thread id; harmless if it's gone.
        let _ = unsafe { PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

pub fn grab(shared: &Arc<Shared>) -> Result<Hold, Error> {
    let (ready, started) = mpsc::channel();
    let shared = shared.clone();
    std::thread::spawn(move || run(shared, ready));
    match started.recv() {
        Ok(Ok(thread)) => Ok(Hold(thread)),
        Ok(Err(e)) => Err(Error::Other(format!("install input hooks: {e}"))),
        Err(_) => Err(Error::Other("the input hook thread died".into())),
    }
}

struct Hooks {
    shared: Arc<Shared>,
    /// Hooks report absolute positions, and swallowing a move pins the real
    /// cursor. So each move is measured from this fixed point and the cursor
    /// put back on it.
    anchor: POINT,
    /// Wheel travel short of a whole notch, from high-resolution wheels.
    wheel: (i32, i32),
    /// Cleared the moment the hotkey fires, so local input works again
    /// without waiting for the session to wind down.
    active: bool,
}

thread_local! {
    static HOOKS: RefCell<Option<Hooks>> = const { RefCell::new(None) };
}

fn run(shared: Arc<Shared>, ready: mpsc::Sender<windows::core::Result<u32>>) {
    // SAFETY: the callbacks match HOOKPROC and live as long as the program;
    // both hooks are removed below, on this same thread.
    unsafe {
        let anchor = anchor();
        HOOKS.set(Some(Hooks { shared, anchor, wheel: (0, 0), active: true }));
        let keyboard = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), None, 0) {
            Ok(hook) => hook,
            Err(e) => return drop(ready.send(Err(e))),
        };
        let mouse = match SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), None, 0) {
            Ok(hook) => hook,
            Err(e) => {
                let _ = UnhookWindowsHookEx(keyboard);
                return drop(ready.send(Err(e)));
            }
        };
        let _ = SetCursorPos(anchor.x, anchor.y);
        // Creates the message queue, so a quit posted right away isn't lost.
        let mut message = MSG::default();
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        let _ = ready.send(Ok(GetCurrentThreadId()));

        while GetMessageW(&mut message, None, 0, 0).0 > 0 {}
        let _ = UnhookWindowsHookEx(keyboard);
        let _ = UnhookWindowsHookEx(mouse);
    }
}

/// The centre of the monitor the cursor is on: the most room to move before
/// a screen edge would clip a delta.
///
/// SAFETY: only passes pointers to live locals.
unsafe fn anchor() -> POINT {
    unsafe {
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
            let r = info.rcMonitor;
            POINT { x: r.left + (r.right - r.left) / 2, y: r.top + (r.bottom - r.top) / 2 }
        } else {
            POINT { x: GetSystemMetrics(SM_CXSCREEN) / 2, y: GetSystemMetrics(SM_CYSCREEN) / 2 }
        }
    }
}

/// Runs `f` on the hook state, unless it's already in use: SetCursorPos can
/// call straight back into the mouse hook.
fn with_hooks(f: impl FnOnce(&mut Hooks) -> bool) -> bool {
    HOOKS.with(|hooks| match hooks.try_borrow_mut() {
        Ok(mut hooks) => hooks.as_mut().is_some_and(|hooks| hooks.active && f(hooks)),
        Err(_) => false,
    })
}

const SWALLOW: LRESULT = LRESULT(1);

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, Windows passes a valid KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        // Synthetic input is ignored, or this machine would capture its own.
        let real = !info.flags.contains(LLKHF_INJECTED);
        let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let hid = vk_to_hid(info.vkCode as u16, info.flags.contains(LLKHF_EXTENDED));
        // An unmapped key is let through rather than eaten.
        if let (true, Some(hid)) = (real, hid)
            && with_hooks(|h| h.send(Event::Key { hid, down }))
        {
            return SWALLOW;
        }
    }
    // SAFETY: passes on exactly what Windows gave us.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, Windows passes a valid MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let mut recentre = None;
        let real = info.flags & LLMHF_INJECTED == 0;
        let swallow = real
            && with_hooks(|h| {
                let event = match wparam.0 as u32 {
                    WM_MOUSEMOVE => {
                        let (dx, dy) = (clamp(info.pt.x - h.anchor.x), clamp(info.pt.y - h.anchor.y));
                        if (dx, dy) == (0, 0) {
                            return true;
                        }
                        recentre = Some(h.anchor);
                        Event::Move { dx, dy }
                    }
                    WM_LBUTTONDOWN => Event::Button { button: Button::Left, down: true },
                    WM_LBUTTONUP => Event::Button { button: Button::Left, down: false },
                    WM_RBUTTONDOWN => Event::Button { button: Button::Right, down: true },
                    WM_RBUTTONUP => Event::Button { button: Button::Right, down: false },
                    WM_MBUTTONDOWN => Event::Button { button: Button::Middle, down: true },
                    WM_MBUTTONUP => Event::Button { button: Button::Middle, down: false },
                    WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                        let travel = i32::from((info.mouseData >> 16) as i16);
                        let vertical = wparam.0 as u32 == WM_MOUSEWHEEL;
                        let residue = if vertical { &mut h.wheel.1 } else { &mut h.wheel.0 };
                        *residue += travel;
                        let notches = *residue / WHEEL_DELTA as i32;
                        *residue -= notches * WHEEL_DELTA as i32;
                        match (clamp(notches), vertical) {
                            (0, _) => return true,
                            (dy, true) => Event::Scroll { dx: 0, dy },
                            (dx, false) => Event::Scroll { dx, dy: 0 },
                        }
                    }
                    _ => return true, // side buttons: swallowed, not forwarded
                };
                h.send(event)
            });
        // After the state is released, since this can re-enter the hook.
        if let Some(anchor) = recentre {
            // SAFETY: takes plain coordinates.
            let _ = unsafe { SetCursorPos(anchor.x, anchor.y) };
        }
        if swallow {
            return SWALLOW;
        }
    }
    // SAFETY: passes on exactly what Windows gave us.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

impl Hooks {
    fn send(&mut self, event: Event) -> bool {
        if self.shared.push(event) {
            self.active = false;
        }
        true
    }
}

fn clamp(v: i32) -> i16 {
    v.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}
