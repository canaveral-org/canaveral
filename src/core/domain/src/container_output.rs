use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const STREAM_TAIL_BYTES: usize = 4096;

/// Text held by the host and sent on the authenticated output channel.
/// Deliberately omits Debug so it cannot enter diagnostic format strings.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StreamTail {
    pub text: String,
    pub truncated: bool,
}

impl StreamTail {
    pub fn within_limit(&self) -> bool {
        self.text.len() <= STREAM_TAIL_BYTES
    }

    pub fn is_escaped(&self) -> bool {
        if !self.within_limit() {
            return false;
        }
        let mut chars = self.text.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                let Some(rest) = chars.as_str().strip_prefix("u{") else {
                    return false;
                };
                let Some((hex, after)) = rest.split_once('}') else {
                    return false;
                };
                let Some(value) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) else {
                    return false;
                };
                if !terminal_control(value)
                    || !value
                        .escape_unicode()
                        .skip(3)
                        .take(hex.len())
                        .eq(hex.chars())
                    || value.escape_unicode().len() != hex.len() + 4
                {
                    return false;
                }
                chars = after.chars();
            } else if terminal_control(ch) {
                return false;
            }
        }
        true
    }

    /// Keep terminal controls and invisible Unicode formatting characters
    /// out of text rendered by an operator client.
    pub fn escape_controls(&mut self) {
        let mut size = 0;
        let mut begin = self.text.len();
        for (index, ch) in self.text.char_indices().rev() {
            size += if terminal_control(ch) {
                ch.escape_unicode().len()
            } else {
                ch.len_utf8()
            };
            if size > STREAM_TAIL_BYTES {
                self.truncated = true;
                break;
            }
            begin = index;
        }
        self.text = escape_controls(&self.text[begin..]);
    }
}

/// `text` with every terminal control, invisible formatting character and
/// backslash written as `\u{...}`. It grows to at most six times its size.
pub fn escape_controls(text: &str) -> String {
    use std::fmt::Write;
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if terminal_control(ch) {
            let _ = write!(escaped, "{}", ch.escape_unicode());
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

fn terminal_control(ch: char) -> bool {
    ch == '\\'
        || ch.is_control()
        || matches!(ch,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}' | '\u{e0100}'..='\u{e01ef}')
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MemberOutput {
    pub member: String,
    pub stdout: StreamTail,
    pub stderr: StreamTail,
}

impl MemberOutput {
    pub fn within_limit(&self) -> bool {
        member_name(&self.member) && self.stdout.within_limit() && self.stderr.within_limit()
    }
}

fn member_name(name: &str) -> bool {
    name.len() <= 63
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// The most bytes of container output in one line. A longer line is split.
pub const LOG_LINE_BYTES: usize = 4096;
/// What a line costs besides its text, in memory and in a message.
pub const LOG_LINE_COST: usize = 128;
/// The most text and line costs that a node sends for one replica at once.
/// Escaped as JSON it still fits the node protocol's output frame.
pub const LOG_PAGE_BYTES: u32 = 64 * 1024;

/// The place in a replica's output after which a reader continues. `run` is
/// new for every start of the containers, so a position never points into
/// the lines of another run.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LogPosition {
    pub run: Uuid,
    pub next: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    Stdout,
    Stderr,
}

/// One line of output, without its line ending. Like the tail types, the log
/// types have no Debug (D44).
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LogLine {
    /// When the node read the line, in Unix milliseconds on its own clock.
    pub at: u64,
    pub container: String,
    pub stream: LogStream,
    /// The line continues in the next one of the same container and stream.
    pub partial: bool,
    pub text: String,
}

/// The lines of one run of a replica's containers.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LogRun {
    pub id: Uuid,
    pub exited: bool,
    pub lines: Vec<LogLine>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LogPage {
    /// Oldest first. Empty when the reader has passed all runs that are left.
    pub runs: Vec<LogRun>,
    pub next: LogPosition,
    /// The node already holds lines after `next`.
    pub more: bool,
    /// Lines after the requested position are gone.
    pub dropped: bool,
}

impl LogPage {
    pub fn within_limit(&self, bytes: u32) -> bool {
        let lines = || self.runs.iter().flat_map(|run| &run.lines);
        // Invalid bytes become a three-byte character. A page holds at least
        // one line, so its last line may pass the limit.
        let line = LOG_LINE_BYTES * 3;
        self.runs.len() <= 3
            && if self.runs.is_empty() {
                !self.more
            } else {
                self.runs.iter().any(|run| run.id == self.next.run)
            }
            && lines().all(|entry| member_name(&entry.container) && entry.text.len() <= line)
            && lines()
                .map(|entry| entry.text.len() + LOG_LINE_COST)
                .sum::<usize>()
                <= bytes as usize + line + LOG_LINE_COST
    }
}
