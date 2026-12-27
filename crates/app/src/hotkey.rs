//! A Marker hotkey: modifiers and one key, and what each place calls it: Steam's `MarkerKey`, Nightcap's
//! settings file, Windows' virtual keys, the GlobalShortcuts portal's trigger and the window's key events.

use std::fmt;
use std::str::FromStr;

/// Windows' `RegisterHotKey` modifiers.
pub const MOD_ALT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_SHIFT: u32 = 4;
pub const MOD_WIN: u32 = 8;

#[derive(Debug, PartialEq, Eq)]
struct Key {
    /// Steam's name without `KEY_`, which is Nightcap's own too.
    name: &'static str,
    /// The browser's `KeyboardEvent.code`.
    code: &'static str,
    /// None: Windows has no virtual key of its own for it.
    vk: Option<u32>,
    /// The XKB keysym's name, for the portal.
    keysym: &'static str,
}

const fn key(name: &'static str, code: &'static str, vk: Option<u32>, keysym: &'static str) -> Key {
    Key { name, code, vk, keysym }
}

#[rustfmt::skip]
const TABLE: &[Key] = &[
    key("A", "KeyA", Some(0x41), "a"),
    key("B", "KeyB", Some(0x42), "b"),
    key("C", "KeyC", Some(0x43), "c"),
    key("D", "KeyD", Some(0x44), "d"),
    key("E", "KeyE", Some(0x45), "e"),
    key("F", "KeyF", Some(0x46), "f"),
    key("G", "KeyG", Some(0x47), "g"),
    key("H", "KeyH", Some(0x48), "h"),
    key("I", "KeyI", Some(0x49), "i"),
    key("J", "KeyJ", Some(0x4A), "j"),
    key("K", "KeyK", Some(0x4B), "k"),
    key("L", "KeyL", Some(0x4C), "l"),
    key("M", "KeyM", Some(0x4D), "m"),
    key("N", "KeyN", Some(0x4E), "n"),
    key("O", "KeyO", Some(0x4F), "o"),
    key("P", "KeyP", Some(0x50), "p"),
    key("Q", "KeyQ", Some(0x51), "q"),
    key("R", "KeyR", Some(0x52), "r"),
    key("S", "KeyS", Some(0x53), "s"),
    key("T", "KeyT", Some(0x54), "t"),
    key("U", "KeyU", Some(0x55), "u"),
    key("V", "KeyV", Some(0x56), "v"),
    key("W", "KeyW", Some(0x57), "w"),
    key("X", "KeyX", Some(0x58), "x"),
    key("Y", "KeyY", Some(0x59), "y"),
    key("Z", "KeyZ", Some(0x5A), "z"),
    key("0", "Digit0", Some(0x30), "0"),
    key("1", "Digit1", Some(0x31), "1"),
    key("2", "Digit2", Some(0x32), "2"),
    key("3", "Digit3", Some(0x33), "3"),
    key("4", "Digit4", Some(0x34), "4"),
    key("5", "Digit5", Some(0x35), "5"),
    key("6", "Digit6", Some(0x36), "6"),
    key("7", "Digit7", Some(0x37), "7"),
    key("8", "Digit8", Some(0x38), "8"),
    key("9", "Digit9", Some(0x39), "9"),
    key("F1", "F1", Some(0x70), "F1"),
    key("F2", "F2", Some(0x71), "F2"),
    key("F3", "F3", Some(0x72), "F3"),
    key("F4", "F4", Some(0x73), "F4"),
    key("F5", "F5", Some(0x74), "F5"),
    key("F6", "F6", Some(0x75), "F6"),
    key("F7", "F7", Some(0x76), "F7"),
    key("F8", "F8", Some(0x77), "F8"),
    key("F9", "F9", Some(0x78), "F9"),
    key("F10", "F10", Some(0x79), "F10"),
    key("F11", "F11", Some(0x7A), "F11"),
    key("F12", "F12", Some(0x7B), "F12"),
    key("F13", "F13", Some(0x7C), "F13"),
    key("F14", "F14", Some(0x7D), "F14"),
    key("F15", "F15", Some(0x7E), "F15"),
    key("F16", "F16", Some(0x7F), "F16"),
    key("F17", "F17", Some(0x80), "F17"),
    key("F18", "F18", Some(0x81), "F18"),
    key("F19", "F19", Some(0x82), "F19"),
    key("F20", "F20", Some(0x83), "F20"),
    key("F21", "F21", Some(0x84), "F21"),
    key("F22", "F22", Some(0x85), "F22"),
    key("F23", "F23", Some(0x86), "F23"),
    key("F24", "F24", Some(0x87), "F24"),
    key("PAD_0", "Numpad0", Some(0x60), "KP_0"),
    key("PAD_1", "Numpad1", Some(0x61), "KP_1"),
    key("PAD_2", "Numpad2", Some(0x62), "KP_2"),
    key("PAD_3", "Numpad3", Some(0x63), "KP_3"),
    key("PAD_4", "Numpad4", Some(0x64), "KP_4"),
    key("PAD_5", "Numpad5", Some(0x65), "KP_5"),
    key("PAD_6", "Numpad6", Some(0x66), "KP_6"),
    key("PAD_7", "Numpad7", Some(0x67), "KP_7"),
    key("PAD_8", "Numpad8", Some(0x68), "KP_8"),
    key("PAD_9", "Numpad9", Some(0x69), "KP_9"),
    key("PAD_DIVIDE", "NumpadDivide", Some(0x6F), "KP_Divide"),
    key("PAD_MULTIPLY", "NumpadMultiply", Some(0x6A), "KP_Multiply"),
    key("PAD_MINUS", "NumpadSubtract", Some(0x6D), "KP_Subtract"),
    key("PAD_PLUS", "NumpadAdd", Some(0x6B), "KP_Add"),
    key("PAD_ENTER", "NumpadEnter", None, "KP_Enter"),
    key("PAD_DECIMAL", "NumpadDecimal", Some(0x6E), "KP_Decimal"),
    key("BACKSPACE", "Backspace", Some(0x08), "BackSpace"),
    key("TAB", "Tab", Some(0x09), "Tab"),
    key("ENTER", "Enter", Some(0x0D), "Return"),
    key("BREAK", "Pause", Some(0x13), "Pause"),
    key("CAPSLOCK", "CapsLock", Some(0x14), "Caps_Lock"),
    key("ESCAPE", "Escape", Some(0x1B), "Escape"),
    key("SPACE", "Space", Some(0x20), "space"),
    key("PAGEUP", "PageUp", Some(0x21), "Prior"),
    key("PAGEDOWN", "PageDown", Some(0x22), "Next"),
    key("END", "End", Some(0x23), "End"),
    key("HOME", "Home", Some(0x24), "Home"),
    key("LEFT", "ArrowLeft", Some(0x25), "Left"),
    key("UP", "ArrowUp", Some(0x26), "Up"),
    key("RIGHT", "ArrowRight", Some(0x27), "Right"),
    key("DOWN", "ArrowDown", Some(0x28), "Down"),
    key("INSERT", "Insert", Some(0x2D), "Insert"),
    key("DELETE", "Delete", Some(0x2E), "Delete"),
    key("PRINTSCREEN", "PrintScreen", Some(0x2C), "Print"),
    key("NUMLOCK", "NumLock", Some(0x90), "Num_Lock"),
    key("SCROLLLOCK", "ScrollLock", Some(0x91), "Scroll_Lock"),
    key("SEMICOLON", "Semicolon", Some(0xBA), "semicolon"),
    key("EQUAL", "Equal", Some(0xBB), "equal"),
    key("COMMA", "Comma", Some(0xBC), "comma"),
    key("MINUS", "Minus", Some(0xBD), "minus"),
    key("PERIOD", "Period", Some(0xBE), "period"),
    key("SLASH", "Slash", Some(0xBF), "slash"),
    key("BACKQUOTE", "Backquote", Some(0xC0), "grave"),
    key("LBRACKET", "BracketLeft", Some(0xDB), "bracketleft"),
    key("BACKSLASH", "Backslash", Some(0xDC), "backslash"),
    key("RBRACKET", "BracketRight", Some(0xDD), "bracketright"),
    key("APOSTROPHE", "Quote", Some(0xDE), "apostrophe"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    key: &'static Key,
}

impl Hotkey {
    /// From Steam's `MarkerKey` (`KEY_PAD_MINUS`, `Ctrl<TAB>KEY_F11`). None: `KEY_NONE`, or a key or
    /// modifier Nightcap has no equivalent of.
    pub fn from_steam(value: &str) -> Option<Hotkey> {
        let mut parts = value.split('\t').map(str::trim);
        let name = parts.next_back()?.strip_prefix("KEY_")?;
        Hotkey::new(name, parts)
    }

    fn new<'a>(name: &str, modifiers: impl Iterator<Item = &'a str>) -> Option<Hotkey> {
        let key = TABLE.iter().find(|k| k.name == name)?;
        let mut hotkey = Hotkey { ctrl: false, alt: false, shift: false, win: false, key };
        for modifier in modifiers {
            match modifier.to_ascii_lowercase().as_str() {
                "ctrl" => hotkey.ctrl = true,
                "alt" => hotkey.alt = true,
                "shift" => hotkey.shift = true,
                "win" => hotkey.win = true,
                _ => return None,
            }
        }
        Some(hotkey)
    }

    /// From a key event of the window.
    pub fn from_code(code: &str, ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<Hotkey> {
        let key = TABLE.iter().find(|k| k.code == code)?;
        Some(Hotkey { ctrl, alt, shift, win, key })
    }

    /// `RegisterHotKey`'s modifiers and virtual key. None: Windows has no such key.
    pub fn windows(&self) -> Option<(u32, u32)> {
        let flags = [(self.ctrl, MOD_CONTROL), (self.alt, MOD_ALT), (self.shift, MOD_SHIFT), (self.win, MOD_WIN)];
        let modifiers = flags.iter().filter(|(on, _)| *on).fold(0, |all, (_, flag)| all | flag);
        Some((modifiers, self.key.vk?))
    }

    /// The trigger the GlobalShortcuts portal is asked to prefer (the XDG shortcuts specification).
    pub fn portal_trigger(&self) -> String {
        let trigger = self.joined(["CTRL", "ALT", "SHIFT", "LOGO"], self.key.keysym);
        // KDE takes a keypad's keysym for the main block's key unless the trigger says NUM
        match trigger.rsplit_once("KP_") {
            Some((modifiers, key)) => format!("{modifiers}NUM+KP_{key}"),
            None => trigger,
        }
    }

    /// Whether a desktop's words for a bound key (Qt's, as KDE's portal gives them, perhaps in German) name
    /// this one. False for words it can't tell.
    pub fn described_as(&self, words: &str) -> bool {
        let key = match self.key.name.strip_prefix("PAD_") {
            Some(pad) => {
                let symbol = match pad {
                    "MINUS" => "-",
                    "PLUS" => "+",
                    "MULTIPLY" => "*",
                    "DIVIDE" => "/",
                    "DECIMAL" => ".",
                    other => other,
                };
                format!("Num+{symbol}")
            }
            None => match self.key.name {
                "PAGEUP" => "PgUp".into(),
                "PAGEDOWN" => "PgDown".into(),
                "INSERT" => "Ins".into(),
                "DELETE" => "Del".into(),
                "PRINTSCREEN" => "Print".into(),
                name => match self.key.keysym {
                    // punctuation is shown as the character itself
                    "semicolon" => ";".into(),
                    "equal" => "=".into(),
                    "comma" => ",".into(),
                    "minus" => "-".into(),
                    "period" => ".".into(),
                    "slash" => "/".into(),
                    "grave" => "`".into(),
                    "bracketleft" => "[".into(),
                    "bracketright" => "]".into(),
                    "backslash" => "\\".into(),
                    "apostrophe" => "'".into(),
                    _ => name.into(),
                },
            },
        };
        // Qt's order
        let on = [self.win, self.ctrl, self.alt, self.shift];
        let mut expected: Vec<&str> =
            ["meta", "ctrl", "alt", "shift"].into_iter().zip(on).filter_map(|(n, on)| on.then_some(n)).collect();
        expected.push(&key);
        let plain = |text: &str| {
            let text = text.to_ascii_lowercase().replace([' ', '_'], "");
            text.replace("strg", "ctrl").replace("umschalt", "shift")
        };
        plain(&expected.join("+")) == plain(words)
    }

    fn joined(&self, names: [&str; 4], key: &str) -> String {
        let on = [self.ctrl, self.alt, self.shift, self.win];
        let mut parts: Vec<_> = names.into_iter().zip(on).filter_map(|(n, on)| on.then_some(n)).collect();
        parts.push(key);
        parts.join("+")
    }
}

/// Nightcap's own form, in the settings file and the window: `Ctrl+Alt+F11`, `PAD_MINUS`.
impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.joined(["Ctrl", "Alt", "Shift", "Win"], self.key.name))
    }
}

impl FromStr for Hotkey {
    type Err = ();

    fn from_str(text: &str) -> Result<Hotkey, ()> {
        let mut parts = text.split('+');
        let name = parts.next_back().ok_or(())?;
        Hotkey::new(name, parts).ok_or(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steam(value: &str) -> Hotkey {
        Hotkey::from_steam(value).unwrap_or_else(|| panic!("{value} has no equivalent"))
    }

    /// (Steam's value, Nightcap's own form, Windows modifiers and virtual key, portal trigger)
    const KEYS: &[(&str, &str, (u32, u32), &str)] = &[
        ("KEY_PAD_MINUS", "PAD_MINUS", (0, 0x6D), "NUM+KP_Subtract"),
        ("KEY_F12", "F12", (0, 0x7B), "F12"),
        ("Ctrl\tKEY_F11", "Ctrl+F11", (MOD_CONTROL, 0x7A), "CTRL+F11"),
        ("Shift\tAlt\tKEY_M", "Alt+Shift+M", (MOD_ALT | MOD_SHIFT, 0x4D), "ALT+SHIFT+m"),
        ("KEY_5", "5", (0, 0x35), "5"),
        ("KEY_PAD_7", "PAD_7", (0, 0x67), "NUM+KP_7"),
        ("KEY_PAD_PLUS", "PAD_PLUS", (0, 0x6B), "NUM+KP_Add"),
        ("KEY_INSERT", "INSERT", (0, 0x2D), "Insert"),
        ("KEY_PAGEDOWN", "PAGEDOWN", (0, 0x22), "Next"),
        ("KEY_BACKQUOTE", "BACKQUOTE", (0, 0xC0), "grave"),
        ("KEY_SCROLLLOCK", "SCROLLLOCK", (0, 0x91), "Scroll_Lock"),
    ];

    #[test]
    fn steams_key_becomes_windows_virtual_keys_and_a_portal_trigger() {
        for (value, ours, windows, portal) in KEYS {
            let key = steam(value);
            assert_eq!(key.to_string(), *ours, "{value}");
            assert_eq!(key.windows(), Some(*windows), "{value}");
            assert_eq!(key.portal_trigger(), *portal, "{value}");
        }
    }

    #[test]
    fn a_desktops_words_for_a_key_are_recognised() {
        for (ours, words) in [
            ("F9", "F9"),
            ("Ctrl+F11", "Strg+F11"),
            ("Alt+Shift+M", "Alt+Umschalt+M"),
            ("PAD_MINUS", "Num+-"),
            ("PAD_PLUS", "Num++"),
            ("PAGEDOWN", "PgDown"),
            ("SCROLLLOCK", "ScrollLock"),
            ("BACKQUOTE", "`"),
            ("Ctrl+Win+A", "Meta+Ctrl+A"),
        ] {
            assert!(ours.parse::<Hotkey>().unwrap().described_as(words), "{ours} as {words}");
        }
        assert!(!"F9".parse::<Hotkey>().unwrap().described_as("F8"));
        assert!(!"F9".parse::<Hotkey>().unwrap().described_as("Ctrl+F9"));
        assert!(!"PAD_MINUS".parse::<Hotkey>().unwrap().described_as("-"));
    }

    #[test]
    fn no_key_or_one_with_no_equivalent_is_none() {
        for value in ["KEY_NONE", "", "KEY_WHEEL_UP", "Ctrl\tKEY_NONE", "Hyper\tKEY_A", "KEY_LSHIFT"] {
            assert_eq!(Hotkey::from_steam(value), None, "{value:?}");
        }
    }

    #[test]
    fn the_keypads_enter_has_no_windows_key_of_its_own() {
        let key = steam("KEY_PAD_ENTER");
        assert_eq!(key.portal_trigger(), "NUM+KP_Enter");
        assert_eq!(key.windows(), None);
    }

    #[test]
    fn the_own_form_reads_back() {
        for (value, ours, ..) in KEYS {
            assert_eq!(ours.parse::<Hotkey>().ok(), Some(steam(value)), "{ours}");
        }
        assert!("Ctrl+".parse::<Hotkey>().is_err());
        assert!("Ctrl".parse::<Hotkey>().is_err());
    }

    #[test]
    fn a_key_pressed_in_the_window_is_named_by_its_dom_code() {
        let combo = Hotkey::from_code("NumpadSubtract", false, false, false, false).unwrap();
        assert_eq!(combo, steam("KEY_PAD_MINUS"));
        let combo = Hotkey::from_code("KeyM", true, true, false, true).unwrap();
        assert_eq!(combo.to_string(), "Ctrl+Alt+Win+M");
        assert_eq!(combo.windows(), Some((MOD_CONTROL | MOD_ALT | MOD_WIN, 0x4D)));
        assert_eq!(combo.portal_trigger(), "CTRL+ALT+LOGO+m");
        assert_eq!(Hotkey::from_code("ControlLeft", true, false, false, false), None);
    }
}
