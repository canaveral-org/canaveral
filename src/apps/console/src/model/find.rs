//! Text matching for the window's search.

use icu_normalizer::DecomposingNormalizerBorrowed;
use icu_properties::{props::GeneralCategory, CodePointMapData};

fn fold(text: &str) -> String {
    use GeneralCategory::{EnclosingMark, NonspacingMark, SpacingMark};
    let category = CodePointMapData::<GeneralCategory>::new();
    DecomposingNormalizerBorrowed::new_nfd()
        .normalize_iter(text.chars())
        .filter(|letter| {
            !matches!(
                category.get(*letter),
                EnclosingMark | NonspacingMark | SpacingMark
            )
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// Matches each part of a query anywhere in the name or its project.
pub(crate) struct Query(String);

impl Query {
    pub fn new(text: &str) -> Self {
        Self(fold(text))
    }

    pub fn matches(&self, name: &str, detail: &str) -> bool {
        let name = fold(name);
        let detail = fold(detail);
        self.0
            .split_whitespace()
            .all(|word| name.contains(word) || detail.contains(word))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_parts_of_names_and_projects_without_accents() {
        assert!(Query::new("ecl CAF").matches("Éclair server", "Café Lab"));
        assert!(Query::new("Ås").matches("A\u{30a}se", ""));
        assert!(Query::new("tokyo").matches("Tokyo", ""));
        assert!(!Query::new("ecl second").matches("Éclair server", "Café Lab"));
    }
}
