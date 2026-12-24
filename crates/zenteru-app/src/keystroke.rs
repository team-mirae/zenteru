//! What a `keystroke` event says about the key behind the text: its macOS
//! virtual key code and the modifiers held with it.

use zenteru_term::json::Json;

/// Device-independent bits of NSEvent.modifierFlags, and iTerm2's names for
/// them (`iterm2.Modifier`), in its order. The arrows and the function keys
/// always have `function`; the arrows and the keypad have `numpad`.
const MODIFIERS: [(u64, &str); 6] = [(1 << 18, "control"), (1 << 19, "option"), (1 << 20, "command"), (1 << 17, "shift"), (1 << 23, "function"), (1 << 21, "numpad")];

/// A key press: what is sent to a session while it is handled came from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Press {
    pub code: u16,
    /// Raw modifierFlags.
    pub flags: u64,
}

impl Press {
    fn modifiers(self) -> impl Iterator<Item = &'static str> {
        MODIFIERS.into_iter().filter(move |(bit, _)| self.flags & bit != 0).map(|(_, name)| name)
    }
}

/// The event's data. Text that no key press typed (a paste, a dropped path)
/// has no modifiers and a `key_code` of null: 0 is the A key.
pub fn event(sid: &str, characters: &[u8], press: Option<Press>) -> Json {
    Json::obj()
        .with("session_id", sid)
        .with("characters", String::from_utf8_lossy(characters).into_owned())
        .with("modifiers", Json::Arr(press.into_iter().flat_map(Press::modifiers).map(Json::from).collect()))
        .with("key_code", press.map(|p| p.code as i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(flags: u64) -> Vec<&'static str> {
        Press { code: 0, flags }.modifiers().collect()
    }

    #[test]
    fn modifiers_have_iterm2_names() {
        assert_eq!(names(0), [""; 0]);
        // Left ⌃ held: its device-dependent bit and caps lock say nothing.
        assert_eq!(names(1 << 18 | 1 << 16 | 0x101), ["control"]);
        assert_eq!(names(1 << 17 | 1 << 18 | 1 << 19 | 1 << 20), ["control", "option", "command", "shift"]);
        // ⇧↑
        assert_eq!(names(1 << 17 | 1 << 21 | 1 << 23), ["shift", "function", "numpad"]);
    }

    #[test]
    fn the_a_key_is_not_no_key() {
        let a = event("s1", b"a", Some(Press { code: 0, flags: 0 }));
        assert_eq!((a.get("key_code").as_i64(), a.get("modifiers").as_arr().len()), (Some(0), 0));
        let pasted = event("s1", "안녕".as_bytes(), None);
        assert!(pasted.get("key_code").is_null());
        assert_eq!(pasted.get("characters").as_str(), Some("안녕"));
        let ctrl_c = event("s1", b"\x03", Some(Press { code: 8, flags: 1 << 18 }));
        assert_eq!((ctrl_c.get("key_code").as_i64(), ctrl_c.get("modifiers").as_arr()[0].as_str()), (Some(8), Some("control")));
    }
}
