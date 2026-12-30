/// Everything one plugin says about itself. The core plans, places and
/// connects from this and never asks which plugin it is.
#[derive(Debug)]
pub struct Plugin {
    /// How stored data names it, for ever. See [`crate::PluginName`].
    pub name: &'static str,
    /// What people call it.
    pub title: &'static str,
    /// One sentence for a person who chooses.
    pub summary: &'static str,
    /// The part of the API it is offered in, such as `database`.
    pub group: &'static str,
    /// The room it takes. `None` when it runs nothing of its own.
    pub capacity: Option<Capacity>,
    /// What others can reach on it.
    pub endpoints: &'static [Endpoint],
    pub data: Data,
    /// What must be true before it can run.
    pub needs: &'static [Requirement],
    pub actions: &'static [Action],
    /// Every action that is not in `actions`, with the reason for a person.
    pub cannot: &'static [(Action, &'static str)],
    /// The server that Canaveral runs for it, if it has one.
    pub server: Option<&'static Server>,
}

/// The least it can run with, and what it gets when nobody chooses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capacity {
    pub least: Room,
    pub usual: Room,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Room {
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
}

impl Room {
    pub(crate) fn fits_in(self, other: Self) -> bool {
        self.cpu_millicores <= other.cpu_millicores
            && self.memory_bytes <= other.memory_bytes
            && self.disk_bytes <= other.disk_bytes
    }
}

/// Something that can be reached.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Endpoint {
    pub name: &'static str,
    /// What is spoken there. A plugin that needs it asks for this word.
    pub speaks: &'static str,
    pub port: u16,
}

/// Whether something would be lost with the machine it is on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Data {
    None,
    /// It keeps data in this folder, which only one copy may write at a time.
    OneWriter {
        folder: &'static str,
    },
    /// Its data is a file inside a volume of whoever uses it.
    WithItsUser,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Requirement {
    /// Another plugin's endpoint that speaks this.
    Endpoint(&'static str),
    /// A feature that the machine reports.
    Feature(&'static str),
}

/// What can be asked of something. The core carries it out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// End it and keep its data, to start again later.
    Stop,
    /// Keep its memory too, and continue where it was.
    Pause,
}

impl Action {
    pub const ALL: [Self; 2] = [Self::Stop, Self::Pause];
}

/// How something is doing, in the words that every plugin shares.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Starting,
    Healthy,
    Failed,
}

/// A server in one container from a pinned image. The core commits this
/// recipe whole with the thing it runs. Nodes of different versions therefore
/// run the same server, whatever recipe their own software has.
#[derive(Debug)]
pub struct Server {
    pub version: &'static str,
    pub image: Image,
    /// The process. The core adds the memory and the disk in bytes.
    pub command: &'static [&'static str],
    pub stop: Stop,
    pub ready: Ready,
    /// System calls beyond those of an ordinary container. The core knows
    /// which ones it may give and refuses any other.
    pub system_calls: &'static [&'static str],
}

#[derive(Debug)]
pub struct Image {
    pub registry: &'static str,
    /// The host that serves that registry.
    pub endpoint: &'static str,
    pub repository: &'static str,
    /// For people. The digest decides.
    pub tag: &'static str,
    pub index: Blob,
    pub amd64: Blob,
    pub arm64: Blob,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Blob {
    pub digest: &'static str,
    pub size: u64,
}

/// How it is asked to end by itself, and how long it may take.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stop {
    pub signal: u32,
    pub seconds: u64,
}

/// How the core finds out whether the server takes connections.
#[derive(Debug)]
pub struct Ready {
    /// What is sent after connecting to its first endpoint.
    pub question: fn() -> Vec<u8>,
    /// What the answer so far means. `None` asks for more bytes.
    pub answer: fn(&[u8]) -> Option<State>,
}
