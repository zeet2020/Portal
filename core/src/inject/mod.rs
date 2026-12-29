//! Replaying received input on this machine.

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod platform;
#[cfg(windows)]
pub mod service;

use std::io;

use crate::protocol::Event;

#[cfg(all(test, target_os = "linux"))]
pub(crate) use platform::device_name;
pub use platform::warnings;

/// Something that can perform an event.
pub trait Device: Send {
    fn emit(&mut self, event: Event) -> io::Result<()>;
}

/// Applies events and remembers what is held down. Dropping it releases
/// everything, so a lost connection can never leave a key stuck.
pub struct Injector {
    device: Box<dyn Device>,
    /// The down events not yet matched by an up.
    held: Vec<Event>,
}

impl Injector {
    /// One that drives this machine for real.
    pub fn native() -> io::Result<Injector> {
        Ok(Injector::new(Box::new(platform::Native::new()?)))
    }

    /// One that also reaches the lock screen and UAC prompts, where that has
    /// been set up. Only for sessions that had to give a PIN.
    #[cfg(windows)]
    pub fn secure() -> io::Result<Injector> {
        if service::installed() {
            match service::connect() {
                Ok(device) => return Ok(Injector::new(Box::new(platform::WithFallback(Some(device))))),
                Err(e) => log::warn!("The lock screen and permission prompts are out of reach: {e}"),
            }
        }
        Injector::native()
    }

    pub fn new(device: Box<dyn Device>) -> Injector {
        Injector { device, held: Vec::new() }
    }

    pub fn apply(&mut self, event: Event) -> io::Result<()> {
        match event {
            Event::Key { down: true, .. } | Event::Button { down: true, .. } => {
                if !self.held.contains(&event) {
                    self.held.push(event);
                }
            }
            Event::Key { hid, down: false } => self.held.retain(|&e| e != Event::Key { hid, down: true }),
            Event::Button { button, down: false } => {
                self.held.retain(|&e| e != Event::Button { button, down: true });
            }
            Event::Move { .. } | Event::Scroll { .. } => {}
        }
        self.device.emit(event)
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        for event in self.held.drain(..) {
            let up = match event {
                Event::Key { hid, .. } => Event::Key { hid, down: false },
                Event::Button { button, .. } => Event::Button { button, down: false },
                _ => continue,
            };
            if let Err(e) = self.device.emit(up) {
                log::error!("Could not release a held key: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::protocol::Button;

    struct Recorder(Arc<Mutex<Vec<Event>>>);
    impl Device for Recorder {
        fn emit(&mut self, event: Event) -> io::Result<()> {
            self.0.lock().unwrap().push(event);
            Ok(())
        }
    }

    #[test]
    fn drop_releases_exactly_what_is_held() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut injector = Injector::new(Box::new(Recorder(seen.clone())));
        let key = |hid, down| Event::Key { hid, down };
        let left = |down| Event::Button { button: Button::Left, down };
        for event in [key(4, true), key(4, true), key(5, true), key(5, false), left(true)] {
            injector.apply(event).unwrap();
        }
        seen.lock().unwrap().clear();
        drop(injector);
        assert_eq!(*seen.lock().unwrap(), [key(4, false), left(false)]);
    }
}
