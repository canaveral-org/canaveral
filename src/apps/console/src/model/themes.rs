//! A person's colours and the text they can share with someone else.

use serde_json::{Value, json};

use super::palette::{Appearance, Rgb};

pub const TEXT_LIMIT: usize = 4096;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Theme {
    name: String,
    pub background: Rgb,
    pub text: Rgb,
    pub accent: Option<Rgb>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThemeError {
    TooLong,
    Object,
    Name,
    Background,
    Text,
    Accent,
    OrangeText,
    OrangeAccent,
}

impl Theme {
    pub fn from_fields(
        name: &str,
        background: &str,
        text: &str,
        accent: &str,
    ) -> Result<Self, ThemeError> {
        Self::from_value(&json!({
            "name": name,
            "background": background.trim(),
            "text": text.trim(),
            "accent": if accent.trim().is_empty() { None } else { Some(accent.trim()) },
        }))
    }

    pub fn from_text(text: &str) -> Result<Self, ThemeError> {
        if text.len() > TEXT_LIMIT {
            return Err(ThemeError::TooLong);
        }
        let value = serde_json::from_str(text).map_err(|_| ThemeError::Object)?;
        Self::from_value(&value)
    }

    fn from_value(value: &Value) -> Result<Self, ThemeError> {
        let object = value.as_object().ok_or(ThemeError::Object)?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| {
                !name.chars().any(|c| {
                    c.is_control()
                        || matches!(c,
                            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}' |
                            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                        )
                })
            })
            .map(str::trim)
            .filter(|name| name.chars().count() <= 40 && name.chars().any(visible))
            .ok_or(ThemeError::Name)?;
        let colour = |field, error| {
            object
                .get(field)
                .and_then(Value::as_str)
                .and_then(Rgb::from_hex)
                .ok_or(error)
        };
        let theme = Self {
            name: name.into(),
            background: colour("background", ThemeError::Background)?,
            text: colour("text", ThemeError::Text)?,
            accent: match object.get("accent") {
                None | Some(Value::Null) => None,
                Some(_) => Some(colour("accent", ThemeError::Accent)?),
            },
        };
        if theme.text.is_change_orange() {
            return Err(ThemeError::OrangeText);
        }
        if theme.accent.is_some_and(Rgb::is_change_orange) {
            return Err(ThemeError::OrangeAccent);
        }
        Ok(theme)
    }

    fn value(&self) -> Value {
        json!({
            "name": self.name,
            "background": self.background.hex(),
            "text": self.text.hex(),
            "accent": self.accent.map(Rgb::hex),
        })
    }

    pub fn to_text(&self) -> String {
        serde_json::to_string_pretty(&self.value()).expect("theme values are JSON")
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn appearance(&self) -> Appearance {
        self.background.appearance()
    }
}

fn visible(c: char) -> bool {
    !c.is_whitespace()
        && !matches!(c,
            '\u{00ad}' | '\u{034f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' |
            '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200d}' | '\u{2060}'..='\u{2064}' |
            '\u{206a}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}' |
            '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{e0000}'..='\u{e01ef}'
        )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BuiltIn {
    NeutralLight,
    NeutralDark,
    Clay,
    Harbour,
    Moss,
}

impl BuiltIn {
    pub const ALL: [Self; 5] = [
        Self::NeutralLight,
        Self::Clay,
        Self::NeutralDark,
        Self::Harbour,
        Self::Moss,
    ];

    pub fn neutral(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Light => Self::NeutralLight,
            Appearance::Dark => Self::NeutralDark,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::NeutralLight => "neutral-light",
            Self::NeutralDark => "neutral-dark",
            Self::Clay => "clay",
            Self::Harbour => "harbour",
            Self::Moss => "moss",
        }
    }

    pub fn theme(self) -> Theme {
        use super::text::appearance as words;
        let (name, background, text, accent) = match self {
            Self::NeutralLight => (words::NEUTRAL_LIGHT, 0xf6f6f7, 0x1b1b1d, None),
            Self::NeutralDark => (words::NEUTRAL_DARK, 0x131314, 0xededee, None),
            Self::Clay => (words::CLAY, 0xf7f1ea, 0x2b211b, Some(0x8f4a3e)),
            Self::Harbour => (words::HARBOUR, 0x0e171b, 0xe4eef0, Some(0x3fa7b5)),
            Self::Moss => (words::MOSS, 0x141812, 0xe9ede2, Some(0x8fb255)),
        };
        Theme {
            name: name.into(),
            background: Rgb(background),
            text: Rgb(text),
            accent: accent.map(Rgb),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Mode {
    #[default]
    System,
    Light,
    Dark,
}

impl Mode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn appearance(self, system: Appearance) -> Appearance {
        match self {
            Self::System => system,
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Choice {
    BuiltIn(BuiltIn),
    Own(usize),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Themes {
    pub mode: Mode,
    light: Choice,
    dark: Choice,
    own: Vec<Theme>,
}

impl Default for Themes {
    fn default() -> Self {
        Self {
            mode: Mode::System,
            light: Choice::BuiltIn(BuiltIn::NeutralLight),
            dark: Choice::BuiltIn(BuiltIn::NeutralDark),
            own: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recovery {
    Damaged,
    Newer,
}

impl Themes {
    fn identity(&self, theme: &Theme) -> Option<usize> {
        self.own.iter().position(|saved| saved == theme)
    }

    /// Returns false when an original could not be found and the edit became a new theme.
    pub fn save_edit(&mut self, original: Option<&Theme>, theme: Theme) -> bool {
        let index = original.and_then(|original| self.identity(original));
        self.save(index, theme);
        original.is_none() || index.is_some()
    }

    pub fn delete_theme(&mut self, original: &Theme) -> bool {
        if let Some(index) = self.identity(original) {
            self.delete(index);
            true
        } else {
            false
        }
    }

    pub fn select_theme(&mut self, choice: Choice, original: &Theme) -> bool {
        let choice = match choice {
            Choice::BuiltIn(_) => Some(choice),
            Choice::Own(_) => self.identity(original).map(Choice::Own),
        };
        if let Some(choice) = choice {
            self.select(choice);
        }
        choice.is_some()
    }
    pub fn choice(&self, appearance: Appearance) -> Choice {
        match appearance {
            Appearance::Light => self.light,
            Appearance::Dark => self.dark,
        }
    }

    pub fn chosen(&self, appearance: Appearance) -> Theme {
        self.theme(self.choice(appearance))
            .unwrap_or_else(|| BuiltIn::neutral(appearance).theme())
    }

    pub fn theme(&self, choice: Choice) -> Option<Theme> {
        match choice {
            Choice::BuiltIn(built_in) => Some(built_in.theme()),
            Choice::Own(index) => self.own.get(index).cloned(),
        }
    }

    pub fn own(&self) -> &[Theme] {
        &self.own
    }

    pub fn select(&mut self, choice: Choice) {
        if let Some(theme) = self.theme(choice) {
            match theme.appearance() {
                Appearance::Light => self.light = choice,
                Appearance::Dark => self.dark = choice,
            }
        }
    }

    pub fn save(&mut self, index: Option<usize>, theme: Theme) {
        let replacing = index.is_some_and(|index| index < self.own.len());
        let selected = index.is_some_and(|index| {
            self.light == Choice::Own(index) || self.dark == Choice::Own(index)
        });
        let index = match index {
            Some(index) if index < self.own.len() => {
                self.own[index] = theme;
                index
            }
            _ => {
                self.own.push(theme);
                self.own.len() - 1
            }
        };
        let choice = Choice::Own(index);
        if !selected && replacing {
            return;
        }
        match self.own[index].appearance() {
            Appearance::Light if self.dark == choice => self.dark = Self::default().dark,
            Appearance::Dark if self.light == choice => self.light = Self::default().light,
            _ => {}
        }
        self.select(choice);
    }

    pub fn delete(&mut self, index: usize) {
        if index >= self.own.len() {
            return;
        }
        self.own.remove(index);
        let after = |choice, fallback| match choice {
            Choice::Own(chosen) if chosen == index => fallback,
            Choice::Own(chosen) if chosen > index => Choice::Own(chosen - 1),
            _ => choice,
        };
        self.light = after(self.light, Self::default().light);
        self.dark = after(self.dark, Self::default().dark);
    }

    pub fn to_text(&self) -> String {
        let choice = |choice| match choice {
            Choice::BuiltIn(built_in) => json!(built_in.key()),
            Choice::Own(index) => json!(index),
        };
        json!({
            "version": 1,
            "mode": self.mode.key(),
            "light": choice(self.light),
            "dark": choice(self.dark),
            "own": self.own.iter().map(Theme::value).collect::<Vec<_>>(),
        })
        .to_string()
    }

    pub fn recovering(text: &str) -> (Self, Option<Recovery>) {
        let text = text.trim_start_matches('\u{feff}');
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return (Self::default(), Some(Recovery::Damaged));
        };
        match value["version"].as_u64() {
            Some(1) => {}
            Some(version) if version > 1 => return (Self::default(), Some(Recovery::Newer)),
            _ => return (Self::default(), Some(Recovery::Damaged)),
        }
        let mut themes = Self::default();
        let mut damaged = false;
        if let Some(mode) = Mode::ALL
            .into_iter()
            .find(|mode| Some(mode.key()) == value["mode"].as_str())
        {
            themes.mode = mode;
        } else {
            damaged = true;
        }
        let mut indices = Vec::new();
        if let Some(items) = value["own"].as_array() {
            for item in items {
                match Theme::from_value(item) {
                    Ok(item) => {
                        indices.push(Some(themes.own.len()));
                        themes.own.push(item);
                    }
                    Err(_) => {
                        indices.push(None);
                        damaged = true;
                    }
                }
            }
        } else {
            damaged = true;
        }
        for (field, appearance) in [("light", Appearance::Light), ("dark", Appearance::Dark)] {
            let part = &value[field];
            let choice = if let Some(key) = part.as_str() {
                BuiltIn::ALL
                    .into_iter()
                    .find(|item| item.key() == key)
                    .map(Choice::BuiltIn)
            } else {
                part.as_u64()
                    .and_then(|index| usize::try_from(index).ok())
                    .and_then(|index| indices.get(index).copied().flatten())
                    .map(Choice::Own)
            };
            if let Some(choice) = choice.filter(|choice| {
                themes
                    .theme(*choice)
                    .is_some_and(|theme| theme.appearance() == appearance)
            }) {
                themes.select(choice);
            } else {
                damaged = true;
            }
        }
        (themes, damaged.then_some(Recovery::Damaged))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_text_round_trips_and_ignores_unknown_fields() {
        for built_in in BuiltIn::ALL {
            let theme = built_in.theme();
            assert_eq!(Theme::from_text(&theme.to_text()), Ok(theme));
        }
        let text = r##"{"name":"From a friend","background":"#012ABC","text":"#ddddee","link":"https://example.test/","code":{"ignored":true}}"##;
        let theme = Theme::from_text(text).unwrap();
        assert_eq!(theme.name(), "From a friend");
        assert_eq!(theme.background.hex(), "#012abc");
        assert_eq!(theme.accent, None);
        assert!(!theme.to_text().contains("example.test"));
    }

    #[test]
    fn malformed_fields_and_long_text_are_refused() {
        for (text, error) in [
            ("[]", ThemeError::Object),
            ("not JSON", ThemeError::Object),
            ("{}", ThemeError::Name),
            (
                r#"{"name":"A theme","background":42}"#,
                ThemeError::Background,
            ),
            (
                r##"{"name":"A theme","background":"#000000","text":"#fff"}"##,
                ThemeError::Text,
            ),
            (
                r##"{"name":"A theme","background":"#000000","text":"#ffffff","accent":""}"##,
                ThemeError::Accent,
            ),
        ] {
            assert_eq!(Theme::from_text(text), Err(error));
        }
        let name = "é".repeat(40);
        assert!(Theme::from_fields(&name, "#000000", "#ffffff", "").is_ok());
        assert_eq!(
            Theme::from_fields(&(name + "x"), "#000000", "#ffffff", ""),
            Err(ThemeError::Name)
        );
        assert_eq!(
            Theme::from_text(&"é".repeat(TEXT_LIMIT / 2 + 1)),
            Err(ThemeError::TooLong)
        );
        assert_eq!(Rgb::from_hex("#+12345"), None);
    }

    #[test]
    fn removing_or_editing_a_theme_keeps_both_choices_valid() {
        let mut themes = Themes::default();
        themes.save(None, BuiltIn::Harbour.theme());
        themes.save(None, BuiltIn::Clay.theme());
        themes.save(None, BuiltIn::Moss.theme());
        themes.delete(0);
        assert_eq!(themes.choice(Appearance::Light), Choice::Own(0));
        assert_eq!(themes.choice(Appearance::Dark), Choice::Own(1));
        themes.save(Some(1), BuiltIn::Clay.theme());
        assert_eq!(themes.choice(Appearance::Light), Choice::Own(1));
        assert_eq!(
            themes.choice(Appearance::Dark),
            Choice::BuiltIn(BuiltIn::NeutralDark)
        );
        themes.mode = Mode::Light;
        assert_eq!(Themes::recovering(&themes.to_text()), (themes, None));
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn damaged_entries_leave_the_other_themes_and_remap_the_choice() {
        let moss = BuiltIn::Moss.theme().value();
        let clay = BuiltIn::Clay.theme().value();
        let text = json!({
            "version": 1, "mode": "dark", "light": "retired", "dark": 2,
            "own": [clay, {"name":"Missing fields"}, moss],
        });
        let (themes, recovery) = Themes::recovering(&format!("\u{feff}{text}"));
        assert_eq!(recovery, Some(Recovery::Damaged));
        assert_eq!(themes.mode, Mode::Dark);
        assert_eq!(
            themes.own(),
            &[BuiltIn::Clay.theme(), BuiltIn::Moss.theme()]
        );
        assert_eq!(themes.choice(Appearance::Dark), Choice::Own(1));
        assert_eq!(
            themes.chosen(Appearance::Light),
            BuiltIn::NeutralLight.theme()
        );
    }

    #[test]
    fn names_need_visible_text_and_cannot_change_direction() {
        let theme = |name| Theme::from_fields(name, "#131314", "#ededee", "");
        for name in [
            "\u{061c}Name",
            "A\u{200e}",
            "A\u{200f}",
            "A\u{202a}",
            "A\u{202e}",
            "A\u{2066}",
            "A\u{2069}",
            "\u{2028}A",
            "A\u{2029}",
            "\u{200b}\u{3164}\u{115f}\u{1160}\u{ffa0}\u{2800}\u{ad} ",
            "\u{200d}\u{fe0f}",
        ] {
            assert_eq!(theme(name), Err(ThemeError::Name), "{name:?}");
        }
        assert!(theme("👩‍💻 ✈️").is_ok());
    }

    #[test]
    fn stale_edits_and_deletes_use_the_original_and_renames_keep_selection() {
        let mut themes = Themes::default();
        let first = BuiltIn::Harbour.theme();
        let second = BuiltIn::Moss.theme();
        themes.save_edit(None, first.clone());
        themes.save_edit(None, second.clone());
        let mut renamed = first.clone();
        renamed.name = "Renamed harbour".into();
        assert!(themes.save_edit(Some(&first), renamed.clone()));
        assert_eq!(themes.chosen(Appearance::Dark), second);
        assert!(!themes.delete_theme(&first));
        assert_eq!(themes.own(), &[renamed, second.clone()]);
        assert!(!themes.save_edit(Some(&first), first.clone()));
        assert_eq!(themes.own().len(), 3);
        assert_eq!(themes.chosen(Appearance::Dark), first);
        assert!(themes.delete_theme(&second));
        assert_eq!(themes.chosen(Appearance::Dark), first);
    }
}
