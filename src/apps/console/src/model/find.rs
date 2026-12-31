//! Text matching for the window's search.

use icu_normalizer::DecomposingNormalizerBorrowed;
use icu_properties::{CodePointMapData, props::GeneralCategory};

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
        .fold(String::new(), |mut folded, letter| {
            match letter {
                'ø' => folded.push('o'),
                'ł' => folded.push('l'),
                'đ' => folded.push('d'),
                'ß' => folded.push_str("ss"),
                _ => folded.push(letter),
            }
            folded
        })
}

/// Matches each part of a query anywhere in the name or its project.
pub(crate) struct Query(String);

impl Query {
    pub(crate) fn new(text: &str) -> Self {
        Self(fold(text))
    }

    pub(crate) fn rank(&self, name: &str, detail: &str) -> Option<u8> {
        self.rank_with_words([name, ""], [detail, ""])
    }

    pub(crate) fn rank_with_words(&self, names: [&str; 2], details: [&str; 2]) -> Option<u8> {
        let names = names.map(fold);
        let details = details.map(fold);
        self.0.split_whitespace().try_fold(0, |worst, word| {
            let rank = if names.iter().any(|name| name.starts_with(word)) {
                0
            } else if names
                .iter()
                .flat_map(|name| name.split(|letter: char| !letter.is_alphanumeric()))
                .any(|part| part.starts_with(word))
            {
                1
            } else if names.iter().any(|name| name.contains(word)) {
                2
            } else if details.iter().any(|detail| detail.contains(word)) {
                3
            } else {
                return None;
            };
            Some(worst.max(rank))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_parts_of_names_and_projects_without_accents() {
        assert_eq!(
            Query::new("lodz ost duss").rank("Łódź Øst Đuß", ""),
            Some(1)
        );
        assert_eq!(Query::new("web").rank("Website", "Web"), Some(0));
        assert_eq!(Query::new("web").rank("The website", ""), Some(1));
        assert_eq!(Query::new("web").rank("Mywebsite", ""), Some(2));
        assert_eq!(Query::new("web").rank("Front", "Web"), Some(3));
        assert!(
            Query::new("ecl CAF")
                .rank("Éclair server", "Café Lab")
                .is_some()
        );
        assert!(Query::new("Ås").rank("A\u{30a}se", "").is_some());
        assert!(Query::new("tokyo").rank("Tokyo", "").is_some());
        assert!(
            Query::new("ecl second")
                .rank("Éclair server", "Café Lab")
                .is_none()
        );
    }
}
