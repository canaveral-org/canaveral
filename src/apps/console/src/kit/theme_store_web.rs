//! The browser's store for the person's appearance choices. A page does one
//! thing at a time, so reading, changing and writing need no lock.

use std::path::PathBuf;

use super::theme::{Edit, Said};
use crate::{
    browser,
    model::themes::{Recovery, Themes},
};

#[derive(Clone)]
pub(super) struct Store(pub PathBuf);

pub(super) struct Changed {
    pub themes: Themes,
    pub recovery: Option<(Recovery, PathBuf)>,
    pub kept: bool,
    pub said: Said,
}

impl Store {
    pub fn load(&self) -> (Themes, Option<Recovery>) {
        browser::read(&self.0).map_or_else(Default::default, |text| Themes::recovering(&text))
    }

    /// Makes a change to what the browser has, after the ones that could not
    /// be saved before. Another tab may have changed it meanwhile.
    pub fn change(
        &self,
        _shown: Themes,
        unsaved: &[Edit],
        edit: &dyn Fn(&mut Themes) -> Said,
    ) -> Changed {
        let (mut themes, recovery) = self.load();
        let mut found = None;
        for earlier in unsaved {
            if let Said::Shown(text) = earlier(&mut themes) {
                found = Some(text);
            }
        }
        let said = match (edit(&mut themes), found) {
            (Said::Heard(_), Some(text)) => Said::Shown(text),
            (said, _) => said,
        };
        let mut old = None;
        let mut safe = true;
        if let Some(reason) = recovery {
            // Keep what could not be read before writing over it.
            let copy = self.0.with_extension("damaged.json");
            safe = browser::read(&self.0).is_some_and(|text| browser::write(&copy, &text));
            old = Some((reason, if safe { copy } else { self.0.clone() }));
        }
        Changed {
            kept: safe && browser::write(&self.0, &themes.to_text()),
            themes,
            recovery: old,
            said,
        }
    }
}
