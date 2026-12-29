//! Capture through evdev. EVIOCGRAB works below the display server, so X11
//! and Wayland behave the same.

use std::sync::Arc;

use evdev::{Device, EventStream, EventSummary, KeyCode, RelativeAxisCode, SynchronizationCode};
use tokio::task::JoinSet;

use super::Shared;
use crate::Error;
use crate::keymap::evdev_to_hid;
use crate::protocol::{Button, Event, VIRTUAL_DEVICE_PREFIX};

/// Must be called from the async runtime. Dropping the result closes the
/// devices, which is what releases them.
pub fn grab(shared: &Arc<Shared>) -> Result<JoinSet<()>, Error> {
    let mut readers = JoinSet::new();
    for (path, mut device) in evdev::enumerate().filter(|(_, d)| wanted(d)) {
        let failed = |e| Error::Other(format!("grab {}: {e}", path.display()));
        device.grab().map_err(failed)?;
        readers.spawn(read(device.into_event_stream().map_err(failed)?, shared.clone()));
    }
    if readers.is_empty() {
        return Err(Error::Other("no keyboard or mouse found (is this user in the \"input\" group?)".into()));
    }
    Ok(readers)
}

/// Real keyboards have an A and real mice move sideways, which leaves out
/// power buttons, lid switches and the like.
fn wanted(device: &Device) -> bool {
    !device.name().unwrap_or_default().starts_with(VIRTUAL_DEVICE_PREFIX)
        && (device.supported_keys().is_some_and(|k| k.contains(KeyCode::KEY_A))
            || device.supported_relative_axes().is_some_and(|a| a.contains(RelativeAxisCode::REL_X)))
}

/// Runs until the device goes away or the task is dropped.
async fn read(mut stream: EventStream, shared: Arc<Shared>) {
    let clamp = |v: i32| v.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
    // A mouse reports X and Y as separate events closed by SYN_REPORT. One
    // frame per report, not per axis.
    let (mut motion, mut wheel) = ((0, 0), (0, 0));
    while let Ok(event) = stream.next_event().await {
        match event.destructure() {
            EventSummary::RelativeAxis(_, axis, v) => match axis {
                RelativeAxisCode::REL_X => motion.0 += v,
                RelativeAxisCode::REL_Y => motion.1 += v,
                RelativeAxisCode::REL_HWHEEL => wheel.0 += v,
                RelativeAxisCode::REL_WHEEL => wheel.1 += v,
                _ => {}
            },
            EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _) => {
                if motion != (0, 0) {
                    shared.push(Event::Move { dx: clamp(motion.0), dy: clamp(motion.1) });
                }
                if wheel != (0, 0) {
                    shared.push(Event::Scroll { dx: clamp(wheel.0), dy: clamp(wheel.1) });
                }
                (motion, wheel) = ((0, 0), (0, 0));
            }
            EventSummary::Key(_, code, value) => {
                // Autorepeat (2) goes out as another key-down. A Windows child
                // needs it, since SendInput never repeats; Linux ignores it.
                let down = value != 0;
                let button = match code {
                    KeyCode::BTN_LEFT => Some(Button::Left),
                    KeyCode::BTN_RIGHT => Some(Button::Right),
                    KeyCode::BTN_MIDDLE => Some(Button::Middle),
                    _ => None,
                };
                if let Some(button) = button {
                    shared.push(Event::Button { button, down });
                } else if let Some(hid) = evdev_to_hid(code.0) {
                    shared.push(Event::Key { hid, down });
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::capture::Capture;
    use crate::inject;

    /// Injector to kernel to capture and back, on virtual devices only: the
    /// real keyboard is never touched. Skips without /dev/uinput.
    #[tokio::test]
    async fn injected_input_comes_back_through_the_kernel() {
        let Ok(mut injector) = inject::Injector::native() else {
            eprintln!("skipped: no access to /dev/uinput");
            return;
        };
        let name = inject::device_name("");
        let shared = Arc::<Shared>::default();
        let mut readers = JoinSet::new();
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let ours: Vec<_> =
                evdev::enumerate().filter(|(_, d)| d.name().unwrap_or_default().starts_with(&name)).collect();
            if ours.len() < 2 {
                continue; // udev is still making the nodes
            }
            for (_, mut device) in ours {
                assert!(!wanted(&device), "capture would pick up its own injected input");
                device.grab().unwrap();
                readers.spawn(read(device.into_event_stream().unwrap(), shared.clone()));
            }
            break;
        }
        assert_eq!(readers.len(), 2, "virtual devices never appeared");
        let capture = Capture::new(shared, readers);

        let events = [
            Event::Key { hid: 0x04, down: true },
            Event::Key { hid: 0x04, down: false },
            Event::Key { hid: 0x58, down: true },
            Event::Key { hid: 0x58, down: false },
        ];
        let pointer = [
            Event::Move { dx: -5, dy: 7 },
            Event::Button { button: Button::Middle, down: true },
            Event::Button { button: Button::Middle, down: false },
            Event::Scroll { dx: 0, dy: -1 },
        ];
        for batch in [events, pointer] {
            for event in batch {
                injector.apply(event).unwrap();
            }
            for want in batch {
                let got = tokio::time::timeout(Duration::from_secs(2), capture.next()).await;
                assert_eq!(got.expect("event never arrived"), want);
            }
        }
    }
}
