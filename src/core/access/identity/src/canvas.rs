//! Where the blocks of a project's canvas stand. A project's admins see and
//! arrange one canvas together, so the places are kept with the project.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The most places one project keeps, and one command sets.
pub const MAX_CANVAS_PLACES: usize = 1_000;
/// How far from the middle of the canvas a block can stand.
pub const CANVAS_EDGE: i32 = 1_000_000;

/// What a block on the canvas stands for.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanvasKind {
    Service,
    Vm,
    Route,
    Volume,
    Database,
    Secret,
}

/// The place of one block, by its top left corner.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanvasPlace {
    pub kind: CanvasKind,
    pub id: Uuid,
    pub x: i32,
    pub y: i32,
}

impl CanvasPlace {
    fn block(&self) -> (CanvasKind, Uuid) {
        (self.kind, self.id)
    }

    fn valid(&self) -> bool {
        let reach = -CANVAS_EDGE..=CANVAS_EDGE;
        !self.id.is_nil() && reach.contains(&self.x) && reach.contains(&self.y)
    }
}

/// The places of a project's blocks, one per block and in block order.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCanvas {
    pub places: Vec<CanvasPlace>,
}

impl ProjectCanvas {
    /// Whether these are places this version could have stored.
    pub fn valid(&self) -> bool {
        self.places.len() <= MAX_CANVAS_PLACES
            && self.places.iter().all(CanvasPlace::valid)
            && self
                .places
                .windows(2)
                .all(|pair| pair[0].block() < pair[1].block())
    }

    /// Whether `moved` can be asked for: at least one block, none twice and
    /// each on the canvas.
    pub fn accepts(moved: &[CanvasPlace]) -> bool {
        let mut blocks: Vec<_> = moved.iter().map(CanvasPlace::block).collect();
        blocks.sort_unstable();
        blocks.dedup();
        (1..=MAX_CANVAS_PLACES).contains(&moved.len())
            && blocks.len() == moved.len()
            && moved.iter().all(CanvasPlace::valid)
    }

    /// These places after `moved` took theirs. Every other block stays where
    /// it was.
    pub fn with(self, moved: &[CanvasPlace]) -> Self {
        let mut places: std::collections::BTreeMap<_, _> = self
            .places
            .into_iter()
            .map(|place| (place.block(), place))
            .collect();
        places.extend(moved.iter().map(|place| (place.block(), *place)));
        Self {
            places: places.into_values().collect(),
        }
    }
}
