//! The wire format between the controlling machine ("master") and the
//! controlled one ("child"): JSON control messages in text frames, packed
//! little-endian input events in binary frames.

use serde::{Deserialize, Serialize};

/// Checked in the handshake; two machines connect only when it matches. Bump
/// it whenever the handshake or the input frame layout changes. Version 3 is
/// what the Go releases of Portal speak, and this stays compatible with them,
/// except when a PIN is set: that is proved in a new way.
pub const PROTOCOL_VERSION: u32 = 3;

/// Text past this is a file, not something anyone is about to paste. The cap
/// also keeps one control frame inside the transport's read limit even after
/// JSON escaping expands it six-fold.
pub const MAX_CLIPBOARD_BYTES: usize = 128 * 1024;

/// Name prefix of the virtual devices `inject` creates on Linux. `capture`
/// skips them, or a machine would capture and re-forward its own injected
/// input.
pub const VIRTUAL_DEVICE_PREFIX: &str = "portal-virtual";

/// JSON control messages. Unknown types fail to parse and are ignored, which
/// is what lets a newer peer add one without a version bump.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Control {
    /// First message on a connection, from the master. `auth` starts
    /// proving the PIN (see `secure::open`), and is empty when it has none.
    Hello {
        #[serde(default)]
        version: u32,
        #[serde(default)]
        master_name: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        auth: String,
    },
    /// The child's answer to `Hello::auth`, if it has a PIN.
    PinAnswer {
        #[serde(default)]
        auth: String,
    },
    /// The master's proof that it knows the PIN.
    PinProof {
        #[serde(default)]
        auth: String,
    },
    /// The child's reply. Its own `auth` proves the PIN back: without it,
    /// anything answering on the address could accept the session and read
    /// every keystroke.
    HelloAck {
        #[serde(default)]
        version: u32,
        #[serde(default)]
        child_name: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        auth: String,
    },
    /// Child to master: let go, someone pressed Disconnect here.
    ControlRelease,
    Error {
        #[serde(default)]
        reason: String,
    },
    /// Either side's clipboard, at any point in a session.
    Clipboard {
        #[serde(default)]
        text: String,
    },
    /// If files are copied on the receiving side, a list of them may be sent
    /// here (see `paste`). It goes the way any file does, to `port`, but with
    /// `ticket` instead of a PIN. `key` is who has to answer there.
    PasteHere {
        #[serde(default)]
        port: u16,
        #[serde(default)]
        key: String,
        #[serde(default)]
        ticket: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left = 0,
    Right = 1,
    Middle = 2,
}

/// One input event. Keys are USB HID usage ids, so each side only translates
/// to and from its own code space (see `keymap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Move { dx: i16, dy: i16 },
    Button { button: Button, down: bool },
    Scroll { dx: i16, dy: i16 },
    Key { hid: u16, down: bool },
}

impl Event {
    pub fn encode(self) -> Vec<u8> {
        let pair = |kind: u8, x: i16, y: i16| {
            let ([a, b], [c, d]) = (x.to_le_bytes(), y.to_le_bytes());
            vec![kind, a, b, c, d]
        };
        match self {
            Event::Move { dx, dy } => pair(1, dx, dy),
            Event::Button { button, down } => vec![2, button as u8, down as u8],
            Event::Scroll { dx, dy } => pair(3, dx, dy),
            Event::Key { hid, down } => {
                let [a, b] = hid.to_le_bytes();
                vec![4, a, b, down as u8]
            }
        }
    }

    /// Trailing bytes are ignored, so a later version can extend a frame.
    pub fn decode(frame: &[u8]) -> Option<Event> {
        let int = |a: u8, b: u8| i16::from_le_bytes([a, b]);
        Some(match *frame {
            [1, a, b, c, d, ..] => Event::Move { dx: int(a, b), dy: int(c, d) },
            [2, button, state, ..] => Event::Button {
                button: match button {
                    0 => Button::Left,
                    1 => Button::Right,
                    2 => Button::Middle,
                    _ => return None,
                },
                down: state == 1,
            },
            [3, a, b, c, d, ..] => Event::Scroll { dx: int(a, b), dy: int(c, d) },
            [4, a, b, state, ..] => Event::Key { hid: u16::from_le_bytes([a, b]), down: state == 1 },
            _ => return None,
        })
    }

    /// Adds `next` into this event when both are the same kind of relative
    /// motion. Saturates: a merged delta past ±32767 must not flip direction.
    pub fn absorb(&mut self, next: Event) -> bool {
        match (self, next) {
            (Event::Move { dx, dy }, Event::Move { dx: x, dy: y })
            | (Event::Scroll { dx, dy }, Event::Scroll { dx: x, dy: y }) => {
                *dx = dx.saturating_add(x);
                *dy = dy.saturating_add(y);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_round_trip_and_match_the_go_layout() {
        for (event, bytes) in [
            (Event::Move { dx: -5, dy: 7 }, vec![1, 0xFB, 0xFF, 7, 0]),
            (Event::Button { button: Button::Middle, down: true }, vec![2, 2, 1]),
            (Event::Scroll { dx: 0, dy: -1 }, vec![3, 0, 0, 0xFF, 0xFF]),
            (Event::Key { hid: 0xE4, down: false }, vec![4, 0xE4, 0, 0]),
        ] {
            assert_eq!(event.encode(), bytes);
            assert_eq!(Event::decode(&bytes), Some(event));
            assert_eq!(Event::decode(&bytes[..bytes.len() - 1]), None, "short frame accepted");
        }
        assert_eq!(Event::decode(&[]), None);
        assert_eq!(Event::decode(&[9, 0, 0, 0, 0]), None);
        assert_eq!(Event::decode(&[2, 7, 1]), None);
    }

    #[test]
    fn control_messages_match_the_go_json() {
        let hello = Control::Hello { version: 3, master_name: "a".into(), auth: String::new() };
        let json = r#"{"type":"hello","version":3,"master_name":"a"}"#;
        assert_eq!(serde_json::to_string(&hello).unwrap(), json);
        assert_eq!(serde_json::from_str::<Control>(json).unwrap(), hello);
        assert_eq!(serde_json::to_string(&Control::ControlRelease).unwrap(), r#"{"type":"control_release"}"#);
        assert!(serde_json::from_str::<Control>(r#"{"type":"from_the_future"}"#).is_err());
    }

    #[test]
    fn motion_merges_and_saturates() {
        let mut m = Event::Move { dx: 32760, dy: -32760 };
        assert!(m.absorb(Event::Move { dx: 100, dy: -100 }));
        assert_eq!(m, Event::Move { dx: 32767, dy: -32768 });
        assert!(!m.absorb(Event::Scroll { dx: 1, dy: 1 }));
        let mut key = Event::Key { hid: 4, down: true };
        assert!(!key.absorb(key));
    }
}
