//! What a project runs now, as the caller read it from the API.

use crate::{Route, Service, Volume};
use serde::Serialize;
use std::fmt;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Volume,
    Service,
    Route,
}

impl Kind {
    pub const fn word(self) -> &'static str {
        match self {
            Self::Volume => "volume",
            Self::Service => "service",
            Self::Route => "route",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.word())
    }
}

/// Who a resource says it is managed by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Manager {
    /// A person, one resource at a time.
    Direct,
    Stack(Uuid),
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resource<T> {
    pub id: Uuid,
    pub name: String,
    pub version: u64,
    pub manager: Manager,
    /// Who else changed it since its manager last did.
    pub drift: Option<Manager>,
    /// It is on its way out and cannot be changed anymore.
    pub deleting: bool,
    /// A route that holds a public port or hostname. It refuses changes. The
    /// API says this only for one route at a time.
    pub published: bool,
    /// A service that somebody stopped. It is known also when `spec` is not.
    pub stopped: bool,
    /// What it is set to, or why a file cannot say that.
    pub spec: Result<T, String>,
}

/// A password or key that the project keeps. No request returns its value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Secret {
    pub id: Uuid,
    pub name: String,
}

/// Everything in the project, also what other stacks and people manage, so
/// that a plan can see that a name is taken.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Live {
    pub volumes: Vec<Resource<Volume>>,
    pub services: Vec<Resource<Service>>,
    pub routes: Vec<Resource<Route>>,
    /// `None` when the caller may not see which ones there are.
    pub secrets: Option<Vec<Secret>>,
}

/// The identity of a stack in a project. It follows from the name, so nothing
/// has to be stored, and a stack with a new name is a new stack.
pub fn stack_id(project: Uuid, name: &str) -> Uuid {
    Uuid::new_v5(&project, format!("stack/{name}").as_bytes())
}

/// How many times one name can be deleted and created again in a stack.
pub const ATTEMPTS: u32 = 1024;

/// The ID for a new resource. It follows from the name, so two runs that
/// create the same thing at once cannot create it twice. A deleted ID is
/// never free again: use the next `attempt` when one is refused as taken.
pub fn resource_id(stack: Uuid, kind: Kind, name: &str, attempt: u32) -> Uuid {
    Uuid::new_v5(&stack, format!("{kind}/{name}/{attempt}").as_bytes())
}

/// Whether `stack` made the resource `id` under this name. What it adopted
/// has another ID.
pub fn made_as(stack: Uuid, kind: Kind, name: &str, id: Uuid) -> bool {
    (0..ATTEMPTS).any(|attempt| resource_id(stack, kind, name, attempt) == id)
}
