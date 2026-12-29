//! Translation between USB HID usage ids (what travels on the wire) and each
//! OS's own key codes. One table for both platforms, so a key can't exist on
//! one side only.

pub const ESCAPE: u16 = 0x29;
pub const KEYPAD_ENTER: u16 = 0x58;
pub const LEFT_CTRL: u16 = 0xE0;
pub const LEFT_SHIFT: u16 = 0xE1;
pub const LEFT_ALT: u16 = 0xE2;
pub const RIGHT_CTRL: u16 = 0xE4;
pub const RIGHT_ALT: u16 = 0xE6;

/// (HID usage, evdev code, Windows virtual key, Windows "extended" flag).
///
/// Extended keys share a virtual key with a numeric-keypad twin and only
/// KEYEVENTF_EXTENDEDKEY tells them apart. Without it, programs that read
/// scancodes (games, terminals) see the keypad key instead. Keypad Enter and
/// Enter are both VK_RETURN, so the flag hangs off the HID usage, not the VK.
#[rustfmt::skip]
const KEYS: &[(u16, u16, u16, bool)] = &[
    (0x04, 30, 0x41, false), // KEY_A
    (0x05, 48, 0x42, false), // KEY_B
    (0x06, 46, 0x43, false), // KEY_C
    (0x07, 32, 0x44, false), // KEY_D
    (0x08, 18, 0x45, false), // KEY_E
    (0x09, 33, 0x46, false), // KEY_F
    (0x0A, 34, 0x47, false), // KEY_G
    (0x0B, 35, 0x48, false), // KEY_H
    (0x0C, 23, 0x49, false), // KEY_I
    (0x0D, 36, 0x4A, false), // KEY_J
    (0x0E, 37, 0x4B, false), // KEY_K
    (0x0F, 38, 0x4C, false), // KEY_L
    (0x10, 50, 0x4D, false), // KEY_M
    (0x11, 49, 0x4E, false), // KEY_N
    (0x12, 24, 0x4F, false), // KEY_O
    (0x13, 25, 0x50, false), // KEY_P
    (0x14, 16, 0x51, false), // KEY_Q
    (0x15, 19, 0x52, false), // KEY_R
    (0x16, 31, 0x53, false), // KEY_S
    (0x17, 20, 0x54, false), // KEY_T
    (0x18, 22, 0x55, false), // KEY_U
    (0x19, 47, 0x56, false), // KEY_V
    (0x1A, 17, 0x57, false), // KEY_W
    (0x1B, 45, 0x58, false), // KEY_X
    (0x1C, 21, 0x59, false), // KEY_Y
    (0x1D, 44, 0x5A, false), // KEY_Z
    (0x1E, 2, 0x31, false), // KEY_1
    (0x1F, 3, 0x32, false), // KEY_2
    (0x20, 4, 0x33, false), // KEY_3
    (0x21, 5, 0x34, false), // KEY_4
    (0x22, 6, 0x35, false), // KEY_5
    (0x23, 7, 0x36, false), // KEY_6
    (0x24, 8, 0x37, false), // KEY_7
    (0x25, 9, 0x38, false), // KEY_8
    (0x26, 10, 0x39, false), // KEY_9
    (0x27, 11, 0x30, false), // KEY_0
    (0x28, 28, 0x0D, false), // KEY_ENTER
    (0x29, 1, 0x1B, false), // KEY_ESC
    (0x2A, 14, 0x08, false), // KEY_BACKSPACE
    (0x2B, 15, 0x09, false), // KEY_TAB
    (0x2C, 57, 0x20, false), // KEY_SPACE
    (0x2D, 12, 0xBD, false), // KEY_MINUS
    (0x2E, 13, 0xBB, false), // KEY_EQUAL
    (0x2F, 26, 0xDB, false), // KEY_LEFTBRACE
    (0x30, 27, 0xDD, false), // KEY_RIGHTBRACE
    (0x31, 43, 0xDC, false), // KEY_BACKSLASH
    (0x33, 39, 0xBA, false), // KEY_SEMICOLON
    (0x34, 40, 0xDE, false), // KEY_APOSTROPHE
    (0x35, 41, 0xC0, false), // KEY_GRAVE
    (0x36, 51, 0xBC, false), // KEY_COMMA
    (0x37, 52, 0xBE, false), // KEY_DOT
    (0x38, 53, 0xBF, false), // KEY_SLASH
    (0x39, 58, 0x14, false), // KEY_CAPSLOCK
    (0x3A, 59, 0x70, false), // KEY_F1
    (0x3B, 60, 0x71, false), // KEY_F2
    (0x3C, 61, 0x72, false), // KEY_F3
    (0x3D, 62, 0x73, false), // KEY_F4
    (0x3E, 63, 0x74, false), // KEY_F5
    (0x3F, 64, 0x75, false), // KEY_F6
    (0x40, 65, 0x76, false), // KEY_F7
    (0x41, 66, 0x77, false), // KEY_F8
    (0x42, 67, 0x78, false), // KEY_F9
    (0x43, 68, 0x79, false), // KEY_F10
    (0x44, 87, 0x7A, false), // KEY_F11
    (0x45, 88, 0x7B, false), // KEY_F12
    (0x46, 99, 0x2C, true), // KEY_SYSRQ
    (0x47, 70, 0x91, false), // KEY_SCROLLLOCK
    (0x48, 119, 0x13, false), // KEY_PAUSE
    (0x49, 110, 0x2D, true), // KEY_INSERT
    (0x4A, 102, 0x24, true), // KEY_HOME
    (0x4B, 104, 0x21, true), // KEY_PAGEUP
    (0x4C, 111, 0x2E, true), // KEY_DELETE
    (0x4D, 107, 0x23, true), // KEY_END
    (0x4E, 109, 0x22, true), // KEY_PAGEDOWN
    (0x4F, 106, 0x27, true), // KEY_RIGHT
    (0x50, 105, 0x25, true), // KEY_LEFT
    (0x51, 108, 0x28, true), // KEY_DOWN
    (0x52, 103, 0x26, true), // KEY_UP
    (0x53, 69, 0x90, true), // KEY_NUMLOCK
    (0x54, 98, 0x6F, true), // KEY_KPSLASH
    (0x55, 55, 0x6A, false), // KEY_KPASTERISK
    (0x56, 74, 0x6D, false), // KEY_KPMINUS
    (0x57, 78, 0x6B, false), // KEY_KPPLUS
    (0x58, 96, 0x0D, true), // KEY_KPENTER
    (0x59, 79, 0x61, false), // KEY_KP1
    (0x5A, 80, 0x62, false), // KEY_KP2
    (0x5B, 81, 0x63, false), // KEY_KP3
    (0x5C, 75, 0x64, false), // KEY_KP4
    (0x5D, 76, 0x65, false), // KEY_KP5
    (0x5E, 77, 0x66, false), // KEY_KP6
    (0x5F, 71, 0x67, false), // KEY_KP7
    (0x60, 72, 0x68, false), // KEY_KP8
    (0x61, 73, 0x69, false), // KEY_KP9
    (0x62, 82, 0x60, false), // KEY_KP0
    (0x63, 83, 0x6E, false), // KEY_KPDOT
    (0x64, 86, 0xE2, false), // KEY_102ND
    (0x65, 127, 0x5D, true), // KEY_COMPOSE
    (0xE0, 29, 0xA2, false), // KEY_LEFTCTRL
    (0xE1, 42, 0xA0, false), // KEY_LEFTSHIFT
    (0xE2, 56, 0xA4, false), // KEY_LEFTALT
    (0xE3, 125, 0x5B, true), // KEY_LEFTMETA
    (0xE4, 97, 0xA3, true), // KEY_RIGHTCTRL
    (0xE5, 54, 0xA1, false), // KEY_RIGHTSHIFT
    (0xE6, 100, 0xA5, true), // KEY_RIGHTALT
    (0xE7, 126, 0x5C, true), // KEY_RIGHTMETA
];

pub fn evdev_to_hid(code: u16) -> Option<u16> {
    KEYS.iter().find(|k| k.1 == code).map(|k| k.0)
}

pub fn hid_to_evdev(hid: u16) -> Option<u16> {
    KEYS.iter().find(|k| k.0 == hid).map(|k| k.1)
}

/// Every evdev key code Portal can inject.
pub fn evdev_codes() -> impl Iterator<Item = u16> {
    KEYS.iter().map(|k| k.1)
}

/// `extended` is LLKHF_EXTENDED from the hook: the only thing separating
/// keypad Enter from Enter.
pub fn vk_to_hid(vk: u16, extended: bool) -> Option<u16> {
    match (vk, extended) {
        (0x0D, true) => Some(KEYPAD_ENTER),
        // Hooks normally report the left/right variants; map the generic
        // modifiers too in case one slips through.
        (0x10, _) => Some(LEFT_SHIFT),
        (0x11, _) => Some(LEFT_CTRL),
        (0x12, _) => Some(LEFT_ALT),
        _ => KEYS.iter().find(|k| k.2 == vk).map(|k| k.0),
    }
}

/// The virtual key for a usage, and whether it needs the extended flag.
pub fn hid_to_vk(hid: u16) -> Option<(u16, bool)> {
    KEYS.iter().find(|k| k.0 == hid).map(|k| (k.2, k.3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_round_trips_on_both_platforms() {
        for &(hid, evdev, vk, extended) in KEYS {
            assert_eq!(evdev_to_hid(evdev), Some(hid));
            assert_eq!(hid_to_evdev(hid), Some(evdev));
            assert_eq!(hid_to_vk(hid), Some((vk, extended)));
            assert_eq!(vk_to_hid(vk, extended), Some(hid));
        }
        assert_eq!(evdev_to_hid(0), None);
        assert_eq!(hid_to_vk(0), None);
        assert_eq!(vk_to_hid(0x0D, false), Some(0x28));
        assert_eq!(vk_to_hid(0x11, false), Some(LEFT_CTRL));
    }
}
