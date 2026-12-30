//! A canvas of blocks and the lines between them. Register each block kind
//! once, then give the canvas the registry and the blocks it should display,
//! and show it with a [`CanvasView`]. Providers receive their own block IDs
//! and, for connections, only the other port's type.
//!
//! A new kind of block is a [`BlockKind`] and a [`Provider`]:
//!
//! ```
//! use canaveral_console::canvas::{
//!     Action, BlockColor, BlockId, BlockKind, BlockPosition, BlockVisual, Canvas, Direction,
//!     Port, PortType, Provider, Refusal, Registry, Rgb, Side, Zoom,
//! };
//!
//! struct Lamp;
//!
//! impl Provider for Lamp {
//!     fn visual(&self, block: BlockId, _: Zoom) -> BlockVisual {
//!         BlockVisual {
//!             label: format!("Lamp {}", block.0),
//!             ..Default::default()
//!         }
//!     }
//!
//!     // Without an answer, an action is switched off.
//!     fn action(&self, _: BlockId, action: Action) -> Option<Result<(), Refusal>> {
//!         match action {
//!             Action::Look | Action::Move => Some(Ok(())),
//!             _ => None,
//!         }
//!     }
//! }
//!
//! let mut registry = Registry::default();
//! let kind = BlockKind {
//!     name: "lamp",
//!     icon: "icons/sun.svg",
//!     color: BlockColor::Fixed { light: Rgb(0x6b4fa0), dark: Rgb(0xb9a2e8) },
//!     ports: &[Port {
//!         name: "power",
//!         side: Side::Left,
//!         kind: PortType("power"),
//!         direction: Direction::Input,
//!         capacity: None,
//!     }],
//! };
//! registry.register(kind, Lamp).unwrap();
//! let mut canvas = Canvas::new(registry);
//! canvas
//!     .observe_block_at(BlockId(1), "lamp", BlockPosition { x: 40., y: 40. })
//!     .unwrap();
//! ```

mod arrange;
mod geometry;
mod graph;
mod input;
mod map;
mod menu;
mod outline;
mod paint;
mod picture;
mod provider;
mod routing;
mod scene;
mod search;
mod view;

pub use crate::model::palette::Rgb;
pub use graph::{
    BlockPosition, BlockView, Canvas, Connection, ConnectionId, ConnectionState, Endpoint,
    RemovalDraftId, RemovalState, RemovalSubmissionId, SubmissionId, Undone,
};
pub use picture::picture;
pub use provider::{
    Action, BlockChange, BlockColor, BlockDecoration, BlockFooter, BlockId, BlockKind, BlockRow,
    BlockState, BlockVisual, Command, ConnectionRequest, Direction, Port, PortType, Provider,
    Refusal, RegistrationError, Registry, Side, Tone, Zoom,
};
pub use view::{CanvasEvent, CanvasView};

pub use graph::{DisplayConnection, DisplayEndpoint, DisplayNode, GroupId};

#[cfg(test)]
mod tests;
