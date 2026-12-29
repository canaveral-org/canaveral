//! The keys of a simulator's keyboard, which has the layout of a US one and names
//! each key by where it is.

/// What each key writes, without and with Shift.
const WRITES: [(&str, &str); 22] = [
    ("`~", "Backquote"),
    ("1!", "Digit1"),
    ("2@", "Digit2"),
    ("3#", "Digit3"),
    ("4$", "Digit4"),
    ("5%", "Digit5"),
    ("6^", "Digit6"),
    ("7&", "Digit7"),
    ("8*", "Digit8"),
    ("9(", "Digit9"),
    ("0)", "Digit0"),
    ("-_", "Minus"),
    ("=+", "Equal"),
    ("[{", "BracketLeft"),
    ("]}", "BracketRight"),
    ("\\|", "Backslash"),
    (";:", "Semicolon"),
    ("'\"", "Quote"),
    (",<", "Comma"),
    (".>", "Period"),
    ("/?", "Slash"),
    (" ", "Space"),
];

/// The key for a keysym of [`super::screen_keys`], if a simulator has it.
pub fn code(keysym: u32) -> Option<String> {
    if let Some(character) = char::from_u32(keysym).filter(|_| keysym < 0x7f) {
        if character.is_ascii_alphabetic() {
            return Some(format!("Key{}", character.to_ascii_uppercase()));
        }
        return WRITES
            .iter()
            .find(|(writes, _)| writes.contains(character))
            .map(|(_, code)| (*code).to_owned());
    }
    if (0xffbe..=0xffc9).contains(&keysym) {
        return Some(format!("F{}", keysym - 0xffbd));
    }
    let code = match keysym {
        0xff08 => "Backspace",
        0xff09 => "Tab",
        0xff0d => "Enter",
        0xff1b => "Escape",
        0xff50 => "Home",
        0xff51 => "ArrowLeft",
        0xff52 => "ArrowUp",
        0xff53 => "ArrowRight",
        0xff54 => "ArrowDown",
        0xff55 => "PageUp",
        0xff56 => "PageDown",
        0xff57 => "End",
        0xff63 => "Insert",
        0xffff => "Delete",
        0xffe1 => "ShiftLeft",
        0xffe3 => "ControlLeft",
        0xffe9 => "AltLeft",
        _ => return None,
    };
    Some(code.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_character_of_a_us_keyboard_has_its_key() {
        for keysym in 0x20..0x7f {
            assert!(code(keysym).is_some(), "{keysym:#x}");
        }
        for (typed, key) in [
            ('a', "KeyA"),
            ('Z', "KeyZ"),
            ('7', "Digit7"),
            ('&', "Digit7"),
            (' ', "Space"),
            ('?', "Slash"),
        ] {
            assert_eq!(code(typed.into()).as_deref(), Some(key));
        }
        assert_eq!(code(0xffbe).as_deref(), Some("F1"));
        assert_eq!(code(0xffc9).as_deref(), Some("F12"));
        assert_eq!(code(0xff08).as_deref(), Some("Backspace"));
        assert_eq!(code(0xffe1).as_deref(), Some("ShiftLeft"));
        assert_eq!(code(0x7f), None);
        assert_eq!(code(0xffca), None);
    }
}
