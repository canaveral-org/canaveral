//! How a result looks to a person: tables for lists and aligned fields for
//! everything else. A script gets JSON, so nothing here changes what it reads.
//!
//! A command that lists something names its columns in a [`Listing`]. A command
//! that prints rows of its own builds a [`Table`] directly.

use super::{Output, output::terminal_control};
use serde_json::Value;
use std::{
    fmt::Write as _,
    time::{SystemTime, UNIX_EPOCH},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const GAP: usize = 2;
/// The least that a column which may be cut keeps of its text.
const MIN_CUT: usize = 12;

/// The form of the output, from the options and where the output goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Format {
    /// One line of JSON.
    Json,
    /// Indented JSON, which `--output text` has always written to a pipe.
    Pretty,
    /// For a person.
    Person(Style),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Style {
    /// The width of the terminal, or none when lines may be of any length.
    pub width: Option<usize>,
    pub color: bool,
}

impl Format {
    pub(crate) fn choose(output: Output, terminal: bool, style: Style) -> Self {
        match output {
            Output::Json => Self::Json,
            Output::Table => Self::Person(style),
            Output::Text if terminal => Self::Person(style),
            Output::Text => Self::Pretty,
        }
    }

    /// The form for this process.
    pub(crate) fn detect(output: Output) -> Self {
        use std::io::IsTerminal;
        let terminal = std::io::stdout().is_terminal();
        let variable = |name| std::env::var(name).unwrap_or_default();
        let style = Style {
            width: terminal_width().or_else(|| variable("COLUMNS").parse().ok()),
            color: terminal && variable("NO_COLOR").is_empty() && variable("TERM") != "dumb",
        };
        Self::choose(output, terminal, style)
    }
}

#[cfg(unix)]
fn terminal_width() -> Option<usize> {
    let size = rustix::termios::tcgetwinsize(std::io::stdout()).ok()?;
    Some(usize::from(size.ws_col)).filter(|width| *width > 0)
}

#[cfg(not(unix))]
fn terminal_width() -> Option<usize> {
    None
}

/// What a state means for the reader. It only adds color, so the text of a
/// cell must say the same.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Tone {
    #[default]
    Plain,
    Good,
    Waiting,
    Bad,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Cell {
    text: String,
    tone: Tone,
}

impl Cell {
    pub(crate) fn new(text: impl Into<String>) -> Self {
        Self::toned(text, Tone::Plain)
    }

    pub(crate) fn toned(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: safe(&text.into()),
            tone,
        }
    }

    /// The text of a JSON value, or `-` when there is none.
    pub(crate) fn of(value: &Value) -> Self {
        Self::new(scalar(value))
    }

    /// The text without its color.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    fn paint(&self, text: &str, style: Style) -> String {
        let code = match self.tone {
            Tone::Good => "32",
            Tone::Waiting => "33",
            Tone::Bad => "31",
            Tone::Plain => return text.to_owned(),
        };
        paint(text, code, style)
    }
}

fn paint(text: &str, code: &str, style: Style) -> String {
    if style.color && !text.is_empty() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

/// Text that cannot steer the terminal: other people choose names. A
/// backslash stays, so output that a host escaped is not escaped twice.
pub(crate) fn safe(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch != '\\' && terminal_control(ch) {
            safe.extend(ch.escape_unicode());
        } else {
            safe.push(ch);
        }
    }
    safe
}

fn scalar(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::Bool(true) => "yes".into(),
        Value::Bool(false) => "no".into(),
        Value::String(text) if text.is_empty() => "-".into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// An API word such as `not_ready` as a person writes it.
pub(crate) fn words(value: &Value) -> String {
    scalar(value).replace('_', " ")
}

/// A number of bytes, rounded to a tenth of the largest unit that fits.
pub(crate) fn bytes(value: &Value) -> String {
    let Some(bytes) = value.as_u64() else {
        return scalar(value);
    };
    let mut amount = bytes as f64;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB", "PiB"] {
        if amount < 1024.0 {
            break;
        }
        amount /= 1024.0;
        unit = next;
    }
    let text = format!("{amount:.1}");
    format!("{} {unit}", text.strip_suffix(".0").unwrap_or(&text))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// How far a time of the API is from now, such as `3 h ago` or `in 5 min`.
pub(crate) fn when(value: &Value) -> String {
    value
        .as_u64()
        .map_or_else(|| scalar(value), |time| distance(time, now()))
}

pub(crate) fn lost_environment(request: &Value) -> Option<String> {
    let lease = &request["lease"];
    if let Some(since) = lease["silentSince"].as_u64() {
        Some(format!(
            "Control has not heard from its machine since {}. The environment cannot be reached and may be gone. You can release it and request another.",
            moment(since)
        ))
    } else if request["state"] == "destroyed" && lease["fenced"] == true {
        Some("Its machine is gone, and the environment and its files are gone with it.".into())
    } else {
        None
    }
}

pub(crate) fn waiting_because(placement: &Value) -> Option<&'static str> {
    if placement["fits"] != false {
        return None;
    }
    Some(match placement["reason"].as_str() {
        Some("ephemeral_transition") => "The request stopped waiting or its time is up.",
        Some("ephemeral_quota") => "The project's or organisation's quota is used up.",
        Some("unavailable") => "No machine can take the request now.",
        Some("platform_mismatch") => "No machine has KVM.",
        _ => "Control gives no reason.",
    })
}

/// How long before the files of a paused environment are wiped its owner is
/// warned.
const WIPE_WARNING_SECONDS: u64 = 3 * 86_400;

/// When the files of a paused environment are wiped, and whether that is soon.
pub(crate) fn wipe(request: &Value) -> Option<(String, bool)> {
    // The date stays on the lease when a paused environment has ended.
    if !matches!(request["state"].as_str(), Some("paused" | "resuming")) {
        return None;
    }
    let until = request["lease"]["keptUntil"].as_u64()?;
    let now = now();
    let soon = until < now.saturating_add(WIPE_WARNING_SECONDS);
    Some((format!("wiped {}", distance(until, now)), soon))
}

fn distance(time: u64, now: u64) -> String {
    let span = match time.abs_diff(now) {
        0..=59 => return "now".into(),
        seconds @ 60..=3599 => format!("{} min", seconds / 60),
        seconds @ 3600..=86_399 => format!("{} h", seconds / 3600),
        seconds => format!("{} d", seconds / 86_400),
    };
    if time > now {
        format!("in {span}")
    } else {
        format!("{span} ago")
    }
}

/// The exact time in UTC, such as `2026-12-27 21:20:04 UTC`.
pub(crate) fn moment(time: u64) -> String {
    let (hour, minute, second) = (time / 3600 % 24, time / 60 % 60, time % 60);
    // Counted in years that start in March, so a leap day comes last.
    let days = time / 86_400 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// A column of a [`Listing`]: its heading and what it shows of one item.
pub(crate) type Column = (&'static str, fn(&Value) -> Cell);

/// How the items of a list command become rows.
pub(crate) struct Listing {
    pub columns: &'static [Column],
    /// What to say instead of a table without rows.
    pub empty: &'static str,
}

impl Listing {
    fn render(&self, page: &Value, style: Style) -> Option<String> {
        let items = page.get("items")?.as_array()?;
        let mut out = if items.is_empty() {
            format!("{}\n", self.empty)
        } else {
            let mut table = Table::new(self.columns.iter().map(|(title, _)| *title));
            for item in items {
                table.row(self.columns.iter().map(|(_, cell)| cell(item)));
            }
            table.render(style)
        };
        if let Some(cursor) = page.get("nextCursor").and_then(Value::as_str) {
            let _ = writeln!(
                out,
                "\nThere are more. Add --cursor={} to see them.",
                safe(cursor)
            );
        }
        Some(out)
    }
}

/// How a command's result is shown to a person.
#[derive(Clone, Copy)]
pub(crate) enum View {
    /// Every field, aligned.
    Fields,
    Listing(&'static Listing),
    /// One sentence about the result, when it has the expected shape.
    Sentence(fn(&Value) -> Option<String>),
    /// A text of its own, which escapes the names in it.
    Text(fn(&Value, Style) -> String),
    /// A document that people save or pass on, so it stays JSON.
    Document,
}

impl View {
    pub(crate) fn render(self, value: &Value, format: Format) -> String {
        let style = match (format, self) {
            (Format::Json, _) => return format!("{value}\n"),
            (Format::Pretty, _) | (_, Self::Document) => {
                return format!("{value:#}\n");
            }
            (Format::Person(style), _) => style,
        };
        let listed = match self {
            Self::Listing(listing) => listing.render(value, style),
            Self::Text(text) => Some(text(value, style)),
            Self::Sentence(sentence) => sentence(value).map(|text| safe(&text) + "\n"),
            _ => None,
        };
        listed.unwrap_or_else(|| fields(value, style))
    }
}

/// Rows below headings. Columns are as wide as their text. When the terminal
/// is too narrow the longest texts are cut, except IDs, which are useless in
/// part. When that is not enough, each row becomes a block of lines.
pub(crate) struct Table {
    titles: Vec<&'static str>,
    rows: Vec<Vec<Cell>>,
}

impl Table {
    pub(crate) fn new(titles: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            titles: titles.into_iter().collect(),
            rows: Vec::new(),
        }
    }

    pub(crate) fn row(&mut self, cells: impl IntoIterator<Item = Cell>) {
        let mut cells: Vec<_> = cells.into_iter().collect();
        cells.resize_with(self.titles.len(), Cell::default);
        self.rows.push(cells);
    }

    pub(crate) fn render(&self, style: Style) -> String {
        let Some(widths) = self.widths(style.width) else {
            return self.blocks(style);
        };
        let mut out = String::new();
        let titles = self.titles.iter().map(|title| paint(title, "1", style));
        line(&mut out, &widths, titles, |index| self.titles[index]);
        for row in &self.rows {
            let texts: Vec<_> = row
                .iter()
                .zip(&widths)
                .map(|(cell, width)| cut(&cell.text, *width))
                .collect();
            let painted = row
                .iter()
                .zip(&texts)
                .map(|(cell, text)| cell.paint(text, style));
            line(&mut out, &widths, painted, |index| &texts[index]);
        }
        out
    }

    /// The width of each column, or none when the rows do not fit.
    fn widths(&self, limit: Option<usize>) -> Option<Vec<usize>> {
        let mut widths: Vec<_> = self.titles.iter().map(|title| title.width()).collect();
        for row in &self.rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(cell.text.width());
            }
        }
        let limit = limit.unwrap_or(usize::MAX);
        loop {
            let total = widths.iter().sum::<usize>() + GAP * widths.len().saturating_sub(1);
            if total <= limit {
                return Some(widths);
            }
            let (index, widest) = widths
                .iter()
                .copied()
                .enumerate()
                .filter(|(index, _)| !self.titles[*index].ends_with("ID"))
                .max_by_key(|(_, width)| *width)?;
            let least = MIN_CUT.max(self.titles[index].width());
            if widest <= least {
                return None;
            }
            widths[index] = widest.saturating_sub(total - limit).max(least);
        }
    }

    fn blocks(&self, style: Style) -> String {
        let label = self.titles.iter().map(|title| title.width()).max();
        let label = label.unwrap_or(0) + GAP;
        let mut out = String::new();
        for (index, row) in self.rows.iter().enumerate() {
            if index > 0 {
                out.push('\n');
            }
            for (title, cell) in self.titles.iter().zip(row) {
                let pad = " ".repeat(label - title.width());
                let title = paint(title, "1", style);
                let _ = writeln!(out, "{title}{pad}{}", cell.paint(&cell.text, style));
            }
        }
        out
    }
}

/// One line of a table. The last column gets no spaces behind it.
fn line<'a>(
    out: &mut String,
    widths: &[usize],
    painted: impl Iterator<Item = String>,
    text: impl Fn(usize) -> &'a str,
) {
    for (index, cell) in painted.enumerate() {
        out.push_str(&cell);
        if index + 1 < widths.len() {
            let pad = widths[index] - text(index).width() + GAP;
            out.extend(std::iter::repeat_n(' ', pad));
        }
    }
    out.push('\n');
}

fn cut(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut kept = String::new();
    let mut used = 1;
    for ch in text.chars() {
        used += ch.width().unwrap_or(0);
        if used > width {
            break;
        }
        kept.push(ch);
    }
    kept.push('…');
    kept
}

/// Every field of a value, one per line and indented below its parent.
fn fields(value: &Value, style: Style) -> String {
    let mut out = String::new();
    match value {
        Value::Object(object) if object.is_empty() => out.push_str("Done.\n"),
        Value::Array(items) if items.is_empty() => out.push_str("None.\n"),
        Value::Object(_) | Value::Array(_) => nested(&mut out, value, 0, style),
        other => {
            let _ = writeln!(out, "{}", safe(&scalar(other)));
        }
    }
    out
}

fn nested(out: &mut String, value: &Value, depth: usize, style: Style) {
    let indent = "  ".repeat(depth);
    match value {
        Value::Object(object) => {
            let labels: Vec<_> = object.keys().map(|key| label(key)).collect();
            let width = labels.iter().map(|label| label.width()).max().unwrap_or(0) + GAP;
            for ((key, value), label) in object.iter().zip(&labels) {
                let title = paint(label, "1", style);
                if let Some(text) = inline(key, value) {
                    let pad = " ".repeat(width - label.width());
                    let _ = writeln!(out, "{indent}{title}{pad}{}", safe(&text));
                } else {
                    let _ = writeln!(out, "{indent}{title}");
                    nested(out, value, depth + 1, style);
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let _ = writeln!(out, "{indent}{}.", index + 1);
                nested(out, item, depth + 1, style);
            }
        }
        other => {
            let _ = writeln!(out, "{indent}{}", safe(&scalar(other)));
        }
    }
}

/// The text of a field that fits on its own line, or none for a field with
/// fields below it.
fn inline(key: &str, value: &Value) -> Option<String> {
    match value {
        Value::Object(object) => object.is_empty().then(|| "-".into()),
        Value::Array(items) if items.is_empty() => Some("none".into()),
        Value::Array(items) => items
            .iter()
            .all(|item| !item.is_object() && !item.is_array())
            .then(|| items.iter().map(scalar).collect::<Vec<_>>().join(", ")),
        Value::Number(_) if key.ends_with("Bytes") => {
            Some(format!("{} ({})", scalar(value), bytes(value)))
        }
        Value::Number(_) if key.ends_with("At") || key.to_lowercase().ends_with("deadline") => {
            Some(match value.as_u64() {
                Some(time) => format!("{} ({})", moment(time), when(value)),
                None => scalar(value),
            })
        }
        other => Some(scalar(other)),
    }
}

/// A field name of the API as a heading: `organisationId` becomes
/// `Organisation ID`.
fn label(key: &str) -> String {
    let mut label = String::new();
    for (index, ch) in key.chars().enumerate() {
        if index == 0 {
            label.extend(ch.to_uppercase());
        } else if ch.is_ascii_uppercase() {
            label.push(' ');
            label.push(ch.to_ascii_lowercase());
        } else {
            label.push(if ch == '_' { ' ' } else { ch });
        }
    }
    if label == "Id" {
        return "ID".into();
    }
    match label.strip_suffix(" id") {
        Some(rest) => safe(&format!("{rest} ID")),
        None => safe(&label),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "00000000-0000-0000-0000-000000000001";

    fn sample() -> Table {
        let mut table = Table::new(["NAME", "STATE", "WHY", "ID"]);
        table.row([
            Cell::new("web"),
            Cell::toned("waiting", Tone::Waiting),
            Cell::new("no node has enough of its budget free"),
            Cell::new(ID),
        ]);
        table.row([
            Cell::new("数据"),
            Cell::toned("ready", Tone::Good),
            Cell::new("-"),
            Cell::new(ID),
        ]);
        table
    }

    #[test]
    fn the_files_of_a_paused_environment_come_with_a_warning_near_their_end() {
        let kept = |state: &str, days: u64| json!({"state": state, "lease": {"keptUntil": now() + days * 86_400 + 60}});
        let far = Some(("wiped in 10 d".into(), false));
        assert_eq!(wipe(&kept("paused", 10)), far);
        assert_eq!(wipe(&kept("resuming", 10)), far);
        assert_eq!(
            wipe(&kept("paused", 2)),
            Some(("wiped in 2 d".into(), true))
        );
        assert_eq!(wipe(&kept("released", 2)), None);
        assert_eq!(
            wipe(&json!({"state": "ready", "lease": {"deadline": now()}})),
            None
        );
        assert_eq!(wipe(&json!({"state": "waiting"})), None);
    }

    fn width(width: usize) -> Style {
        Style {
            width: Some(width),
            color: false,
        }
    }

    #[test]
    fn only_a_terminal_or_a_request_gets_tables() {
        let style = width(80);
        for (output, terminal, expected) in [
            (Output::Text, false, Format::Pretty),
            (Output::Text, true, Format::Person(style)),
            (Output::Json, true, Format::Json),
            (Output::Json, false, Format::Json),
            (Output::Table, false, Format::Person(style)),
        ] {
            assert_eq!(Format::choose(output, terminal, style), expected);
        }
        // What a script reads does not depend on the view.
        let value = json!({"items": [], "nextCursor": null});
        static LISTING: Listing = Listing {
            columns: &[],
            empty: "",
        };
        for view in [View::Fields, View::Listing(&LISTING), View::Document] {
            assert_eq!(view.render(&value, Format::Json), format!("{value}\n"));
            let pretty = serde_json::to_string_pretty(&value).unwrap() + "\n";
            assert_eq!(view.render(&value, Format::Pretty), pretty);
        }
        assert_eq!(
            View::Document.render(&value, Format::Person(style)),
            format!("{value:#}\n")
        );
    }

    #[test]
    fn tables_align_cut_long_texts_and_never_cut_an_id() {
        let wide = sample().render(Style::default());
        assert_eq!(
            wide,
            format!(
                "NAME  STATE    WHY                                    ID\n\
                 web   waiting  no node has enough of its budget free  {ID}\n\
                 数据  ready    -                                      {ID}\n"
            )
        );
        let narrow = sample().render(width(70));
        for line in narrow.lines() {
            assert!(line.width() <= 70, "{line}");
        }
        assert!(narrow.contains("no node has enou…"), "{narrow}");
        assert_eq!(narrow.matches(ID).count(), 2);
        // Too narrow for a row: a block for each, with whole texts.
        let blocks = sample().render(width(40));
        assert!(
            blocks.starts_with("NAME   web\nSTATE  waiting\nWHY    no node has enough"),
            "{blocks}"
        );
        assert!(blocks.contains(&format!("ID     {ID}\n\nNAME   数据")));
    }

    #[test]
    fn color_is_added_only_on_request_and_does_not_move_columns() {
        let plain = sample().render(Style::default());
        assert!(!plain.contains('\x1b'));
        let color = sample().render(Style {
            width: None,
            color: true,
        });
        assert!(color.contains("\x1b[33mwaiting\x1b[0m  no node"), "{color}");
        let mut stripped = color;
        for code in ["\x1b[0m", "\x1b[1m", "\x1b[31m", "\x1b[32m", "\x1b[33m"] {
            stripped = stripped.replace(code, "");
        }
        assert_eq!(stripped, plain);
    }

    #[test]
    fn names_cannot_steer_the_terminal() {
        let hostile = json!({"na\u{1b}[2Jme": "a\u{1b}[2J\u{202e}b\nc", "text": "\\u{1b}"});
        let shown = fields(&hostile, Style::default());
        assert!(shown.contains("a\\u{1b}[2J\\u{202e}b\\u{a}c"), "{shown}");
        assert!(shown.contains("\\u{1b}\n"), "{shown}");
        assert!(!shown.contains('\x1b'));
        assert_eq!(Cell::new("a\x1b[2J").text, "a\\u{1b}[2J");
    }

    #[test]
    fn fields_show_every_value() {
        let value = json!({
            "id": ID, "sizeBytes": 1_610_612_736_u64, "secret": "keep", "nothing": null,
            "tags": ["a", "b"], "none": [], "organisationId": ID,
            "spec": {"replicas": 2, "ports": [{"port": 80}, {"port": 443}]},
        });
        let shown = fields(&value, Style::default());
        for line in [
            &format!("ID               {ID}") as &str,
            "Size bytes       1610612736 (1.5 GiB)",
            "Secret           keep",
            "Nothing          -",
            "Tags             a, b",
            "None             none",
            &format!("Organisation ID  {ID}"),
            "  Replicas  2",
            "    2.",
            "      Port  443",
        ] {
            assert!(shown.lines().any(|shown| shown == line), "{line}\n{shown}");
        }
        assert_eq!(fields(&json!({}), Style::default()), "Done.\n");
        assert_eq!(fields(&json!([]), Style::default()), "None.\n");
    }

    #[test]
    fn listings_say_when_there_is_nothing_or_more() {
        static LISTING: Listing = Listing {
            columns: &[("NAME", |item| Cell::of(&item["name"]))],
            empty: "No things yet.",
        };
        let show =
            |value: Value| View::Listing(&LISTING).render(&value, Format::Person(Style::default()));
        assert_eq!(
            show(json!({"items": [], "nextCursor": null})),
            "No things yet.\n"
        );
        assert_eq!(
            show(json!({"items": [{"name": "a"}], "nextCursor": "-x"})),
            "NAME\na\n\nThere are more. Add --cursor=-x to see them.\n"
        );
        // An answer of another shape is still shown.
        assert_eq!(show(json!({"name": "a"})), "Name  a\n");
    }

    #[test]
    fn times_and_sizes_are_short() {
        assert_eq!(distance(1000, 1030), "now");
        assert_eq!(distance(1000, 1000 + 7300), "2 h ago");
        assert_eq!(distance(1000 + 300, 1000), "in 5 min");
        assert_eq!(distance(0, 3 * 86_400), "3 d ago");
        for (time, text) in [
            (0, "1970-01-01 00:00:00 UTC"),
            (951_827_696, "2000-02-29 12:34:56 UTC"),
            (1_798_404_276, "2026-12-27 20:44:36 UTC"),
            (4_107_542_400, "2100-03-01 00:00:00 UTC"),
        ] {
            assert_eq!(moment(time), text);
        }
        let shown = fields(&json!({"expiresAt": 951_827_696}), Style::default());
        assert!(
            shown.starts_with("Expires at  2000-02-29 12:34:56 UTC ("),
            "{shown}"
        );
        assert_eq!(bytes(&json!(512)), "512 B");
        assert_eq!(bytes(&json!(20_u64 << 30)), "20 GiB");
        assert_eq!(bytes(&json!(null)), "-");
    }
}
