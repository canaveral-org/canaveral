//! Plugs the things of a project into the canvas. The canvas asks these
//! providers what a block looks like and what may be done with it, and they
//! answer from the last [`Map`].

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
    rc::Rc,
};

use canaveral_sdk::types::Id;

use super::{
    changes::{Change, Ends},
    layout::arrange,
    map::{Line, Map, Thing},
    text,
};
use crate::canvas::{
    Action, BlockColor, BlockId, BlockKind, BlockPosition, BlockVisual, Canvas, Command,
    ConnectionId, ConnectionRequest, ConnectionState, Direction, Endpoint, Port, PortType,
    Provider, Refusal, RegistrationError, Registry, RemovalDraftId, RemovalState,
    RemovalSubmissionId, Side, SubmissionId, Zoom,
};
use crate::model::look::Kind;

/// A connection to a port of a service.
const TRAFFIC: PortType = PortType("traffic");
/// Where a service or a virtual machine keeps its data.
const STORAGE: PortType = PortType("storage");
const SERVICE_ADDRESS: PortType = PortType("service address");

/// A password or a key that a service reads.
const SECRETS: PortType = PortType("secret");
const DATABASES: PortType = PortType("database");
const DATA: PortType = PortType("database data");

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
const CALLS: &str = "calls";
const CALLED_BY: &str = "called by";
const KEEPS: &str = "keeps data in";
const HOLDS: &str = "holds data of";
const READS: &str = "reads";
const READ_BY: &str = "read by";
const USES_DB: &str = "connects to";
const USED_BY: &str = "connected to";
const STORES: &str = "stores its data in";
const DATA_FOR: &str = "holds database data";

static ROUTE_PORTS: &[Port] = &[port(SENDS, Side::Right, TRAFFIC, Direction::Output)];
static SERVICE_PORTS: &[Port] = &[
    port(KEEPS, Side::Right, STORAGE, Direction::Output),
    port(RECEIVES, Side::Left, TRAFFIC, Direction::Input),
    port(READS, Side::Right, SECRETS, Direction::Output),
    port(USES_DB, Side::Right, DATABASES, Direction::Output),
    port(CALLS, Side::Bottom, SERVICE_ADDRESS, Direction::Output),
    port(CALLED_BY, Side::Top, SERVICE_ADDRESS, Direction::Input),
];
static VM_PORTS: &[Port] = &[port(KEEPS, Side::Right, STORAGE, Direction::Output)];
static VOLUME_PORTS: &[Port] = &[
    Port {
        // Only one can write to a volume.
        capacity: NonZeroUsize::new(1),
        ..port(HOLDS, Side::Left, STORAGE, Direction::Input)
    },
    port(DATA_FOR, Side::Left, DATA, Direction::Input),
];

static SECRET_PORTS: &[Port] = &[port(READ_BY, Side::Left, SECRETS, Direction::Input)];
static DATABASE_PORTS: &[Port] = &[
    port(USED_BY, Side::Left, DATABASES, Direction::Input),
    port(STORES, Side::Right, DATA, Direction::Output),
];

const ROUTE: &str = "public address";
const SERVICE: &str = "service";
const VM: &str = "virtual machine";
const VOLUME: &str = "volume";
const SECRET: &str = "secret";
const DATABASE: &str = "database";

fn kind(thing: Thing) -> &'static str {
    match thing {
        Thing::Route(_) => ROUTE,
        Thing::Service(_) => SERVICE,
        Thing::Vm(_) => VM,
        Thing::Volume(_) => VOLUME,
        Thing::Secret(_) => SECRET,
        Thing::Database(_) => DATABASE,
    }
}

/// What the providers of one canvas know.
#[derive(Default)]
struct Known {
    map: RefCell<Map>,
    drawing: RefCell<BTreeMap<Thing, BlockVisual>>,
    progress: RefCell<BTreeMap<Thing, super::progress::BlockProgress>>,
    things: RefCell<BTreeMap<BlockId, Thing>>,
    parents: RefCell<BTreeMap<BlockId, BlockId>>,
    /// The connection to Canaveral is lost, so what shows may be old.
    stale: Cell<Option<&'static str>>,
    details_in_canvas: Cell<bool>,
    /// The lines that were handed over to be made or removed, until it is known
    /// what came of it.
    sent: RefCell<BTreeMap<ConnectionId, SubmissionId>>,
    removing: RefCell<BTreeMap<ConnectionId, RemovalSubmissionId>>,
}

/// How a service looks on the canvas.
pub fn service_kind() -> BlockKind {
    BlockKind {
        name: SERVICE,
        icon: "icons/box.svg",
        color: BlockColor::Kind(Kind::Service),
        ports: SERVICE_PORTS,
    }
}

#[derive(Clone)]
struct Things(Rc<Known>);

impl Provider for Things {
    fn visual(&self, block: BlockId, _: Zoom) -> BlockVisual {
        let things = self.0.things.borrow();
        let map = self.0.map.borrow();
        let drawing = self.0.drawing.borrow();
        let Some(thing) = things.get(&block) else {
            return BlockVisual::default();
        };
        let mut visual = drawing
            .get(thing)
            .or_else(|| map.blocks.get(thing))
            .cloned()
            .unwrap_or_default();
        if let Some(progress) = self.0.progress.borrow().get(thing) {
            let icon = visual
                .change()
                .map_or("icons/pencil.svg", |change| change.icon);
            visual.decorate().change = Some(crate::canvas::BlockChange {
                label: progress.label().into(),
                icon,
            });
        }
        visual
    }

    fn parent(&self, block: BlockId) -> Option<BlockId> {
        self.0.parents.borrow().get(&block).copied()
    }

    fn offers(&self, block: BlockId, action: Action) -> bool {
        let Some(thing) = self.0.things.borrow().get(&block).copied() else {
            return true;
        };
        let map = self.0.map.borrow();
        if map.planned.contains(&thing) {
            return matches!(
                action,
                Action::Look
                    | Action::Open
                    | Action::Move
                    | Action::ConnectFrom
                    | Action::ConnectTo
            );
        }
        match action {
            Action::Change => map.managed.contains_key(&thing),
            Action::Remove => true,
            Action::ConnectFrom | Action::ConnectTo => {
                map.managed.contains_key(&thing)
                    || matches!(
                        thing,
                        Thing::Route(_) | Thing::Service(_) | Thing::Volume(_) | Thing::Database(_)
                    )
            }
            _ => true,
        }
    }

    fn action(&self, block: BlockId, action: Action) -> Option<Result<(), Refusal>> {
        let thing = *self.0.things.borrow().get(&block)?;
        self.0.map.borrow().blocks.get(&thing)?;
        let stale = self.0.stale.get();
        if self.0.map.borrow().planned.contains(&thing) {
            return Some(match action {
                Action::Look | Action::Open => Ok(()),
                _ => stale.map_or(Ok(()), |why| Err(Refusal::new(why))),
            });
        }
        let refused = |why: Option<&String>| why.map_or(Ok(()), |why| Err(Refusal::new(why)));
        let map = self.0.map.borrow();
        if matches!(
            action,
            Action::Change
                | Action::Remove
                | Action::ConnectFrom
                | Action::ConnectTo
                | Action::Disconnect
        ) {
            if let Some(manager) = map.managed.get(&thing) {
                return Some(Err(Refusal::new(text::changed_there(manager))));
            }
        }
        Some(match action {
            Action::Look => Ok(()),
            Action::Open if self.0.details_in_canvas.get() => Ok(()),
            Action::Open => match thing {
                Thing::Volume(_) if !map.managed.contains_key(&thing) => {
                    Err(Refusal::new(text::VOLUME_NOT_OPENED))
                }
                Thing::Secret(_) => Err(Refusal::new(text::SECRET_NOT_OPENED)),
                _ => Ok(()),
            },
            Action::Change => return None,
            _ if stale.is_some() => stale.map_or(Ok(()), |why| Err(Refusal::new(why))),
            Action::Remove => Ok(()),
            Action::Move => Ok(()),
            Action::ConnectFrom | Action::ConnectTo => {
                if matches!(
                    thing,
                    Thing::Route(_) | Thing::Database(_) | Thing::Service(_)
                ) {
                    Ok(())
                } else {
                    refused(map.joins.get(&thing)?.as_ref().err())
                }
            }
            // The API takes a line away only with a change of what it starts at.
            Action::Disconnect => match thing {
                Thing::Route(_) => Err(Refusal::new(text::LINE_OF_ADDRESS)),
                Thing::Vm(_) => Err(Refusal::new(text::LINE_OF_VM)),
                Thing::Secret(_) => Err(Refusal::new(text::LINE_OF_SECRET)),
                Thing::Database(_) => refused(map.fixed.get(&thing)),
                Thing::Service(_) | Thing::Volume(_) => refused(map.fixed.get(&thing)),
            },
        })
    }

    fn connection(&self, block: BlockId, port: &Port, _: PortType) -> Option<Result<(), Refusal>> {
        let thing = *self.0.things.borrow().get(&block)?;
        let map = self.0.map.borrow();
        if map.planned.contains(&thing) && port.kind != DATABASES {
            return Some(Err(Refusal::new(text::CREATE_SERVICES_FIRST)));
        }
        Some(match port.kind {
            STORAGE => map
                .joins
                .get(&thing)?
                .as_ref()
                .map(|_| ())
                .map_err(Refusal::new),
            SERVICE_ADDRESS if port.direction == Direction::Input => Ok(()),
            DATABASES | TRAFFIC | SERVICE_ADDRESS => map
                .fixed
                .get(&thing)
                .map_or(Ok(()), |why| Err(Refusal::new(why))),
            DATA => Err(Refusal::new(text::DATABASE_DATA)),
            _ => Err(Refusal::new(text::SENT_FROM_ADDRESS)),
        })
    }

    fn starts_connection(&self, block: BlockId, port: &Port) -> Option<Result<(), Refusal>> {
        if matches!(port.kind, TRAFFIC | SERVICE_ADDRESS) && port.direction == Direction::Input {
            return None;
        }
        self.connection(block, port, port.kind)
    }

    fn connects_to_itself(&self, port: &Port) -> bool {
        port.kind != SERVICE_ADDRESS
    }

    /// The edit of the service makes it, and says what came of it.
    fn submit_connection(&self, request: ConnectionRequest<'_>) -> Result<(), Refusal> {
        let line = request.id.connection();
        self.0.sent.borrow_mut().insert(line, request.id);
        Ok(())
    }

    fn submit_removal(
        &self,
        id: RemovalSubmissionId,
        line: ConnectionRequest<'_>,
    ) -> Result<(), Refusal> {
        let line = line.id.connection();
        self.0.removing.borrow_mut().insert(line, id);
        Ok(())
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
fn kinds() -> [BlockKind; 6] {
    let route = BlockKind {
        name: ROUTE,
        icon: "icons/globe.svg",
        color: BlockColor::Kind(Kind::Address),
        ports: ROUTE_PORTS,
    };
    let vm = BlockKind {
        name: VM,
        icon: "icons/monitor.svg",
        color: BlockColor::Kind(Kind::Vm),
        ports: VM_PORTS,
    };
    let volume = BlockKind {
        name: VOLUME,
        icon: "icons/hard-drive.svg",
        color: BlockColor::Kind(Kind::Volume),
        ports: VOLUME_PORTS,
    };
    let secret = BlockKind {
        name: SECRET,
        icon: "icons/key-round.svg",
        color: BlockColor::Kind(Kind::Secret),
        ports: SECRET_PORTS,
    };
    let database = BlockKind {
        name: DATABASE,
        icon: "icons/database.svg",
        color: BlockColor::Kind(Kind::Database),
        ports: DATABASE_PORTS,
    };
    [route, service_kind(), vm, volume, secret, database]
}

fn validate_at_startup(
    kinds: impl IntoIterator<Item = BlockKind>,
) -> Result<Registry, RegistrationError> {
    let provider = Things(Rc::new(Known::default()));
    let mut registry = Registry::default();
    for kind in kinds {
        registry.register(kind, provider.clone())?;
    }
    Ok(registry)
}

thread_local! {
    static KINDS: RefCell<Result<Registry, RegistrationError>> = RefCell::new(validate_at_startup(kinds()));
}

pub(crate) fn validate_kinds() -> Result<(), RegistrationError> {
    KINDS.with(|result| result.borrow().as_ref().map(|_| ()).map_err(|error| *error))
}

/// Keeps a canvas the same as the project.
pub struct ProjectBlocks {
    known: Rc<Known>,
    ids: BTreeMap<Thing, BlockId>,
    lines: BTreeMap<Line, ConnectionId>,
    next: u64,
    /// The positions of the first drawing, and the places made for arrivals
    /// since. Shared places or moves take precedence over these.
    anchors: Option<BTreeMap<Thing, BlockPosition>>,
}

impl ProjectBlocks {
    /// An empty canvas that knows the kinds of blocks of a project.
    pub fn canvas() -> (Self, Canvas) {
        let known = Rc::new(Known::default());
        let registry = KINDS.with(|result| {
            result
                .borrow()
                .as_ref()
                .expect("validated project canvas block kinds")
                .with_provider(Things(known.clone()))
        });
        let blocks = Self {
            known,
            ids: BTreeMap::new(),
            lines: BTreeMap::new(),
            next: 0,
            anchors: None,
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

    pub(super) fn keep_layout(&mut self, canvas: &Canvas) {
        if self.anchors.is_none() {
            self.anchors = Some(
                self.all()
                    .filter(|(_, block)| !self.is_part(*block))
                    .filter_map(|(thing, block)| Some((thing, canvas.block_position(block)?)))
                    .collect(),
            );
        }
    }

    pub(super) fn is_part(&self, block: BlockId) -> bool {
        self.known.parents.borrow().contains_key(&block)
    }

    pub(super) fn set_progress(
        &self,
        progress: BTreeMap<Thing, super::progress::BlockProgress>,
    ) -> bool {
        let mut before = self.known.progress.borrow_mut();
        if *before == progress {
            return false;
        }
        *before = progress;
        true
    }

    /// Whether what shows may be old. Refresh the view after a change.
    pub fn set_stale_reason(&self, stale: Option<&'static str>) -> bool {
        self.known.stale.replace(stale) != stale
    }

    /// A narrow window opens a part's details in place of its drawing.
    pub(super) fn set_details_in_canvas(&self, show: bool) {
        self.known.details_in_canvas.set(show);
    }

    /// Makes the canvas show `map`: what is gone disappears with its lines,
    /// and every block goes to its saved place. A draft stays where it is
    /// being edited. Other places are worked out from the whole map.
    pub fn show(
        &mut self,
        map: Map,
        saved: &BTreeMap<Thing, BlockPosition>,
        canvas: &mut Canvas,
    ) -> Result<(), Refusal> {
        self.show_after_move(map, saved, &BTreeMap::new(), canvas)
    }

    pub(super) fn show_after_move(
        &mut self,
        map: Map,
        saved: &BTreeMap<Thing, BlockPosition>,
        moved: &BTreeMap<Thing, BlockPosition>,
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
            self.known.removing.borrow_mut().remove(&id);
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
        let drafts = self
            .all()
            .filter(|(thing, _)| map.planned.contains(thing))
            .filter_map(|(thing, block)| Some((thing, canvas.block_position(block)?)));
        let mut kept = self.anchors.clone().unwrap_or_default();
        kept.extend(drafts);
        kept.extend(saved);
        let (mut drawing, parents) = super::presentation::drawing(&map);
        if self.anchors.is_none() && !map.planned.is_empty() {
            // An unfinished addition takes a free place among the project
            // blocks. Its own place must not anchor their automatic layout.
            let mut settled = drawing.clone();
            settled
                .blocks
                .retain(|thing, _| !map.planned.contains(thing));
            let settled = arrange(&settled, saved);
            kept.extend(settled);
        }
        kept.extend(moved);
        let mut places = arrange(&drawing, &kept);
        if let Some(anchors) = &mut self.anchors {
            anchors.retain(|thing, _| map.blocks.contains_key(thing));
            for (&thing, &at) in &places {
                anchors.entry(thing).or_insert(at);
            }
        }
        places.extend(
            parents
                .iter()
                .map(|(part, parent)| (*part, kept.get(part).copied().unwrap_or(places[parent])))
                .collect::<Vec<_>>(),
        );
        let lines = map.lines.clone();
        for (thing, place) in places {
            if let Some(id) = self.ids.get(&thing) {
                if moved.contains_key(&thing) {
                    canvas.settle_moved_block(*id, place)?;
                } else {
                    canvas.place_block(*id, place)?;
                }
                continue;
            }
            let id = BlockId(self.next);
            self.next += 1;
            self.known.things.borrow_mut().insert(id, thing);
            self.ids.insert(thing, id);
            canvas.observe_block_at(id, kind(thing), place)?;
        }
        let mut attached = BTreeMap::<_, Vec<_>>::new();
        for (&part, &parent) in &parents {
            attached.entry(parent).or_default().push(part);
        }
        for (parent, mut parts) in attached {
            super::presentation::order_parts(&mut parts, &map);
            let block = drawing.blocks.get_mut(&parent).expect("a visible parent");
            let decoration = block.decorate();
            decoration.parts = parts.iter().map(|part| self.ids[part]).collect();
            let volumes = parts.iter().filter(|part| matches!(part, Thing::Volume(_)));
            for (row, part) in decoration
                .footer
                .iter_mut()
                .filter(|row| row.icon.is_some())
                .zip(volumes)
            {
                row.part = self.ids.get(part).copied();
            }
        }
        self.known.map.replace(map);
        self.known.drawing.replace(drawing.blocks);
        self.known.parents.replace(
            parents
                .into_iter()
                .map(|(part, parent)| (self.ids[&part], self.ids[&parent]))
                .collect(),
        );
        for line in lines {
            if self.lines.contains_key(&line) {
                continue;
            }
            // One that was handed over exists now.
            let sent = self.waiting(line, canvas).and_then(|id| {
                let sent = self.known.sent.borrow_mut().remove(&id)?;
                canvas.finish_connection(sent, Ok(())).ok()?;
                Some(id)
            });
            let id = match sent {
                Some(id) => id,
                None => {
                    let (from, to) = self.endpoints(line);
                    canvas.observe_connection(from, to)?
                }
            };
            self.lines.insert(line, id);
        }
        Ok(())
    }

    /// The ports that a line joins. Both of its ends are on the canvas.
    fn endpoints(&self, line: Line) -> (Endpoint, Endpoint) {
        let (from, to) = match line.to {
            Thing::Volume(_) if matches!(line.from, Thing::Database(_)) => (STORES, DATA_FOR),
            Thing::Volume(_) => (KEEPS, HOLDS),
            Thing::Database(_) => (USES_DB, USED_BY),
            Thing::Secret(_) => (READS, READ_BY),
            Thing::Service(_) if matches!(line.from, Thing::Service(_)) => (CALLS, CALLED_BY),
            _ => (SENDS, RECEIVES),
        };
        let end = |thing: &Thing, port: &str| Endpoint {
            block: self.ids[thing],
            port: port.into(),
        };
        (end(&line.from, from), end(&line.to, to))
    }

    /// The line that is drawn here and is not real yet.
    fn waiting(&self, line: Line, canvas: &Canvas) -> Option<ConnectionId> {
        if matches!(line.to, Thing::Database(_))
            || matches!(line.from, Thing::Route(_))
            || matches!((line.from, line.to), (Thing::Service(_), Thing::Service(_)))
        {
            return self.binding_connection(line, canvas);
        }
        let ends = ends(line)?;
        let mut waiting = self.drafts(canvas);
        waiting.find_map(|(id, of)| (of == ends).then_some(id))
    }

    pub(super) fn binding_line(&self, id: ConnectionId, canvas: &Canvas) -> Option<Line> {
        let (_, connection) = canvas.visible_connections().find(|(line, _)| *line == id)?;
        let ends = (
            self.thing(connection.start.block)?,
            self.thing(connection.end.block)?,
        );
        let (service, database) = match ends {
            (service @ Thing::Service(_), database @ Thing::Database(_))
            | (database @ Thing::Database(_), service @ Thing::Service(_)) => (service, database),
            _ => return None,
        };
        Some(Line {
            from: service,
            to: database,
        })
    }

    pub(super) fn address_line(&self, id: ConnectionId, canvas: &Canvas) -> Option<Line> {
        let (_, connection) = canvas.visible_connections().find(|(line, _)| *line == id)?;
        let from = self.thing(connection.start.block)?;
        let to = self.thing(connection.end.block)?;
        matches!((from, to), (Thing::Route(_), Thing::Service(_))).then_some(Line { from, to })
    }

    pub(super) fn service_line(&self, id: ConnectionId, canvas: &Canvas) -> Option<Line> {
        let (_, connection) = canvas.visible_connections().find(|(line, _)| *line == id)?;
        let from = self.thing(connection.start.block)?;
        let to = self.thing(connection.end.block)?;
        if !matches!((from, to), (Thing::Service(_), Thing::Service(_))) {
            return None;
        }
        match connection.start.port.as_str() {
            CALLS => Some(Line { from, to }),
            CALLED_BY => Some(Line { from: to, to: from }),
            _ => None,
        }
    }

    pub(super) fn removed_service_lines(&self, canvas: &Canvas) -> Vec<Line> {
        self.lines
            .keys()
            .copied()
            .filter(|line| matches!((line.from, line.to), (Thing::Service(_), Thing::Service(_))))
            .filter(|&line| self.binding_removal(line, canvas).is_some())
            .collect()
    }

    fn binding_connection(&self, line: Line, canvas: &Canvas) -> Option<ConnectionId> {
        let from = self.block(line.from)?;
        let to = self.block(line.to)?;
        canvas.visible_connections().find_map(|(id, connection)| {
            let pair = (connection.start.block, connection.end.block);
            let pair_matches = match (line.from, line.to) {
                (Thing::Service(_), Thing::Service(_)) => {
                    let output_first = connection.start.port == CALLS;
                    pair == if output_first { (from, to) } else { (to, from) }
                }
                _ => pair == (from, to) || pair == (to, from),
            };
            (connection.state != ConnectionState::Real && pair_matches).then_some(id)
        })
    }

    pub(super) fn binding_removal(&self, line: Line, canvas: &Canvas) -> Option<RemovalDraftId> {
        let id = self.lines.get(&line)?;
        canvas
            .removals()
            .find_map(|(removed, of, _)| (of == *id).then_some(removed))
    }

    pub(super) fn removed_bindings(&self, canvas: &Canvas) -> Vec<Line> {
        self.lines
            .iter()
            .filter_map(|(&line, _)| {
                matches!(line.to, Thing::Database(_))
                    .then(|| self.binding_removal(line, canvas).map(|_| line))
                    .flatten()
            })
            .collect()
    }

    pub(super) fn stage_binding(
        &self,
        line: Line,
        removes: bool,
        canvas: &mut Canvas,
    ) -> Result<(), Refusal> {
        if removes {
            if self.binding_removal(line, canvas).is_none() {
                let id = self
                    .lines
                    .get(&line)
                    .ok_or_else(|| Refusal::new(text::NOTHING_TO_CHANGE))?;
                canvas.draft_removal(*id)?;
            }
        } else if self.binding_connection(line, canvas).is_none() {
            if self.block(line.from).is_none() || self.block(line.to).is_none() {
                return Err(Refusal::new(text::NOTHING_TO_CHANGE));
            }
            let (from, to) = self.endpoints(line);
            canvas.draft_connection(from, to)?;
        }
        Ok(())
    }

    pub(super) fn has_binding(&self, line: Line, removes: bool, canvas: &Canvas) -> bool {
        if removes {
            self.binding_removal(line, canvas).is_some()
        } else {
            self.binding_connection(line, canvas).is_some()
        }
    }

    pub(super) fn send_binding(
        &self,
        line: Line,
        removes: bool,
        canvas: &mut Canvas,
    ) -> Result<(), Refusal> {
        let gone = || Refusal::new(text::NOTHING_TO_CHANGE);
        if removes {
            canvas.submit_removal(self.binding_removal(line, canvas).ok_or_else(gone)?)
        } else {
            canvas.submit_connection(self.binding_connection(line, canvas).ok_or_else(gone)?)
        }
    }

    pub(super) fn withdraw_binding(&self, line: Line, removes: bool, canvas: &mut Canvas) {
        if removes {
            let Some(draft) = self.binding_removal(line, canvas) else {
                return;
            };
            if let Some(sent) = self
                .lines
                .get(&line)
                .and_then(|id| self.known.removing.borrow_mut().remove(id))
            {
                let _ = canvas.finish_removal(sent, Err(Refusal::new(text::NOTHING_TO_CHANGE)));
            }
            let _ = canvas.discard_removal(draft);
        } else if let Some(id) = self.binding_connection(line, canvas) {
            if let Some(sent) = self.known.sent.borrow_mut().remove(&id) {
                let _ = canvas.finish_connection(sent, Err(Refusal::new(text::NOTHING_TO_CHANGE)));
            }
            let _ = canvas.discard_connection(id);
        }
    }

    /// Every line that is drawn and not real yet.
    fn drafts<'a>(&'a self, canvas: &'a Canvas) -> impl Iterator<Item = (ConnectionId, Ends)> + 'a {
        let lines = canvas.visible_connections();
        lines
            .filter(|(_, line)| line.state != ConnectionState::Real)
            .filter_map(|(id, line)| {
                let one = self.thing(line.start.block)?;
                let other = self.thing(line.end.block)?;
                let either = ends(Line {
                    from: one,
                    to: other,
                });
                Some((
                    id,
                    either.or(ends(Line {
                        from: other,
                        to: one,
                    }))?,
                ))
            })
    }

    /// Every line whose removal is proposed or on its way.
    fn removals<'a>(
        &'a self,
        canvas: &'a Canvas,
    ) -> impl Iterator<Item = (ConnectionId, Ends)> + 'a {
        canvas.removals().filter_map(|(_, of, _)| {
            let line = self.lines.iter().find(|(_, id)| **id == of);
            Some((of, ends(*line?.0)?))
        })
    }

    /// The service and the volume of a line that was just drawn.
    pub fn drafted(&self, line: ConnectionId, canvas: &Canvas) -> Option<Ends> {
        let mut drafts = self.drafts(canvas);
        drafts.find_map(|(id, ends)| (id == line).then_some(ends))
    }

    /// The lines that are drawn or taken away, and not applied.
    pub fn changed(&self, canvas: &Canvas) -> BTreeSet<Ends> {
        let drafts = self.drafts(canvas).chain(self.removals(canvas));
        drafts.map(|(_, ends)| ends).collect()
    }

    /// The lines whose removal is proposed or on its way.
    pub fn removed(&self, canvas: &Canvas) -> BTreeSet<Ends> {
        self.removals(canvas).map(|(_, ends)| ends).collect()
    }

    /// Draws a change that is not on the canvas. One that is not possible any
    /// more gets the reason.
    pub fn draft(&self, ends: Ends, change: &Change, canvas: &mut Canvas) -> Result<(), Refusal> {
        let line = line(ends);
        let gone = || Refusal::new(text::NOTHING_TO_CHANGE);
        match change {
            Change::Attach(_) => {
                let known = |thing| self.ids.contains_key(&thing);
                if !known(line.from) || !known(line.to) {
                    return Err(gone());
                }
                let (from, to) = self.endpoints(line);
                canvas.draft_connection(from, to).map(|_| ())
            }
            Change::Detach => {
                let id = self.lines.get(&line).ok_or_else(gone)?;
                canvas.draft_removal(*id).map(|_| ())
            }
        }
    }

    /// Takes a change off the canvas, wherever it stands.
    pub fn withdraw(&self, of: Ends, canvas: &mut Canvas) {
        let failed = || Err(Refusal::new(text::NOTHING_TO_CHANGE));
        let drafts = self.drafts(canvas).filter(|(_, ends)| *ends == of);
        for (id, _) in drafts.collect::<Vec<_>>() {
            if let Some(sent) = self.known.sent.borrow_mut().remove(&id) {
                let _ = canvas.finish_connection(sent, failed());
            }
            let _ = canvas.discard_connection(id);
        }
        let Some(line) = self.lines.get(&line(of)) else {
            return;
        };
        if let Some(sent) = self.known.removing.borrow_mut().remove(line) {
            let _ = canvas.finish_removal(sent, failed());
        }
        let removals = canvas.removals().filter(|(_, of, _)| of == line);
        for id in removals.map(|(id, ..)| id).collect::<Vec<_>>() {
            let _ = canvas.discard_removal(id);
        }
    }

    /// Hands the changes of a service over. The canvas asks once more whether
    /// each is possible, and keeps them busy until the project shows them.
    pub fn submit(
        &self,
        service: Id,
        volumes: &BTreeSet<Id>,
        canvas: &mut Canvas,
    ) -> Result<(), Refusal> {
        let ours = |(id, (of, volume)): (ConnectionId, Ends)| {
            (of == service && volumes.contains(&volume)).then_some(id)
        };
        let drafts: Vec<_> = self.drafts(canvas).filter_map(ours).collect();
        for id in drafts {
            canvas.submit_connection(id)?;
        }
        let removals = canvas.removals().filter(|(_, line, state)| {
            let mut lines = self.lines.iter();
            let line = lines.find(|(_, id)| *id == line);
            **state == RemovalState::Draft
                && line
                    .and_then(|(line, _)| ends(*line))
                    .is_some_and(|(of, volume)| of == service && volumes.contains(&volume))
        });
        for id in removals.map(|(id, ..)| id).collect::<Vec<_>>() {
            canvas.submit_removal(id)?;
        }
        Ok(())
    }
}

/// The service and the volume that a line joins, if those are its ends.
fn ends(line: Line) -> Option<Ends> {
    match line {
        Line {
            from: Thing::Service(service),
            to: Thing::Volume(volume),
        } => Some((service, volume)),
        _ => None,
    }
}

/// The line between a service and a volume.
pub fn line((service, volume): Ends) -> Line {
    Line {
        from: Thing::Service(service),
        to: Thing::Volume(volume),
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::AssetSource as _;

    use super::*;
    use crate::kit;

    #[gpui_kit::test]
    fn startup_refuses_duplicate_block_kinds(cx: &mut gpui_kit::TestAppContext) {
        assert_eq!(validate_kinds(), Ok(()));
        let duplicate = validate_at_startup(kinds().into_iter().chain([service_kind()]));
        let previous = KINDS.with(|kinds| kinds.replace(duplicate));
        let directory = tempfile::tempdir().unwrap();
        let connection = crate::api::Connection::from_settings(crate::api::Settings {
            api: Some("invalid address".into()),
            profiles_root: Some(directory.path().to_owned()),
            ..Default::default()
        });
        let result = cx.update(|cx| crate::init(connection, cx));
        let _ = KINDS.with(|kinds| kinds.replace(previous));
        let error = result.unwrap_err();
        assert_eq!(error, RegistrationError::DuplicateKind(SERVICE));
        assert_eq!(
            error.to_string(),
            format!("The block kind {SERVICE:?} is registered twice.")
        );
    }

    #[test]
    fn automatic_places_are_the_same_in_every_order_of_the_reads() {
        use crate::kit::measure::{CANVAS_GRID, CANVAS_START};

        fn id(last: usize) -> Id {
            format!("00000000-0000-4000-8000-{last:012}")
                .parse()
                .unwrap()
        }
        let [address, service, database, volume, secret] = [
            Thing::Route(id(1)),
            Thing::Service(id(2)),
            Thing::Database(id(3)),
            Thing::Volume(id(4)),
            Thing::Secret(id(5)),
        ];
        let things = [address, service, database, volume, secret];
        let lines = [
            Line {
                from: address,
                to: service,
            },
            Line {
                from: service,
                to: database,
            },
            Line {
                from: database,
                to: volume,
            },
            Line {
                from: service,
                to: secret,
            },
        ];
        let map = |seen: &[Thing]| Map {
            blocks: seen
                .iter()
                .map(|&thing| {
                    (
                        thing,
                        BlockVisual {
                            label: kind(thing).into(),
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            lines: lines
                .iter()
                .copied()
                .filter(|line| seen.contains(&line.from) && seen.contains(&line.to))
                .collect(),
            ..Map::default()
        };
        let saved = BTreeMap::from([(database, BlockPosition { x: 437., y: 137. })]);
        let expected = |saved: &BTreeMap<_, _>| {
            let (drawing, _) = super::super::presentation::drawing(&map(&things));
            arrange(&drawing, saved)
        };
        let visit = |order: &[Thing]| {
            for saved in [&BTreeMap::new(), &saved] {
                let (mut blocks, mut canvas) = ProjectBlocks::canvas();
                for count in 1..=order.len() {
                    blocks
                        .show(map(&order[..count]), saved, &mut canvas)
                        .unwrap();
                }
                let actual: BTreeMap<_, _> = blocks
                    .all()
                    .map(|(thing, block)| (thing, canvas.block_position(block).unwrap()))
                    .collect();
                let expected = expected(saved);
                for (thing, place) in &expected {
                    assert_eq!(&actual[thing], place, "{order:?}");
                    if let Some(kept) = saved.get(thing) {
                        assert_eq!(place, kept);
                    } else {
                        assert_eq!((place.x % CANVAS_GRID, place.y % CANVAS_GRID), (0., 0.));
                    }
                }
                assert_eq!(actual[&address], actual[&service]);
                assert_eq!(actual[&volume], actual[&database]);
                if saved.is_empty() {
                    assert_eq!(
                        actual[&address],
                        BlockPosition {
                            x: CANVAS_START,
                            y: CANVAS_START
                        }
                    );
                }
            }
        };
        fn orders(remaining: &mut [Thing], prefix: &mut Vec<Thing>, visit: &impl Fn(&[Thing])) {
            if remaining.is_empty() {
                visit(prefix);
            }
            for index in 0..remaining.len() {
                remaining.swap(0, index);
                prefix.push(remaining[0]);
                orders(&mut remaining[1..], prefix, visit);
                prefix.pop();
                remaining.swap(0, index);
            }
        }
        let mut order = things;
        orders(&mut order, &mut Vec::new(), &visit);
    }

    #[test]
    fn every_kind_of_block_has_an_icon_that_the_application_carries() {
        for kind in kinds() {
            let icon = kit::Assets.load(kind.icon).unwrap();
            assert!(icon.is_some(), "{}: {}", kind.name, kind.icon);
        }
    }
}
