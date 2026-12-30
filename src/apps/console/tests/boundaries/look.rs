//! Which parts of the Console are allowed to set its appearance.

use std::{collections::BTreeMap, fs, path::Path};

use super::files;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a str),
    Number,
    Mark(u8),
}

use Token::{Mark, Number, Word};

/// Only names and punctuation matter here. A measurement in prose, a format
/// string or a commented-out call is not a measurement made by the program.
fn tokens(source: &str) -> Vec<Token<'_>> {
    let mut found = Vec::new();
    let bytes = source.as_bytes();
    let mut at = 0;
    while let Some(&next) = bytes.get(at) {
        let start = at;
        at += 1;
        match next {
            b'/' if bytes.get(at) == Some(&b'/') => {
                at += source[at..].find('\n').unwrap_or(bytes.len() - at);
            }
            b'/' if bytes.get(at) == Some(&b'*') => {
                at += 1;
                let mut depth = 1;
                while depth > 0 && at < bytes.len() {
                    match bytes.get(at..at + 2) {
                        Some(b"/*") => {
                            depth += 1;
                            at += 2;
                        }
                        Some(b"*/") => {
                            depth -= 1;
                            at += 2;
                        }
                        _ => at += 1,
                    }
                }
            }
            b'"' => {
                while let Some(&byte) = bytes.get(at) {
                    at += 1;
                    if byte == b'"' {
                        break;
                    }
                    if byte == b'\\' {
                        at = (at + 1).min(bytes.len());
                    }
                }
            }
            b'r' if bytes
                .get(at)
                .is_some_and(|byte| matches!(byte, b'#' | b'"')) =>
            {
                let hashes = bytes[at..].iter().take_while(|byte| **byte == b'#').count();
                if bytes.get(at + hashes) == Some(&b'"') {
                    at += hashes + 1;
                    let end = format!("\"{}", "#".repeat(hashes));
                    at = source[at..]
                        .find(&end)
                        .map_or(bytes.len(), |offset| at + offset + end.len());
                } else {
                    found.push(Word(&source[start..at]));
                }
            }
            b'\'' if bytes.get(at + 1) == Some(&b'\'') => at += 2,
            b'\'' if bytes.get(at) == Some(&b'\\') => {
                at = bytes[at + 1..]
                    .iter()
                    .position(|byte| *byte == b'\'')
                    .map_or(bytes.len(), |offset| at + offset + 2);
            }
            b'0'..=b'9' => {
                while bytes
                    .get(at)
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
                {
                    at += 1;
                }
                found.push(Number);
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                while bytes
                    .get(at)
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                {
                    at += 1;
                }
                found.push(Word(&source[start..at]));
            }
            _ if !next.is_ascii_whitespace() => found.push(Mark(next)),
            _ => {}
        }
    }
    found
}

fn within(path: &Path, relative: &str) -> bool {
    path.ends_with(relative)
}

fn visual_method(method: &str) -> bool {
    let base = method
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .trim_end_matches('_');
    matches!(
        base,
        "bg" | "fill"
            | "color"
            | "text_color"
            | "background"
            | "foreground"
            | "border"
            | "border_color"
            | "border_b"
            | "border_t"
            | "border_l"
            | "border_r"
            | "rounded"
            | "shadow"
            | "font"
            | "font_family"
            | "font_size"
            | "font_weight"
            | "text_size"
            | "line_height"
            | "opacity"
            | "size"
            | "w"
            | "h"
            | "min_w"
            | "min_h"
            | "max_w"
            | "max_h"
            | "p"
            | "px"
            | "py"
            | "pt"
            | "pb"
            | "pl"
            | "pr"
            | "m"
            | "mx"
            | "my"
            | "mt"
            | "mb"
            | "ml"
            | "mr"
            | "gap"
            | "gap_x"
            | "gap_y"
            | "left"
            | "right"
            | "top"
            | "bottom"
            | "inset"
            | "flex_basis"
    ) || ["rounded_", "shadow_", "font_", "border_"]
        .iter()
        .any(|prefix| method.starts_with(prefix))
        || matches!(
            method,
            "text_xs" | "text_sm" | "text_base" | "text_lg" | "text_xl"
        )
}

fn visible_source(source: &str) -> &str {
    // Exercising a paint algorithm with numeric inputs is not part of the kit.
    source
        .split_once("#[cfg(test)]\nmod tests")
        .map_or(source, |(production, _)| production)
}

fn look_count(source: &str) -> usize {
    let tokens = tokens(visible_source(source));
    tokens
        .windows(3)
        .filter(|window| match window {
            [Mark(b'.'), Word(method), Mark(b'(')] => visual_method(method),
            [before, Word("points" | "rems" | "px" | "rgb" | "rgba" | "hsla"), Mark(b'(')] => {
                !matches!(before, Mark(b'.') | Word("fn"))
            }
            _ => false,
        })
        .count()
}

fn relative_name(path: &Path) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    path.strip_prefix(root)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn outside_counts(root: &Path) -> BTreeMap<String, usize> {
    let mut paths = Vec::new();
    super::sources(root, &mut paths);
    paths
        .into_iter()
        .filter_map(|file| {
            let path = file.strip_prefix(root).unwrap();
            if path.starts_with("kit") || within(path, "canvas/paint.rs") {
                // The canvas painter positions and measures glyphs in its viewport.
                return None;
            }
            let count = look_count(&fs::read_to_string(&file).unwrap());
            (count > 0).then(|| (path.to_string_lossy().into_owned(), count))
        })
        .collect()
}

#[test]
fn screens_leave_their_appearance_to_the_kit() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let actual = outside_counts(&root);
    if std::env::var_os("CANAVERAL_LIST_LOOK_COUNTS").is_some() {
        for (file, count) in &actual {
            println!("{file}\t{count}");
        }
    }
    if let Some(reference) = std::env::var_os("CANAVERAL_LOOK_REFERENCE") {
        for (file, count) in outside_counts(Path::new(&reference)) {
            println!("before\t{file}\t{count}");
        }
    }
    let previous: BTreeMap<_, _> = include_str!("look-counts.tsv")
        .lines()
        .map(|line| {
            let (file, count) = line.split_once('\t').unwrap();
            (file.to_owned(), count.parse::<usize>().unwrap())
        })
        .collect();
    let changed = actual
        .keys()
        .chain(previous.keys())
        .collect::<std::collections::BTreeSet<_>>();
    let differences: Vec<_> = changed
        .into_iter()
        .filter_map(|path| {
            let was = previous.get(path).copied().unwrap_or_default();
            let now = actual.get(path).copied().unwrap_or_default();
            (was != now).then(|| format!("{path}: {was} → {now}"))
        })
        .collect();
    assert!(
        differences.is_empty(),
        "Move new appearance to the kit. Lower the count when migrating a screen.\n{}",
        differences.join("\n")
    );
}

fn unnamed_sizes(text: &str) -> Vec<&str> {
    let tokens = tokens(visible_source(text));
    tokens
        .windows(4)
        .filter_map(|window| match window {
            [Word(name @ ("points" | "px" | "rems")), Mark(b'('), Number, _]
            | [Word(name @ ("points" | "px" | "rems")), Mark(b'('), Mark(b'-'), Number] => {
                Some(*name)
            }
            [Mark(b'.'), Word(method), Mark(b'('), Number] if visual_method(method) => {
                Some(*method)
            }
            [Mark(b'.'), Word(method), Mark(b'('), Mark(b')')]
                if visual_method(method)
                    && method
                        .chars()
                        .last()
                        .is_some_and(|digit| digit.is_ascii_digit())
                    && !method.ends_with("_0")
                    && !method.starts_with("border_") =>
            {
                Some(*method)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn the_kit_takes_its_sizes_from_measure() {
    let violations: Vec<_> = files(|path| {
        path.starts_with("kit")
            && !within(path, "kit/measure.rs")
            // A device's remote image has its own pixel dimensions and coordinates.
            && !within(path, "kit/screen.rs")
    })
    .into_iter()
    .filter_map(|(path, text)| {
        let calls = unnamed_sizes(&text);
        (!calls.is_empty()).then(|| format!("{}: {}", relative_name(&path), calls.join(", ")))
    })
    .collect();
    assert!(
        violations.is_empty(),
        "Name the measure in kit::measure.\n{}",
        violations.join("\n")
    );
}

fn public_parts(source: &str) -> Vec<&str> {
    let source = tokens(visible_source(source));
    let mut parts = Vec::new();
    for at in 0..source.len().saturating_sub(3) {
        let [Word("pub"), Word("fn"), Word(name)] = source[at..at + 3] else {
            continue;
        };
        let mut tail = source[at + 3..].iter();
        if !tail.any(|token| *token == Mark(b'(')) {
            continue;
        }
        let mut depth = 1;
        for token in tail.by_ref() {
            match token {
                Mark(b'(') => depth += 1,
                Mark(b')') => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                break;
            }
        }
        let returns_a_part = tail
            .take_while(|token| !matches!(token, Mark(b'{' | b';')))
            .any(|token| {
                matches!(
                    token,
                    Word("IntoElement" | "AnyElement" | "Div" | "Status" | "Card" | "Pressable")
                )
            });
        if returns_a_part {
            parts.push(name);
        }
    }
    parts
}

#[test]
fn the_catalogue_covers_the_public_parts() {
    let parts: std::collections::BTreeSet<_> = files(|path| path.starts_with("kit"))
        .into_iter()
        .flat_map(|(path, source)| {
            let path = relative_name(&path);
            public_parts(&source)
                .into_iter()
                .map(|name| format!("{path}::{name}"))
                .collect::<Vec<_>>()
        })
        .collect();

    let catalogue = include_str!("../../examples/snapshot/parts.rs");
    let labels: Vec<_> = catalogue
        .lines()
        .filter_map(|line| {
            let (_, sample) = line.split_once(", \"")?;
            line.trim_start()
                .starts_with("(Part::")
                .then(|| sample.strip_suffix("\"),").unwrap())
        })
        .collect();
    let samples: std::collections::BTreeSet<_> = labels.iter().copied().collect();
    assert_eq!(samples.len(), labels.len(), "Give each sample its own name");
    let covered: BTreeMap<_, _> = include_str!("part-samples.tsv")
        .lines()
        .map(|line| line.split_once('\t').unwrap())
        .collect();
    for (part, example) in &covered {
        assert!(
            samples.contains(example),
            "{part} has no catalogue example named {example}"
        );
        assert!(
            parts.contains(*part),
            "{part} is listed but no longer public"
        );
    }
    let missing: Vec<_> = parts
        .iter()
        .filter(|part| !covered.contains_key(part.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "Give every public part a sample:\n{}",
        missing
            .into_iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    );
}
