//! Taking this machine's keyboard and mouse for the length of a session.
//!
//! `grab` returns a `Capture`; dropping it gives the hardware back. Local
//! input stops reaching the desktop in between.

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod platform;

use std::any::Any;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::Error;
use crate::keymap::{ESCAPE, LEFT_ALT, LEFT_CTRL, RIGHT_ALT, RIGHT_CTRL};
use crate::protocol::Event;

pub struct Capture {
    shared: Arc<Shared>,
    _hold: Box<dyn Any + Send + Sync>,
}

/// Grabs the real keyboard and mouse.
pub fn grab() -> Result<Capture, Error> {
    let shared = Arc::default();
    let hold = platform::grab(&shared)?;
    Ok(Capture::new(shared, hold))
}

impl Capture {
    /// `hold` is whatever keeps the hardware grabbed until it is dropped.
    pub(crate) fn new(shared: Arc<Shared>, hold: impl Any + Send + Sync) -> Capture {
        Capture { shared, _hold: Box::new(hold) }
    }

    /// The next event to forward.
    pub async fn next(&self) -> Event {
        loop {
            if let Some(event) = self.shared.queue.lock().unwrap().pop_front() {
                return event;
            }
            self.shared.ready.notified().await;
        }
    }

    /// Resolves when the release hotkey is pressed. Kept apart from `next` so
    /// a stalled network can't hold it up: the hotkey is the way out of one.
    pub async fn escaped(&self) {
        self.shared.escape.notified().await
    }
}

/// Where the platform code puts what it reads.
#[derive(Default)]
pub(crate) struct Shared {
    queue: Mutex<VecDeque<Event>>,
    ready: Notify,
    escape: Notify,
    hotkey: Mutex<Hotkey>,
}

impl Shared {
    /// Queues an event, and reports whether the release hotkey just fired.
    pub fn push(&self, event: Event) -> bool {
        let (forward, escape) = self.hotkey.lock().unwrap().feed(event, Instant::now());
        if forward {
            let mut queue = self.queue.lock().unwrap();
            // When the link is slower than the mouse, sum the backlog instead
            // of letting the cursor replay seconds of stale movement. Keys
            // and buttons are never merged, and order always holds.
            if !queue.back_mut().is_some_and(|last| last.absorb(event)) {
                queue.push_back(event);
            }
            drop(queue);
            self.ready.notify_one();
        }
        if escape {
            self.escape.notify_one();
        }
        escape
    }
}

/// Watches for the release hotkey: Right Ctrl tapped twice, or Ctrl+Alt+Esc.
///
/// The taps are still forwarded, so the remote sees balanced presses. The Esc
/// is swallowed.
#[derive(Default)]
struct Hotkey {
    ctrl: bool,
    alt: bool,
    /// When Right Ctrl went down, if it's down.
    down_at: Option<Instant>,
    /// When the first clean tap ended.
    tapped_at: Option<Instant>,
}

/// Held longer than this, it's Ctrl being used as Ctrl.
const TAP_MAX_HOLD: Duration = Duration::from_millis(300);
/// The second tap must start this soon after the first ends.
const TAP_MAX_GAP: Duration = Duration::from_millis(400);

impl Hotkey {
    /// Returns (forward this event, let go now).
    fn feed(&mut self, event: Event, now: Instant) -> (bool, bool) {
        match event {
            Event::Key { hid: ESCAPE, down: true } if self.ctrl && self.alt => return (false, true),
            Event::Key { hid: LEFT_CTRL | RIGHT_CTRL, down } => self.ctrl = down,
            Event::Key { hid: LEFT_ALT | RIGHT_ALT, down } => self.alt = down,
            _ => {}
        }
        (true, self.tap(event, now))
    }

    fn tap(&mut self, event: Event, now: Instant) -> bool {
        match event {
            // A hand on the mouse shouldn't spoil a tap.
            Event::Move { .. } | Event::Scroll { .. } => false,
            Event::Key { hid: RIGHT_CTRL, down: true } => {
                if self.down_at.is_none() {
                    self.down_at = Some(now);
                    self.tapped_at = self.tapped_at.filter(|&t| now - t <= TAP_MAX_GAP);
                }
                false
            }
            Event::Key { hid: RIGHT_CTRL, down: false } => {
                let clean = self.down_at.take().is_some_and(|t| now - t <= TAP_MAX_HOLD);
                let fired = clean && self.tapped_at.is_some();
                self.tapped_at = (clean && !fired).then_some(now);
                fired
            }
            // Any other key or button in between: Ctrl+C, Ctrl+click.
            _ => {
                self.down_at = None;
                self.tapped_at = None;
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Button;

    const DOWN: Event = Event::Key { hid: RIGHT_CTRL, down: true };
    const UP: Event = Event::Key { hid: RIGHT_CTRL, down: false };
    const KEY: Event = Event::Key { hid: 4, down: true };
    const CLICK: Event = Event::Button { button: Button::Left, down: true };
    const MOVE: Event = Event::Move { dx: 3, dy: 0 };

    fn fires(steps: &[(Event, u64)]) -> usize {
        let (mut hotkey, mut now) = (Hotkey::default(), Instant::now());
        let feed = |&(event, ms): &(Event, u64)| {
            now += Duration::from_millis(ms);
            hotkey.feed(event, now).1
        };
        steps.iter().map(feed).filter(|&fired| fired).count()
    }

    #[test]
    fn double_tap() {
        for (what, want, steps) in [
            ("double tap", 1, &[(DOWN, 0), (UP, 80), (DOWN, 120), (UP, 80)][..]),
            ("motion ignored", 1, &[(DOWN, 0), (UP, 80), (MOVE, 50), (DOWN, 70), (UP, 80)]),
            ("autorepeat ignored", 1, &[(DOWN, 0), (DOWN, 30), (UP, 50), (DOWN, 120), (UP, 80)]),
            ("triple tap fires once", 1, &[(DOWN, 0), (UP, 80), (DOWN, 80), (UP, 80), (DOWN, 80), (UP, 80)]),
            ("single tap", 0, &[(DOWN, 0), (UP, 80)]),
            ("gap too long", 0, &[(DOWN, 0), (UP, 80), (DOWN, 500), (UP, 80)]),
            ("first held", 0, &[(DOWN, 0), (UP, 400), (DOWN, 100), (UP, 80)]),
            ("second held", 0, &[(DOWN, 0), (UP, 80), (DOWN, 100), (UP, 400)]),
            ("key between", 0, &[(DOWN, 0), (UP, 80), (KEY, 30), (DOWN, 50), (UP, 80)]),
            ("ctrl+key then tap", 0, &[(DOWN, 0), (KEY, 30), (UP, 30), (DOWN, 100), (UP, 80)]),
            ("click between", 0, &[(DOWN, 0), (UP, 80), (CLICK, 30), (DOWN, 50), (UP, 80)]),
            ("release without press", 0, &[(UP, 0), (DOWN, 100), (UP, 80)]),
        ] {
            assert_eq!(fires(steps), want, "{what}");
        }
    }

    #[test]
    fn ctrl_alt_esc_is_swallowed() {
        let (mut hotkey, now) = (Hotkey::default(), Instant::now());
        let esc = Event::Key { hid: ESCAPE, down: true };
        assert_eq!(hotkey.feed(esc, now), (true, false));
        hotkey.feed(Event::Key { hid: LEFT_CTRL, down: true }, now);
        assert_eq!(hotkey.feed(esc, now), (true, false));
        hotkey.feed(Event::Key { hid: RIGHT_ALT, down: true }, now);
        assert_eq!(hotkey.feed(esc, now), (false, true));
        hotkey.feed(Event::Key { hid: LEFT_CTRL, down: false }, now);
        assert_eq!(hotkey.feed(esc, now), (true, false));
    }

    #[tokio::test]
    async fn backlog_merges_motion_but_keeps_order() {
        let shared = Arc::<Shared>::default();
        for event in [MOVE, MOVE, KEY, MOVE] {
            shared.push(event);
        }
        let capture = Capture::new(shared, ());
        assert_eq!(capture.next().await, Event::Move { dx: 6, dy: 0 });
        assert_eq!(capture.next().await, KEY);
        assert_eq!(capture.next().await, MOVE);
        assert!(tokio::time::timeout(Duration::from_millis(20), capture.next()).await.is_err());
    }
}
