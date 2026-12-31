//! Which parts of the Console are allowed to set its appearance.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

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

fn production(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "rs")
        && !path
            .components()
            .any(|part| matches!(part.as_os_str().to_str(), Some("tests" | "test")))
}

fn visual_method(method: &str) -> bool {
    let base = match method.rsplit_once('_') {
        Some((base, step))
            if step.starts_with(|c: char| c.is_ascii_digit())
                && step.chars().all(|c| c.is_ascii_digit() || c == 'p') =>
        {
            base
        }
        _ => method,
    };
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
            | "line_clamp"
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
            | "italic"
            | "style"
    ) || ["rounded_", "shadow_", "font_", "border_"]
        .iter()
        .any(|prefix| method.starts_with(prefix))
        || method.starts_with("paint_")
        || named_text_size(method)
}

fn named_text_size(method: &str) -> bool {
    method.strip_prefix("text_").is_some_and(|size| {
        matches!(
            size.trim_start_matches(|c: char| c.is_ascii_digit()),
            "xs" | "sm" | "base" | "lg" | "xl"
        )
    })
}

fn names<'a>(tokens: &[Token<'a>], allowed: &[&'a str]) -> BTreeSet<&'a str> {
    let direct = allowed.iter().copied();
    let renamed = tokens.windows(3).filter_map(|window| match window {
        [Word(name), Word("as"), Word(alias)] if allowed.contains(name) => Some(*alias),
        _ => None,
    });
    direct.chain(renamed).collect()
}

fn visible_source(source: &str) -> &str {
    // Exercising a paint algorithm with numeric inputs is not part of the kit.
    source
        .split_once("#[cfg(test)]\nmod tests")
        .map_or(source, |(production, _)| production)
}

#[test]
fn screens_use_the_same_stateful_button_as_the_catalogue() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let owned = [
        "access/screens",
        "cluster/screens",
        "dashboard/screens",
        "networking/screens",
        "screens",
        "storage/screens",
    ];
    let mut paths = Vec::new();
    for folder in owned {
        super::sources(&root.join(folder), &mut paths);
    }
    let screens: Vec<_> = paths
        .iter()
        .filter(|path| production(path))
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    assert!(
        screens.iter().any(|source| {
            tokens(visible_source(source)).windows(5).any(|window| {
                matches!(
                    window,
                    [
                        Word("kit"),
                        Mark(b':'),
                        Mark(b':'),
                        Word("button_of"),
                        Mark(b'(')
                    ]
                )
            })
        }),
        "a screen must use the stateful button that the catalogue draws"
    );
    for source in &screens {
        for call in tokens(visible_source(source)).windows(5) {
            assert!(
                !matches!(
                    call,
                    [
                        Word("kit"),
                        Mark(b':'),
                        Mark(b':'),
                        Word(
                            "action"
                                | "action_sized"
                                | "button"
                                | "main_action"
                                | "named_main_action"
                                | "danger_action"
                                | "quiet_action"
                                | "focus_action"
                        ),
                        Mark(b'(')
                    ]
                ),
                "use button_of for every labelled button on the shared screens"
            );
        }
    }
}

fn constructs_toolkit_button(source: &str) -> bool {
    let tokens = tokens(visible_source(source));
    let buttons = names(&tokens, &["Button"]);
    tokens.windows(4).any(|window| {
        matches!(window, [Word(button), Mark(b':'), Mark(b':'), Word("new")] if buttons.contains(button))
    })
}

#[test]
fn screens_leave_button_construction_to_the_kit() {
    assert!(constructs_toolkit_button("let control = Button::new(id);"));
    assert!(constructs_toolkit_button(
        "use gpui_kit::component::button::Button as Control; Control::new(id);"
    ));
    assert!(!constructs_toolkit_button(
        "kit::button_of(id, text, kind, state, on_press);"
    ));
    let offenders: Vec<_> = files(|path| production(path) && !path.starts_with("kit"))
        .into_iter()
        .filter_map(|(path, source)| {
            constructs_toolkit_button(&source).then(|| relative_name(&path))
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "Use the shared button in {}",
        offenders.join(", ")
    );
}

fn look_count(source: &str) -> usize {
    let tokens = tokens(visible_source(source));
    let paint = names(
        &tokens,
        &["points", "rems", "px", "Rems", "rgb", "rgba", "hsla"],
    );
    let styled = names(&tokens, &["Styled"]);
    tokens
        .windows(5)
        .filter(|window| match window {
            [_, Mark(b'.'), Word(method), Mark(b'('), argument] => {
                let reads_geometry =
                    matches!(*method, "left" | "right" | "top" | "bottom" | "size")
                        && *argument == Mark(b')');
                visual_method(method) && !reads_geometry
            }
            [_, before, Word(name), Mark(b'('), _] if paint.contains(name) => {
                !matches!(before, Mark(b'.') | Word("fn"))
            }
            _ => false,
        })
        .count()
        + tokens
            .windows(5)
            .filter(|window| {
                matches!(window, [Word(qualifier), Mark(b':'), Mark(b':'), Word(method), Mark(b'(')]
                if styled.contains(qualifier) && visual_method(method))
            })
            .count()
}

#[test]
fn the_appearance_guard_recognises_shorthand_and_renamed_imports() {
    let code = r#"
        use gpui_kit::{px as pixels, Styled as Appearance, Rems as FontUnits};
        div().p_1p5().text_3xl().italic().style();
        Appearance::h(div(), pixels(8.));
        window.paint_path(path, colour);
        previous.size = FontUnits(1.0);
        let width = bounds.right();
        let bottom = some_rectangle.bottom();
        div().right(pixels(8.)).bottom_0();
    "#;
    assert_eq!(look_count(code), 11);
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
            if !production(path) || path.starts_with("kit") || within(path, "canvas/paint.rs") {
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
    let units = names(&tokens, &["points", "px", "rems", "Rems"]);
    let numeric_bindings: BTreeSet<_> = tokens
        .split(|token| *token == Mark(b';'))
        .filter_map(|line| {
            let binding = line
                .iter()
                .rposition(|token| matches!(token, Word("let" | "const")))?;
            let binding = &line[binding + 1..];
            let binding = binding.strip_prefix(&[Word("mut")]).unwrap_or(binding);
            let [Word(name), rest @ ..] = binding else {
                return None;
            };
            let equals = rest.iter().position(|token| *token == Mark(b'='))?;
            let value = &rest[equals + 1..];
            match value {
                [Number] | [Mark(b'-'), Number] => Some(*name),
                [Word("if"), ..]
                    if value
                        .windows(3)
                        .any(|window| window == [Mark(b'{'), Number, Mark(b'}')]) =>
                {
                    Some(*name)
                }
                _ => None,
            }
        })
        .collect();
    let numeric = |token: &Token<'_>| {
        matches!(token, Number) || matches!(token, Word(name) if numeric_bindings.contains(name))
    };
    tokens
        .windows(4)
        .filter_map(|window| match window {
            [Word(name), Mark(b'('), value, _] if units.contains(name) && numeric(value) => {
                Some(*name)
            }
            [Word(name), Mark(b'('), Mark(b'-'), value]
                if units.contains(name) && numeric(value) =>
            {
                Some(*name)
            }
            [Mark(b'.'), Word(method), Mark(b'('), value]
                if sized_method(method) && numeric(value) =>
            {
                Some(*method)
            }
            [Mark(b'.'), Word(method), Mark(b'('), _] if named_text_size(method) => Some(*method),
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

fn sized_method(method: &str) -> bool {
    matches!(
        method,
        "p" | "px"
            | "py"
            | "pt"
            | "pr"
            | "pb"
            | "pl"
            | "m"
            | "mx"
            | "my"
            | "mt"
            | "mr"
            | "mb"
            | "ml"
            | "gap"
            | "gap_x"
            | "gap_y"
            | "size"
            | "w"
            | "h"
            | "min_w"
            | "min_h"
            | "max_w"
            | "max_h"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "line_height"
            | "line_clamp"
            | "text_size"
            | "flex_basis"
            | "rounded"
    )
}

#[test]
fn the_measure_guard_checks_named_shorthand_and_local_numeric_bindings() {
    let code = r#"
        use gpui_kit::px as pixels;
        const PADDING: f32 = 8.;
        let width = 24.;
        let step = if compact { 4. } else { 6. };
        div().p(pixels(PADDING)).w(width).gap(points(step)).text_2xs().py_1p5();
        let fitted = bounds.size.width / 2.;
        div().w(pixels(fitted)).text_size(measure::DETAIL);
    "#;
    assert_eq!(
        unnamed_sizes(code),
        ["pixels", "w", "points", "text_2xs", "py_1p5"]
    );
}

#[test]
fn the_kit_takes_its_sizes_from_measure() {
    let violations: Vec<_> = files(|path| {
        production(path) && path.starts_with("kit")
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

fn part_types(source: &str) -> BTreeSet<&str> {
    tokens(visible_source(source))
        .windows(3)
        .filter_map(|words| match words {
            [
                Word("RenderOnce" | "IntoElement" | "Element"),
                Word("for"),
                Word(name),
            ] => Some(*name),
            _ => None,
        })
        .collect()
}

fn public_parts<'a>(source: &'a str, part_types: &BTreeSet<&str>) -> Vec<&'a str> {
    let source = tokens(visible_source(source));
    let mut parts = Vec::new();
    for (at, token) in source.iter().enumerate() {
        if *token != Word("pub") {
            continue;
        }
        let declaration = &source[at + 1..];
        let declaration = declaration
            .strip_prefix(&[Mark(b'('), Word("crate"), Mark(b')')])
            .unwrap_or(declaration);
        let [Word("fn"), Word(name), rest @ ..] = declaration else {
            continue;
        };
        let mut tail = rest.iter();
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
                    Word("IntoElement" | "AnyElement" | "Div" | "Button" | "FrameControl")
                ) || matches!(token, Word(name) if part_types.contains(name))
            });
        if returns_a_part || matches!(*name, "open_dialog" | "open_dialog_with_footer") {
            parts.push(*name);
        }
    }
    parts
}

fn missing_samples<'a>(
    parts: &'a BTreeSet<String>,
    covered: &BTreeMap<&str, &str>,
) -> Vec<&'a str> {
    parts
        .iter()
        .map(String::as_str)
        .filter(|part| !covered.contains_key(part))
        .collect()
}

#[test]
fn a_new_crate_visible_part_must_appear_in_the_catalogue() {
    let layer = "
        struct Selector;
        impl RenderOnce for Selector {}
        pub(crate) fn new_control() -> impl IntoElement { div() }
        pub fn selector() -> Selector { Selector }
        pub fn button() -> Button { Button::new(\"choose\") }
        pub(super) fn internal() -> impl IntoElement { div() }
    ";
    let parts = public_parts(layer, &part_types(layer))
        .into_iter()
        .map(|name| format!("kit/example.rs::{name}"))
        .collect();
    assert_eq!(
        missing_samples(&parts, &BTreeMap::new()),
        [
            "kit/example.rs::button",
            "kit/example.rs::new_control",
            "kit/example.rs::selector",
        ]
    );
}

fn draws(sample: &str, name: &str) -> bool {
    if name.contains([':', '.']) {
        let call = format!("{name}(");
        let call = tokens(&call);
        return tokens(sample)
            .windows(call.len())
            .any(|window| window == call);
    }
    tokens(sample).windows(3).any(|window| {
        matches!(window,
        [Mark(b':' | b'.'), Word(called), Mark(b'(')] if *called == name)
    })
}

#[test]
fn a_catalogue_label_alone_does_not_cover_a_part() {
    assert!(!draws("kit::title(\"kit::caption(\")", "caption"));
    assert!(draws(
        "group.child(kit::caption(id, tone, words, count, cx))",
        "caption"
    ));
    assert!(!draws(
        "kit::meter(id, name, value, reading, colour, cx)",
        "kit::meter::meter"
    ));
}

#[test]
fn the_catalogue_covers_the_public_parts() {
    let kit = files(|path| production(path) && path.starts_with("kit"));
    let kinds = kit.iter().flat_map(|(_, text)| part_types(text)).collect();
    let parts: BTreeSet<_> = kit
        .iter()
        .flat_map(|(path, source)| {
            let path = relative_name(path);
            public_parts(source, &kinds)
                .into_iter()
                .map(|name| format!("{path}::{name}"))
                .collect::<Vec<_>>()
        })
        .collect();

    let catalogue = include_str!("../../examples/snapshot/parts.rs");
    let labels: Vec<_> = catalogue
        .lines()
        .filter_map(|line| {
            let (variant, label) = line
                .trim_start()
                .strip_prefix("(Part::")?
                .split_once(", \"")?;
            Some((label.strip_suffix("\"),").unwrap(), variant))
        })
        .collect();
    let labels_by_name = labels.iter().copied().collect::<BTreeMap<_, _>>();
    assert_eq!(
        labels.len(),
        labels_by_name.len(),
        "Give each sample its own name"
    );
    let covered: BTreeMap<_, _> = include_str!("part-samples.tsv")
        .lines()
        .map(|line| line.split_once('\t').unwrap())
        .collect();
    for (part, example) in &covered {
        assert!(
            parts.contains(*part),
            "{part} is listed but no longer public"
        );
        if let Some(reason) = example.strip_prefix("- ") {
            assert!(
                !reason.trim().is_empty(),
                "give {part} a reason for omitting its sample"
            );
            continue;
        }
        let (_, name) = part.split_once("::").unwrap();
        let (example, name) = example.split_once('\t').unwrap_or((example, name));
        let sample = if example == "Catalogue layout" {
            catalogue.split_once("impl Render for Parts").unwrap().1
        } else {
            let variant = labels_by_name
                .get(example)
                .unwrap_or_else(|| panic!("{part} has no catalogue example named {example}"));
            let arm = format!("Part::{variant} =>");
            let (_, rest) = catalogue.split_once(&arm).unwrap();
            rest.split_once("\n            Part::")
                .map_or(rest, |(sample, _)| sample)
        };
        assert!(
            draws(sample, name),
            "{example} does not draw {part} by name"
        );
    }
    let missing = missing_samples(&parts, &covered);
    assert!(
        missing.is_empty(),
        "Give every public part a sample:\n{}",
        missing.join("\n")
    );
}
