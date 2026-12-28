//! Plugs the things of a project into the canvas. The canvas asks these
//! providers what a block looks like and what may be done with it, and they
//! answer from the last [`Map`].

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

use super::{
    layout::{arrange, covers},
    map::{Line, Map, Thing},
    text,
};
use crate::canvas::{
    Action, BlockColor, BlockId, BlockKind, BlockPosition, BlockVisual, Canvas, Command,
    ConnectionId, Direction, Endpoint, Port, PortType, Provider, Refusal, Registry, Rgb, Side,
    Zoom,
};

/// A connection to a port of a service.
const TRAFFIC: PortType = PortType("traffic");
/// A folder that a service keeps its data in.
const STORAGE: PortType = PortType("storage");

/// A password or a key that a service reads.
const SECRETS: PortType = PortType("secret");

const fn port(name: &'static str, side: Side, kind: PortType, direction: Direction) -> Port {
    Port {
        name,
        side,
        kind,
        direction,
        capacity: None,
    }
}

/// The entry in the menu of an address that copies it.
pub const COPY: &str = "copy";

const SENDS: &str = "sends to";
const RECEIVES: &str = "receives";
const KEEPS: &str = "keeps data in";
const HOLDS: &str = "holds data of";
const READS: &str = "reads";
const READ_BY: &str = "read by";

static ROUTE_PORTS: &[Port] = &[port(SENDS, Side::Right, TRAFFIC, Direction::Output)];
static SERVICE_PORTS: &[Port] = &[
    port(RECEIVES, Side::Left, TRAFFIC, Direction::Input),
    port(KEEPS, Side::Right, STORAGE, Direction::Output),
    port(READS, Side::Right, SECRETS, Direction::Output),
];
static VOLUME_PORTS: &[Port] = &[port(HOLDS, Side::Left, STORAGE, Direction::Input)];

static SECRET_PORTS: &[Port] = &[port(READ_BY, Side::Left, SECRETS, Direction::Input)];

const ROUTE: &str = "public address";
const SERVICE: &str = "service";
const VOLUME: &str = "volume";
const SECRET: &str = "secret";

const fn color(light: u32, dark: u32) -> BlockColor {
    BlockColor {
        light: Rgb(light),
        dark: Rgb(dark),
    }
}

fn kind(thing: Thing) -> &'static str {
    match thing {
        Thing::Route(_) => ROUTE,
        Thing::Service(_) | Thing::New => SERVICE,
        Thing::Volume(_) => VOLUME,
        Thing::Secret(_) => SECRET,
    }
}

/// What the providers of one canvas know.
#[derive(Default)]
struct Known {
    map: RefCell<Map>,
    things: RefCell<BTreeMap<BlockId, Thing>>,
    /// The connection to Canaveral is lost, so what shows may be old.
    stale: Cell<bool>,
}

/// How a service looks on the canvas.
pub fn service_kind() -> BlockKind {
    BlockKind {
        name: SERVICE,
        icon: "icons/box.svg",
        color: color(0x2b5fb0, 0x7fb0f5),
        ports: SERVICE_PORTS,
    }
}

struct Things(Rc<Known>);

impl Provider for Things {
    fn visual(&self, block: BlockId, _: Zoom) -> BlockVisual {
        let things = self.0.things.borrow();
        let map = self.0.map.borrow();
        things
            .get(&block)
            .and_then(|thing| map.blocks.get(thing))
            .cloned()
            .unwrap_or_default()
    }

    fn action(&self, block: BlockId, action: Action) -> Option<Result<(), Refusal>> {
        let thing = *self.0.things.borrow().get(&block)?;
        self.0.map.borrow().blocks.get(&thing)?;
        if thing == Thing::New {
            // It is changed in its form, and can stand elsewhere.
            return matches!(action, Action::Look | Action::Move).then_some(Ok(()));
        }
        Some(match action {
            Action::Look => Ok(()),
            Action::Open => match thing {
                Thing::Volume(_) => Err(Refusal::new(text::VOLUME_NOT_OPENED)),
                Thing::Secret(_) => Err(Refusal::new(text::SECRET_NOT_OPENED)),
                Thing::Route(_) | Thing::Service(_) | Thing::New => Ok(()),
            },
            // Not possible on the canvas yet, so the menu leaves it out.
            Action::Change | Action::ConnectFrom | Action::ConnectTo | Action::Remove => {
                return None
            }
            _ if self.0.stale.get() => Err(Refusal::new(text::STALE)),
            Action::Move => Ok(()),
            // The API takes a line away only with a change of what it starts at.
            Action::Disconnect => Err(Refusal::new(match thing {
                Thing::Route(_) => text::LINE_OF_ADDRESS,
                Thing::Service(_) | Thing::Volume(_) | Thing::Secret(_) | Thing::New => {
                    text::LINE_OF_SERVICE
                }
            })),
        })
    }

    fn commands(&self, block: BlockId) -> Vec<Command> {
        let things = self.0.things.borrow();
        let map = self.0.map.borrow();
        let address = things
            .get(&block)
            .and_then(|thing| map.addresses.get(thing));
        let copy = address.map(|address| Command {
            name: COPY,
            label: text::copy_address(&address.shown),
            answer: Ok(()),
        });
        copy.into_iter().collect()
    }
}

/// The kinds of blocks of a project.
fn kinds() -> [BlockKind; 4] {
    let route = BlockKind {
        name: ROUTE,
        icon: "icons/globe.svg",
        color: color(0x57534d, 0xd6d2cb),
        ports: ROUTE_PORTS,
    };
    let volume = BlockKind {
        name: VOLUME,
        icon: "icons/hard-drive.svg",
        color: color(0x7447b8, 0xc29bf2),
        ports: VOLUME_PORTS,
    };
    let secret = BlockKind {
        name: SECRET,
        icon: "icons/key-round.svg",
        color: color(0x8a5a00, 0xe0b04a),
        ports: SECRET_PORTS,
    };
    [route, service_kind(), volume, secret]
}

/// Keeps a canvas the same as the project.
pub struct ProjectBlocks {
    known: Rc<Known>,
    ids: BTreeMap<Thing, BlockId>,
    lines: BTreeMap<Line, ConnectionId>,
    next: u64,
}

impl ProjectBlocks {
    /// An empty canvas that knows the kinds of blocks of a project.
    pub fn canvas() -> (Self, Canvas) {
        let known = Rc::new(Known::default());
        let mut registry = Registry::default();
        for kind in kinds() {
            registry
                .register(kind, Things(known.clone()))
                .expect("each kind has its own name");
        }
        let blocks = Self {
            known,
            ids: BTreeMap::new(),
            lines: BTreeMap::new(),
            next: 0,
        };
        (blocks, Canvas::new(registry))
    }

    pub fn thing(&self, block: BlockId) -> Option<Thing> {
        self.known.things.borrow().get(&block).copied()
    }

    /// Everything on the canvas.
    pub fn all(&self) -> impl Iterator<Item = (Thing, BlockId)> + '_ {
        self.ids.iter().map(|(thing, block)| (*thing, *block))
    }

    pub fn block(&self, thing: Thing) -> Option<BlockId> {
        self.ids.get(&thing).copied()
    }

    /// Whether what shows may be old. Refresh the view after a change.
    pub fn set_stale(&self, stale: bool) -> bool {
        self.known.stale.replace(stale) != stale
    }

    /// Makes the canvas show `map`: what is gone disappears with its lines,
    /// and every block goes to its saved place. One without stays where it is
    /// on this canvas, unless a saved place needs the spot. That one and a new
    /// one get the place that [`arrange`] gives them.
    pub fn show(
        &mut self,
        map: Map,
        saved: &BTreeMap<Thing, BlockPosition>,
        canvas: &mut Canvas,
    ) -> Result<(), Refusal> {
        let gone: Vec<_> = self
            .lines
            .keys()
            .filter(|line| !map.lines.contains(line))
            .copied()
            .collect();
        for line in gone {
            let id = self.lines.remove(&line).expect("a line of this canvas");
            canvas.forget_connection(id)?;
        }
        let gone: Vec<_> = self
            .ids
            .keys()
            .filter(|thing| !map.blocks.contains_key(thing))
            .copied()
            .collect();
        for thing in gone {
            let id = self.ids.remove(&thing).expect("a block of this canvas");
            self.known.things.borrow_mut().remove(&id);
            canvas.forget_block(id)?;
        }
        let mut kept: BTreeMap<_, _> = self
            .all()
            .filter_map(|(thing, block)| Some((thing, canvas.block_position(block)?)))
            .collect();
        // A saved place that comes in may lie under a block that has none, which
        // then looks for a free one again. The one that is being made stays where
        // the person who makes it sees it.
        kept.retain(|thing, at| {
            *thing == Thing::New || saved.contains_key(thing) || !covers(&map, saved, *thing, *at)
        });
        kept.extend(saved);
        let places = arrange(&map, &kept);
        let lines = map.lines.clone();
        self.known.map.replace(map);
        for (thing, place) in places {
            if let Some(id) = self.ids.get(&thing) {
                canvas.place_block(*id, place)?;
                continue;
            }
            let id = BlockId(self.next);
            self.next += 1;
            self.known.things.borrow_mut().insert(id, thing);
            self.ids.insert(thing, id);
            canvas.observe_block_at(id, kind(thing), place)?;
        }
        for line in lines {
            if self.lines.contains_key(&line) {
                continue;
            }
            let (from, to) = match line.to {
                Thing::Volume(_) => (KEEPS, HOLDS),
                Thing::Secret(_) => (READS, READ_BY),
                _ => (SENDS, RECEIVES),
            };
            let end = |thing: &Thing, port: &str| Endpoint {
                block: self.ids[thing],
                port: port.into(),
            };
            let id = canvas.observe_connection(end(&line.from, from), end(&line.to, to))?;
            self.lines.insert(line, id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::AssetSource as _;

    use super::*;
    use crate::kit;

    #[test]
    fn every_kind_of_block_has_an_icon_that_the_application_carries() {
        for kind in kinds() {
            let icon = kit::Assets.load(kind.icon).unwrap();
            assert!(icon.is_some(), "{}: {}", kind.name, kind.icon);
        }
    }
}
