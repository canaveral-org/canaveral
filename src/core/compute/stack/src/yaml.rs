//! The YAML of a stack file as a tree that knows the line of every value.
//!
//! Only plain data is accepted. Anchors, aliases and tags are refused: they
//! hide what a file says, and an alias can expand without bound.

use crate::Problem;
use saphyr_parser::{Event, Parser, ScalarStyle, ScanError, StrInput};
use std::collections::BTreeMap;

pub(crate) const MAX_FILE_BYTES: usize = 256 * 1024;
const MAX_DEPTH: usize = 12;

pub(crate) struct Node {
    pub line: usize,
    pub value: Value,
}

pub(crate) enum Value {
    Text(String),
    /// Nothing after the colon, or an unquoted `null` or `~`.
    Empty,
    List(Vec<Node>),
    Map(Vec<Entry>),
}

pub(crate) struct Entry {
    pub key: String,
    pub line: usize,
    pub node: Node,
}

/// Reads the one document in `text`. Repeated keys are added to `problems`
/// and the first value is kept, so that the rest of the file is checked too.
pub(crate) fn read(text: &str, problems: &mut Vec<Problem>) -> Result<Node, Problem> {
    if text.len() > MAX_FILE_BYTES {
        return Err(Problem::new(1, "the file is larger than 256 KiB"));
    }
    let mut reader = Reader {
        parser: Parser::new_from_str(text),
        problems,
    };
    let mut root = None;
    loop {
        let (event, line) = reader.next()?;
        match event {
            Event::StreamEnd => break,
            Event::StreamStart | Event::DocumentStart(_) | Event::DocumentEnd | Event::Nothing => {}
            _ if root.is_some() => {
                return Err(Problem::new(
                    line,
                    "a file describes one stack, so it cannot have a second document",
                ));
            }
            event => root = Some(reader.node(event, line, 0)?),
        }
    }
    root.ok_or_else(|| Problem::new(1, "the file is empty"))
}

struct Reader<'a, 'p> {
    parser: Parser<'a, StrInput<'a>>,
    problems: &'p mut Vec<Problem>,
}

impl<'a> Reader<'a, '_> {
    fn next(&mut self) -> Result<(Event<'a>, usize), Problem> {
        let broken = |error: ScanError| {
            Problem::new(
                error.marker().line(),
                format!("this is not valid YAML: {}", error.info()),
            )
        };
        match self.parser.next_event() {
            Some(event) => event
                .map(|(event, span)| (event, span.start.line()))
                .map_err(broken),
            None => Ok((Event::StreamEnd, 1)),
        }
    }

    fn node(&mut self, event: Event<'a>, line: usize, depth: usize) -> Result<Node, Problem> {
        if depth > MAX_DEPTH {
            return Err(Problem::new(line, "the file is nested too deeply"));
        }
        let (anchor, tag) = match &event {
            Event::Alias(_) => (true, false),
            Event::Scalar(_, _, anchor, tag) => (*anchor != 0, tag.is_some()),
            Event::SequenceStart(anchor, tag) | Event::MappingStart(anchor, tag) => {
                (*anchor != 0, tag.is_some())
            }
            _ => (false, false),
        };
        if anchor {
            return Err(Problem::new(
                line,
                "YAML anchors and aliases are not supported. Write the value out",
            ));
        }
        if tag {
            return Err(Problem::new(line, "YAML tags are not supported"));
        }
        let value = match event {
            Event::Scalar(text, style, ..) => {
                if style == ScalarStyle::Plain && matches!(&*text, "" | "~" | "null") {
                    Value::Empty
                } else {
                    Value::Text(text.into_owned())
                }
            }
            Event::SequenceStart(..) => {
                let mut items = Vec::new();
                loop {
                    match self.next()? {
                        (Event::SequenceEnd, _) => break Value::List(items),
                        (event, line) => items.push(self.node(event, line, depth + 1)?),
                    }
                }
            }
            Event::MappingStart(..) => self.map(depth)?,
            _ => return Err(Problem::new(line, "this is not valid YAML")),
        };
        Ok(Node { line, value })
    }

    fn map(&mut self, depth: usize) -> Result<Value, Problem> {
        let mut entries = Vec::new();
        let mut seen = BTreeMap::new();
        loop {
            let (event, line) = self.next()?;
            if event == Event::MappingEnd {
                return Ok(Value::Map(entries));
            }
            let key = match self.node(event, line, depth + 1)?.value {
                Value::Text(key) => key,
                Value::Empty => "null".into(),
                _ => return Err(Problem::new(line, "a name must be plain text")),
            };
            let (event, value_line) = self.next()?;
            let node = self.node(event, value_line, depth + 1)?;
            // The name is not repeated: a value written in its place can be a
            // password.
            if let Some(first) = seen.get(&key) {
                let message = format!("the name here is written twice, first on line {first}");
                self.problems.push(Problem::new(line, message));
            } else {
                seen.insert(key.clone(), line);
                entries.push(Entry { key, line, node });
            }
        }
    }
}
