//! What a person types, as the keys of the machine on the screen. The screen's
//! protocol names a key by the X11 keysym of what it writes, and the machine
//! finds the key of a US keyboard that writes it. So that is the keyboard to
//! choose inside the machine, whatever keyboard the person has.

/// A keysym that goes down or up.
pub type Press = (u32, bool);

const SHIFT: u32 = 0xffe1;
const CONTROL: u32 = 0xffe3;
const ALT: u32 = 0xffe9;
const DELETE: u32 = 0xffff;

/// Control, Alt and Delete together, which many systems answer to with a
/// sign-in or a restart, and which a person's own computer often keeps.
pub const CONTROL_ALT_DELETE: [Press; 6] = [
    (CONTROL, true),
    (ALT, true),
    (DELETE, true),
    (DELETE, false),
    (ALT, false),
    (CONTROL, false),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
}

/// One key as the person's computer describes it.
#[derive(Clone, Copy, Debug)]
pub struct Stroke<'a> {
    pub modifiers: Modifiers,
    /// The name of the key, such as `a`, `7` or `enter`.
    pub key: &'a str,
    /// What it writes with the modifiers held.
    pub writes: Option<&'a str>,
    /// Whether Alt helps to write characters, as Option does on a Mac.
    pub alt_writes: bool,
}

/// The keys that are down on the machine.
#[derive(Debug, Default)]
pub struct Keys {
    modifiers: Modifiers,
    held: Vec<(String, u32)>,
}

impl Keys {
    /// Presses and releases the modifiers that changed.
    pub fn modifiers(&mut self, now: Modifiers) -> Vec<Press> {
        let was = std::mem::replace(&mut self.modifiers, now);
        [
            (SHIFT, was.shift, now.shift),
            (CONTROL, was.control, now.control),
            (ALT, was.alt, now.alt),
        ]
        .into_iter()
        .filter(|(_, was, now)| was != now)
        .map(|(keysym, _, now)| (keysym, now))
        .collect()
    }

    /// Presses a key, again when it is held for long. A key that the machine's
    /// keyboard does not have presses nothing.
    pub fn down(&mut self, stroke: Stroke<'_>) -> Vec<Press> {
        let mut presses = self.modifiers(stroke.modifiers);
        if let Some(keysym) = named(stroke.key) {
            self.hold(stroke.key, keysym);
            presses.push((keysym, true));
            return presses;
        }
        let Modifiers {
            shift,
            control,
            alt,
        } = stroke.modifiers;
        let written = stroke
            .writes
            .and_then(single)
            .filter(char::is_ascii_graphic);
        // On such a keyboard Alt is part of writing a character when that is
        // another one than the key's own.
        let composed = alt
            && stroke.alt_writes
            && written.is_some_and(|written| {
                single(stroke.key).is_none_or(|key| !key.eq_ignore_ascii_case(&written))
            });
        let plain = (!control && !alt) || composed;
        let written = match written {
            Some(written) if plain => written,
            // A shortcut is about the key, whatever it would write.
            _ if !plain => match single(stroke.key).filter(char::is_ascii_graphic) {
                Some(key) => {
                    let keysym = u32::from(key.to_ascii_lowercase());
                    self.hold(stroke.key, keysym);
                    presses.push((keysym, true));
                    return presses;
                }
                None => return presses,
            },
            _ => return presses,
        };
        let keysym = u32::from(written);
        let needs_shift = shifted(written);
        if needs_shift == shift && !composed {
            self.hold(stroke.key, keysym);
            presses.push((keysym, true));
            return presses;
        }
        // Another keyboard writes this with other modifiers than a US one, so
        // the machine gets those for as long as this key takes.
        let mut around = Vec::new();
        if composed {
            around.push((ALT, false));
        }
        if needs_shift != shift {
            around.push((SHIFT, needs_shift));
        }
        presses.extend(&around);
        presses.extend([(keysym, true), (keysym, false)]);
        presses.extend(around.iter().rev().map(|(keysym, down)| (*keysym, !down)));
        presses
    }

    /// Releases a key. One that is unknown here has another name than when it
    /// went down, because a modifier changed in between. Then every key goes
    /// up, since one that stays down repeats without end.
    pub fn up(&mut self, key: &str) -> Vec<Press> {
        match self.held.iter().position(|(held, _)| held == key) {
            Some(index) => vec![(self.held.remove(index).1, false)],
            None => self.held.drain(..).map(|(_, held)| (held, false)).collect(),
        }
    }

    /// Releases everything, for when the person goes elsewhere.
    pub fn release(&mut self) -> Vec<Press> {
        let mut presses: Vec<_> = self.held.drain(..).map(|(_, held)| (held, false)).collect();
        presses.extend(self.modifiers(Modifiers::default()));
        presses
    }

    fn hold(&mut self, key: &str, keysym: u32) {
        if !self.held.iter().any(|(held, _)| held == key) {
            self.held.push((key.to_owned(), keysym));
        }
    }
}

/// The only character of a text.
fn single(text: &str) -> Option<char> {
    let mut characters = text.chars();
    characters.next().filter(|_| characters.next().is_none())
}

/// Whether a US keyboard needs Shift to write an ASCII character.
fn shifted(character: char) -> bool {
    character.is_ascii_uppercase() || "~!@#$%^&*()_+{}|:\"<>?".contains(character)
}

/// The keysym of a key that writes no character, and of the space bar.
fn named(key: &str) -> Option<u32> {
    if let Some(number) = key
        .strip_prefix('f')
        .and_then(|rest| rest.parse::<u32>().ok())
    {
        return (1..=12).contains(&number).then(|| 0xffbd + number);
    }
    Some(match key {
        "space" => 0x20,
        "backspace" => 0xff08,
        "tab" => 0xff09,
        "enter" => 0xff0d,
        "escape" => 0xff1b,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        "end" => 0xff57,
        "insert" => 0xff63,
        "delete" => DELETE,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers {
        shift: false,
        control: false,
        alt: false,
    };
    const WITH_SHIFT: Modifiers = Modifiers {
        shift: true,
        ..NONE
    };
    const WITH_ALT: Modifiers = Modifiers { alt: true, ..NONE };

    fn stroke<'a>(modifiers: Modifiers, key: &'a str, writes: Option<&'a str>) -> Stroke<'a> {
        Stroke {
            modifiers,
            key,
            writes,
            alt_writes: false,
        }
    }

    fn sym(character: char) -> u32 {
        u32::from(character)
    }

    #[test]
    fn a_us_keyboard_types_as_it_is() {
        let mut keys = Keys::default();
        assert_eq!(keys.down(stroke(NONE, "a", Some("a"))), [(sym('a'), true)]);
        assert_eq!(keys.up("a"), [(sym('a'), false)]);
        assert_eq!(
            keys.down(stroke(WITH_SHIFT, "a", Some("A"))),
            [(SHIFT, true), (sym('A'), true)]
        );
        // Held for long, it goes down again and up once.
        assert_eq!(
            keys.down(stroke(WITH_SHIFT, "a", Some("A"))),
            [(sym('A'), true)]
        );
        assert_eq!(keys.up("a"), [(sym('A'), false)]);
        assert_eq!(keys.modifiers(NONE), [(SHIFT, false)]);
        assert_eq!(
            keys.down(stroke(NONE, "enter", Some("\n"))),
            [(0xff0d, true)]
        );
        assert_eq!(keys.down(stroke(NONE, "f12", None)), [(0xffc9, true)]);
        assert_eq!(keys.down(stroke(NONE, "f13", None)), []);
    }

    /// `/` is Shift and 7 on a German keyboard, and Shift with the key for `/`
    /// would write `?` on the machine.
    #[test]
    fn another_keyboard_writes_the_same_characters() {
        let mut keys = Keys::default();
        assert_eq!(
            keys.down(stroke(WITH_SHIFT, "7", Some("/"))),
            [
                (SHIFT, true),
                (SHIFT, false),
                (sym('/'), true),
                (sym('/'), false),
                (SHIFT, true),
            ]
        );
        assert_eq!(keys.up("7"), []);
        // `!` has its own key on a French keyboard.
        assert_eq!(keys.modifiers(NONE), [(SHIFT, false)]);
        assert_eq!(
            keys.down(stroke(NONE, "!", Some("!"))),
            [
                (SHIFT, true),
                (sym('!'), true),
                (sym('!'), false),
                (SHIFT, false),
            ]
        );
        // The machine's keyboard has no key for this.
        assert_eq!(keys.down(stroke(NONE, "é", Some("é"))), []);
    }

    #[test]
    fn option_writes_characters_on_a_mac_and_is_alt_otherwise() {
        let mut keys = Keys::default();
        let mut option = stroke(WITH_ALT, "l", Some("@"));
        option.alt_writes = true;
        assert_eq!(
            keys.down(option),
            [
                (ALT, true),
                (ALT, false),
                (SHIFT, true),
                (sym('@'), true),
                (sym('@'), false),
                (SHIFT, false),
                (ALT, true),
            ]
        );
        option = stroke(WITH_ALT, "s", Some("ß"));
        option.alt_writes = true;
        assert_eq!(keys.down(option), [(sym('s'), true)]);
        assert_eq!(keys.up("s"), [(sym('s'), false)]);
        // Elsewhere Alt never writes.
        assert_eq!(
            keys.down(stroke(WITH_ALT, "l", Some("@"))),
            [(sym('l'), true)]
        );
    }

    #[test]
    fn a_shortcut_presses_the_key_with_its_modifiers() {
        let mut keys = Keys::default();
        let control = Modifiers {
            control: true,
            ..NONE
        };
        assert_eq!(
            keys.down(stroke(control, "c", None)),
            [(CONTROL, true), (sym('c'), true)]
        );
    }

    #[test]
    fn no_key_stays_down_when_a_person_leaves_or_its_name_changes() {
        let mut keys = Keys::default();
        keys.down(stroke(WITH_SHIFT, "!", Some("!")));
        assert_eq!(keys.up("1"), [(sym('!'), false)]);
        keys.down(stroke(WITH_SHIFT, "a", Some("A")));
        assert_eq!(keys.release(), [(sym('A'), false), (SHIFT, false)]);
        assert_eq!(keys.release(), []);
    }
}
