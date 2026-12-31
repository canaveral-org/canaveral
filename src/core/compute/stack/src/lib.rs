#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Stack files. One file describes an app: its services, their volumes and
//! its routes, by name and never by ID.
//!
//! This crate reads a file ([`read`]), compares it with what a project runs
//! ([`plan`]) and writes the file of a running app ([`write`]). It talks to
//! nothing, so the CLI, the Console and GitOps in the daemon can share it.
//! The caller reads the project, as [`Live::from_api`] takes it, and sends the
//! bodies of the plan's steps ([`create_body`], [`change_body`]).

mod file;
mod live;
mod model;
mod plan;
mod wire;
mod write;
mod yaml;

pub use file::{File, read};
pub use live::{ATTEMPTS, Kind, Live, Manager, Resource, Secret, made_as, resource_id, stack_id};
pub use model::{
    Architecture, Audience, Bytes, Container, Cpu, Health, Image, Listener, Restart, Route,
    Service, Stack, Volume,
};
pub use plan::{
    Action, Blocker, Change, Choices, Consent, Item, Plan, Reason, Released, State, Step, Support,
    plan,
};
pub use wire::{Ids, change_body, create_body};
pub use write::{Exported, export, write};

use std::fmt;

/// Something wrong in a file, with the line it is on.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Problem {
    pub line: usize,
    pub message: String,
}

impl Problem {
    pub(crate) fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    /// `app.yaml:14: …`, the form editors and terminals can open.
    pub fn at(&self, file: &str) -> String {
        format!("{file}:{}: {}", self.line, self.message)
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "line {}: {}", self.line, self.message)
    }
}

/// The rule the API has for names.
pub(crate) fn label(value: &str) -> bool {
    (1..=63).contains(&value.len())
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}
