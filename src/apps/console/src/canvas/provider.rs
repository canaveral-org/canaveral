use std::{collections::BTreeMap, fmt, num::NonZeroUsize, rc::Rc};

use super::{RemovalSubmissionId, Rgb, SubmissionId};
use crate::model::{
    look::Kind,
    palette::{Appearance, Contrast, Palette},
};

/// A canvas-local identity supplied by the code that populates the canvas.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BlockId(pub u64);

/// Shared vocabulary for connections. Providers using the same name must
/// agree on its meaning. No conversion between different types is implicit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PortType(pub &'static str);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Input,
    Output,
}

/// The edge of its block that a port sits on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Port {
    pub name: &'static str,
    pub side: Side,
    pub kind: PortType,
    pub direction: Direction,
    /// None means unlimited. Drafts and busy connections reserve capacity.
    pub capacity: Option<NonZeroUsize>,
}

/// Names identify kinds across all providers, and ports within a kind.
#[derive(Clone, Copy)]
pub struct BlockKind {
    pub name: &'static str,
    /// The path of an image in the application's assets, such as
    /// `icons/box.svg`. It is drawn in one colour.
    pub icon: &'static str,
    pub color: BlockColor,
    pub ports: &'static [Port],
}

/// What sets a kind apart: its icon, meters, charts and indicators have this
/// colour. It never means a state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockColor {
    Fixed { light: Rgb, dark: Rgb },
    Kind(Kind),
}

impl BlockColor {
    /// The colour as it is drawn beside those of the palette in use.
    pub fn shown(self, appearance: Appearance, contrast: Contrast, palette: &Palette) -> Rgb {
        match self {
            Self::Fixed { light, dark } => {
                let color = match appearance {
                    Appearance::Light => light,
                    Appearance::Dark => dark,
                };
                palette.firm(contrast, color)
            }
            Self::Kind(kind) => kind.color(palette),
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Look,
    Move,
    Open,
    Change,
    ConnectFrom,
    ConnectTo,
    /// Remove a line of this block. Both of its ends are asked.
    Disconnect,
    /// Remove the block itself.
    Remove,
}

/// An entry of a menu that the engine only passes on when it is chosen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Command {
    /// What the application knows it by.
    pub name: &'static str,
    pub label: String,
    /// A refusal shows the entry with its reason, but it cannot be chosen.
    pub answer: Result<(), Refusal>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Zoom {
    Normal,
    Overview,
}

/// What a block shows. The engine lays it out and draws it, so every kind
/// zooms, dims and follows the appearance in the same way.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockVisual {
    pub label: String,
    pub detail: Option<String>,
    /// Shown below the detail, in this order.
    pub rows: Vec<BlockRow>,
    pub state: Option<BlockState>,
    /// Status indicators beside the state. Active indicators are filled.
    /// If there are more than [`Self::MOST_INDICATORS`], show the count in the state.
    pub indicators: Vec<Tone>,
    /// Not real yet: the block gets a dashed edge.
    pub draft: bool,
    pub decoration: Option<Rc<BlockDecoration>>,
}

impl BlockVisual {
    pub const MOST_INDICATORS: usize = 8;

    pub(crate) fn canvas_height(&self) -> f32 {
        super::scene::height(self)
    }

    pub fn decorate(&mut self) -> &mut BlockDecoration {
        Rc::make_mut(self.decoration.get_or_insert_with(Default::default))
    }

    pub fn footer(&self) -> &[BlockFooter] {
        self.decoration.as_ref().map_or(&[], |part| &part.footer)
    }

    pub fn change(&self) -> Option<&BlockChange> {
        self.decoration.as_ref()?.change.as_ref()
    }

    pub fn detail_tail(&self) -> Option<&str> {
        self.decoration.as_ref()?.detail_tail.as_deref()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockDecoration {
    /// The status of a part is kept whole when its name needs shortening.
    pub part_state: Option<(String, String)>,
    /// Attached resources, in the order they are visited in this block.
    pub parts: Vec<BlockId>,
    /// Compact rows presented below the state.
    pub footer: Vec<BlockFooter>,
    /// What the outline can describe in addition to the painted rows.
    pub notes: Vec<String>,
    /// What will change after this draft is applied.
    pub change: Option<BlockChange>,
    /// The end of the detail, kept visible when its beginning is long.
    pub detail_tail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockFooter {
    pub part: Option<BlockId>,
    pub icon: Option<&'static str>,
    pub label: String,
    pub value: String,
    pub tone: Option<Tone>,
    pub fill: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockChange {
    pub label: String,
    pub icon: &'static str,
}

#[derive(Clone, Debug)]
pub enum BlockRow {
    Text {
        name: String,
        value: String,
    },
    /// A share of a whole, from 0 to 1.
    Meter {
        name: String,
        value: String,
        share: f32,
    },
    /// Recent values, oldest first. The highest and lowest set the scale. A
    /// value that is not a number was not measured and leaves a gap.
    Chart(Vec<f32>),
}

/// A gap in a chart equals a gap, so a block that did not change is equal.
impl PartialEq for BlockRow {
    fn eq(&self, other: &Self) -> bool {
        let same = |a: &f32, b: &f32| a.to_bits() == b.to_bits();
        match (self, other) {
            (Self::Text { name: a, value: b }, Self::Text { name: c, value: d }) => {
                (a, b) == (c, d)
            }
            (
                Self::Meter { name, value, share },
                Self::Meter {
                    name: other_name,
                    value: other_value,
                    share: other_share,
                },
            ) => (name, value) == (other_name, other_value) && same(share, other_share),
            (Self::Chart(a), Self::Chart(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
            }
            _ => false,
        }
    }
}

/// The live state, in words and with a mark.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockState {
    pub tone: Tone,
    pub text: String,
}

pub use crate::model::look::Tone;

/// A displayable explanation for a disabled action or failed change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Refusal {
    pub reason: String,
    pub requirement: Option<String>,
}

impl Refusal {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            requirement: None,
        }
    }
}

/// The request goes only to the provider that owns the starting point. Use
/// its ID to report success or failure after the real change is decided.
pub struct ConnectionRequest<'a> {
    pub id: SubmissionId,
    pub block: BlockId,
    pub port: &'a Port,
    pub peer_type: PortType,
}

pub trait Provider {
    fn visual(&self, block: BlockId, zoom: Zoom) -> BlockVisual;

    /// The block that displays this one as a part.
    fn parent(&self, _block: BlockId) -> Option<BlockId> {
        None
    }

    /// Whether this block offers the action at all. An offered action with
    /// no answer is disabled, while an unsupported action is omitted.
    fn offers(&self, _block: BlockId, _action: Action) -> bool {
        true
    }

    /// The answer affects the canvas affordance. The operation must still
    /// be checked by the authority that applies it. None means unknown.
    fn action(&self, _block: BlockId, _action: Action) -> Option<Result<(), Refusal>> {
        None
    }

    /// What else can be done with this block, for its menu. An action that is
    /// offered is in the menu already.
    fn commands(&self, _block: BlockId) -> Vec<Command> {
        Vec::new()
    }

    /// Whether this port may be an end of a line to a port of that type. A
    /// refusal here also means that no line starts at the port, so nobody
    /// begins one that can end nowhere. None means the port does not offer
    /// a connection of that type.
    fn connection(
        &self,
        _block: BlockId,
        _port: &Port,
        _peer_type: PortType,
    ) -> Option<Result<(), Refusal>> {
        None
    }

    /// Whether this port can join another port on the same block.
    fn connects_to_itself(&self, _: &Port) -> bool {
        true
    }

    /// Whether a gesture can start here. Some ports only accept a line drawn
    /// from its owner at the other end.
    fn starts_connection(&self, block: BlockId, port: &Port) -> Option<Result<(), Refusal>> {
        self.connection(block, port, port.kind)
    }

    /// An accepted request is busy until the provider reports its outcome.
    fn submit_connection(&self, _request: ConnectionRequest<'_>) -> Result<(), Refusal> {
        Err(Refusal::new("This provider cannot submit a connection."))
    }

    /// Ask the provider to remove a connection, described as when it was
    /// submitted. Only the provider's confirmation can remove it from the
    /// canvas: report it with `id` through `Canvas::finish_removal`. The ID in
    /// `line` tells which connection it is and takes no reply.
    fn submit_removal(
        &self,
        _id: RemovalSubmissionId,
        _line: ConnectionRequest<'_>,
    ) -> Result<(), Refusal> {
        Err(Refusal::new("This provider cannot remove a connection."))
    }
}

pub(super) struct Registration {
    pub(super) kind: BlockKind,
    pub(super) provider: Box<dyn Provider>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegistrationError {
    DuplicateKind(&'static str),
    InvalidKind,
    InvalidPort(&'static str),
    DuplicatePort(&'static str),
}

impl std::error::Error for RegistrationError {}

impl fmt::Display for RegistrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateKind(name) => write!(f, "The block kind {name:?} is registered twice."),
            Self::InvalidKind => f.write_str("A block kind has an invalid name."),
            Self::InvalidPort(name) => write!(f, "The port {name:?} has an invalid declaration."),
            Self::DuplicatePort(name) => {
                write!(f, "The port {name:?} is declared twice in a block kind.")
            }
        }
    }
}

/// Assemble this during initialization. A canvas takes ownership of it so a
/// registered kind cannot change underneath an existing draft.
#[derive(Default)]
pub struct Registry(BTreeMap<&'static str, Registration>);

impl Registry {
    /// Reuse validated kinds with a provider that holds this canvas's state.
    pub(crate) fn with_provider(&self, provider: impl Provider + Clone + 'static) -> Self {
        Self(
            self.0
                .iter()
                .map(|(&name, entry)| {
                    let registration = Registration {
                        kind: entry.kind,
                        provider: Box::new(provider.clone()),
                    };
                    (name, registration)
                })
                .collect(),
        )
    }

    pub fn register(
        &mut self,
        kind: BlockKind,
        provider: impl Provider + 'static,
    ) -> Result<(), RegistrationError> {
        if kind.name.is_empty() || kind.name.trim() != kind.name {
            return Err(RegistrationError::InvalidKind);
        }
        if self.0.contains_key(kind.name) {
            return Err(RegistrationError::DuplicateKind(kind.name));
        }
        for (index, port) in kind.ports.iter().enumerate() {
            if port.name.is_empty()
                || port.name.trim() != port.name
                || port.kind.0.is_empty()
                || port.kind.0.trim() != port.kind.0
            {
                return Err(RegistrationError::InvalidPort(port.name));
            }
            if kind.ports[..index]
                .iter()
                .any(|other| other.name == port.name)
            {
                return Err(RegistrationError::DuplicatePort(port.name));
            }
        }
        self.0.insert(
            kind.name,
            Registration {
                kind,
                provider: Box::new(provider),
            },
        );
        Ok(())
    }

    pub(super) fn get(&self, name: &str) -> Option<&Registration> {
        self.0.get(name)
    }
}
