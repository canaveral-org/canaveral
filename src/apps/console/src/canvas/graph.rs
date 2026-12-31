use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    Action, BlockId, BlockKind, BlockVisual, Command, ConnectionRequest, Port, Provider, Refusal,
    Registry, Zoom,
};

#[derive(Debug, PartialEq)]
pub enum BlockView {
    Known(BlockVisual),
    Unknown { kind: String },
    Failed { kind: String, refusal: Refusal },
}

enum BlockDisplay<'a> {
    Visual(&'a dyn Provider),
    Placeholder(BlockView),
}

/// A point in canvas space, independent of the viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlockPosition {
    pub x: f32,
    pub y: f32,
}

impl BlockPosition {
    /// Further out, places would no longer be exact enough to draw.
    const FURTHEST: f32 = 1_000_000.;

    fn validate(self) -> Result<(), Refusal> {
        // A number that is not finite is not within it either.
        if [self.x, self.y].iter().all(|at| at.abs() <= Self::FURTHEST) {
            Ok(())
        } else {
            Err(Refusal::new("This place is too far away for a block."))
        }
    }
}

struct Block {
    kind: String,
    failed: Cell<bool>,
    position: BlockPosition,
}

impl Block {
    fn call<T>(&self, callback: impl FnOnce() -> T) -> Result<T, Refusal> {
        if !self.failed.get() {
            // Providers can use interior state. After a panic, stop asking
            // about this block and leave the other blocks available.
            if let Ok(value) = catch_unwind(AssertUnwindSafe(callback)) {
                return Ok(value);
            }
            self.failed.set(true);
        }
        Err(Refusal::new("This block's provider failed."))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoint {
    pub block: BlockId,
    pub port: String,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ConnectionId(u64);

impl ConnectionId {
    pub(super) fn number(self) -> u64 {
        self.0
    }
}

/// Only the submitting provider is handed the identifier used to resolve
/// a busy connection. All canvases allocate from the same ID space.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubmissionId(ConnectionId);

impl SubmissionId {
    /// The connection this is about, for the code that supplied it.
    pub fn connection(self) -> ConnectionId {
        self.0
    }
}

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(0);

fn next_connection_id() -> Result<ConnectionId, Refusal> {
    NEXT_CONNECTION
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map(ConnectionId)
        .map_err(|_| Refusal::new("No connection IDs remain."))
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct RemovalDraftId(ConnectionId);

/// Only the original submitting provider receives the token for a removal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemovalSubmissionId(RemovalDraftId);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemovalState {
    Draft,
    Busy,
    Failed(Refusal),
}

const CONNECTING: &str = "This line is still being connected.";
const REMOVING: &str = "This line is still being removed.";

/// One thing the person did, for [`Canvas::undo`].
enum Step {
    /// Where these blocks were before it.
    Moved(Vec<(BlockId, BlockPosition)>),
    Drawn(ConnectionId),
    Removing(RemovalDraftId),
    /// The line between these ports was removed on this person's request.
    Removed(Endpoint, Endpoint),
}

/// What [`Canvas::undo`] did. A change that was applied is not taken back
/// but proposed the other way around, as a draft to submit.
#[derive(Debug, Eq, PartialEq)]
pub enum Undone {
    Nothing,
    Moved(Vec<BlockId>),
    /// A draft of a line, or of its removal, is gone.
    Withdrawn,
    Removing(RemovalDraftId),
    Drafted(ConnectionId),
}

struct ConnectionRemoval {
    connection: ConnectionId,
    state: RemovalState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectionState {
    Draft,
    Busy,
    Real,
    Failed(Refusal),
}

#[derive(Debug, Eq, PartialEq)]
pub struct Connection {
    pub start: Endpoint,
    pub end: Endpoint,
    pub state: ConnectionState,
}

impl Connection {
    /// Whether it is between these ports, in either direction.
    fn joins(&self, one: &Endpoint, other: &Endpoint) -> bool {
        (&self.start == one && &self.end == other) || (&self.start == other && &self.end == one)
    }
}

struct ResolvedPort<'a> {
    block: &'a Block,
    provider: &'a dyn Provider,
    port: &'a Port,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GroupId(pub u64);

struct Group {
    label: String,
    collapsed: bool,
}

#[derive(Debug, PartialEq)]
pub enum DisplayNode<'a> {
    Block {
        id: BlockId,
        group: Option<GroupId>,
        view: BlockView,
    },
    Group {
        id: GroupId,
        label: &'a str,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub enum DisplayEndpoint<'a> {
    Port(&'a Endpoint),
    Group(GroupId),
}

#[derive(Debug, Eq, PartialEq)]
pub struct DisplayConnection<'a> {
    pub id: ConnectionId,
    pub start: DisplayEndpoint<'a>,
    pub end: DisplayEndpoint<'a>,
    pub state: &'a ConnectionState,
}

/// Local canvas state. Provider callbacks never get a reference to this state.
pub struct Canvas {
    groups: BTreeMap<GroupId, Group>,
    memberships: BTreeMap<BlockId, GroupId>,
    registry: Registry,
    blocks: BTreeMap<BlockId, Block>,
    connections: BTreeMap<ConnectionId, Connection>,
    history: Vec<Step>,
    removals: BTreeMap<RemovalDraftId, ConnectionRemoval>,
}

impl Canvas {
    pub fn new(registry: Registry) -> Self {
        Self {
            groups: BTreeMap::new(),
            memberships: BTreeMap::new(),
            registry,
            blocks: BTreeMap::new(),
            connections: BTreeMap::new(),
            history: Vec::new(),
            removals: BTreeMap::new(),
        }
    }

    /// Record a block supplied by the app. A duplicate cannot change the
    /// owner of an existing block, including one that has active connections.
    pub fn observe_block(&mut self, id: BlockId, kind: impl Into<String>) -> Result<(), Refusal> {
        self.observe_block_at(id, kind, BlockPosition::default())
    }

    pub fn observe_block_at(
        &mut self,
        id: BlockId,
        kind: impl Into<String>,
        position: BlockPosition,
    ) -> Result<(), Refusal> {
        position.validate()?;
        let Entry::Vacant(entry) = self.blocks.entry(id) else {
            return Err(Refusal::new("This block ID already exists."));
        };
        entry.insert(Block {
            kind: kind.into(),
            failed: Cell::new(false),
            position,
        });
        Ok(())
    }

    /// Record that the app no longer has this block. Its lines, group
    /// membership and moves go with it.
    pub fn forget_block(&mut self, id: BlockId) -> Result<(), Refusal> {
        self.block(id)?;
        self.blocks.remove(&id);
        self.memberships.remove(&id);
        self.connections
            .retain(|_, connection| connection.start.block != id && connection.end.block != id);
        self.removals
            .retain(|_, removal| self.connections.contains_key(&removal.connection));
        self.forget_moves(id);
        self.history.retain(|step| match step {
            Step::Removing(removal) => self.removals.contains_key(removal),
            Step::Removed(start, end) => start.block != id && end.block != id,
            _ => true,
        });
        Ok(())
    }

    /// Record a place supplied by the app, without asking whether the block
    /// may move. Its earlier moves can no longer be undone, because that
    /// would put it back over what someone else did.
    pub fn place_block(&mut self, id: BlockId, position: BlockPosition) -> Result<(), Refusal> {
        position.validate()?;
        if self.block(id)?.position != position {
            self.blocks.get_mut(&id).expect("existing block").position = position;
            self.forget_moves(id);
        }
        Ok(())
    }

    /// Settles the current move at the place the host drew, preserving its undo.
    pub(crate) fn settle_moved_block(
        &mut self,
        id: BlockId,
        position: BlockPosition,
    ) -> Result<(), Refusal> {
        position.validate()?;
        self.movable_block(id)?.position = position;
        Ok(())
    }

    fn forget_moves(&mut self, id: BlockId) {
        self.history.retain_mut(|step| match step {
            Step::Moved(places) => {
                places.retain(|(moved, _)| *moved != id);
                !places.is_empty()
            }
            _ => true,
        });
    }

    /// Canvas-local layout. Use the block's view to decide whether to draw it.
    pub fn block_position(&self, id: BlockId) -> Option<BlockPosition> {
        self.blocks.get(&id).map(|block| block.position)
    }

    /// Commit the final position of a drag as one undoable move.
    pub fn move_block(&mut self, id: BlockId, position: BlockPosition) -> Result<(), Refusal> {
        self.move_blocks(&[(id, position)])
    }

    /// Commit blocks that moved together as one undoable step. If one of them
    /// may not move, none do.
    pub fn move_blocks(&mut self, moves: &[(BlockId, BlockPosition)]) -> Result<(), Refusal> {
        for (id, position) in moves {
            position.validate()?;
            self.movable_block(*id)?;
        }
        let mut step = Vec::new();
        for &(id, position) in moves {
            let block = self.movable_block(id)?;
            if block.position != position {
                step.push((id, std::mem::replace(&mut block.position, position)));
            }
        }
        if !step.is_empty() {
            self.history.push(Step::Moved(step));
        }
        Ok(())
    }

    pub(crate) fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }

    /// Undo the most recent move, line or removal. A move that may not be
    /// undone changes nothing and stays the next one, and so does a line that
    /// waits for its provider.
    pub fn undo(&mut self) -> Result<Undone, Refusal> {
        while let Some(step) = self.history.pop() {
            match self.undo_step(&step) {
                Ok(Some(undone)) => return Ok(undone),
                Ok(None) => {}
                Err(refusal) => {
                    let stays = match &step {
                        Step::Moved(_) => true,
                        Step::Drawn(id) => {
                            self.connection_state(*id) == Some(&ConnectionState::Busy)
                        }
                        Step::Removing(id) => self.removal_state(*id) == Some(&RemovalState::Busy),
                        Step::Removed(..) => false,
                    };
                    if stays {
                        self.history.push(step);
                    }
                    return Err(refusal);
                }
            }
        }
        Ok(Undone::Nothing)
    }

    /// None if nothing is left of this step to undo.
    fn undo_step(&mut self, step: &Step) -> Result<Option<Undone>, Refusal> {
        let undone = match step {
            Step::Moved(places) => {
                for &(id, _) in places {
                    self.movable_block(id)?;
                }
                let mut restored = Vec::new();
                for &(id, previous) in places.iter().rev() {
                    self.movable_block(id)?.position = previous;
                    restored.push(id);
                }
                Undone::Moved(restored)
            }
            &Step::Drawn(id) => match self.connection_state(id) {
                Some(ConnectionState::Draft) => {
                    self.discard_connection(id)?;
                    Undone::Withdrawn
                }
                Some(ConnectionState::Busy) => return Err(Refusal::new(CONNECTING)),
                Some(ConnectionState::Real) => Undone::Removing(self.propose_removal(id)?),
                Some(ConnectionState::Failed(_)) | None => return Ok(None),
            },
            &Step::Removing(id) => match self.removal_state(id) {
                Some(RemovalState::Draft) => {
                    self.discard_removal(id)?;
                    Undone::Withdrawn
                }
                Some(RemovalState::Busy) => return Err(Refusal::new(REMOVING)),
                Some(RemovalState::Failed(_)) | None => return Ok(None),
            },
            // Someone made the line again.
            Step::Removed(start, end) if self.vacant(start, end, None).is_err() => {
                return Ok(None);
            }
            Step::Removed(start, end) => {
                self.check_connection(start, end)?;
                let (start, end) = (start.clone(), end.clone());
                Undone::Drafted(self.connect(start, end, ConnectionState::Draft)?)
            }
        };
        Ok(Some(undone))
    }

    fn movable_block(&mut self, id: BlockId) -> Result<&mut Block, Refusal> {
        self.action(id, Action::Look)?;
        self.action(id, Action::Move)?;
        Ok(self.blocks.get_mut(&id).expect("authorized block exists"))
    }

    /// The registered kind of a block, unless this version does not know it.
    pub(super) fn kind(&self, id: BlockId) -> Option<&BlockKind> {
        let block = self.blocks.get(&id)?;
        self.registry.get(&block.kind).map(|entry| &entry.kind)
    }

    pub fn action(&self, id: BlockId, action: Action) -> Result<(), Refusal> {
        self.action_offer(id, action)?
            .unwrap_or_else(|| Err(Refusal::new("This cannot be done here.")))
    }

    /// An unsupported action has no menu entry.
    pub(super) fn offered(&self, id: BlockId, action: Action) -> Option<Result<(), Refusal>> {
        self.action_offer(id, action).ok().flatten()
    }

    fn action_offer(
        &self,
        id: BlockId,
        action: Action,
    ) -> Result<Option<Result<(), Refusal>>, Refusal> {
        let block = self.block(id)?;
        let provider = self.provider(block)?;
        block.call(|| {
            provider.offers(id, action).then(|| {
                provider
                    .action(id, action)
                    .unwrap_or_else(|| Err(Refusal::new("Not known yet.")))
            })
        })
    }

    /// Whether a line can start at this port of a block, or None without an
    /// answer. Only ports of one type can be joined, so that is the type its
    /// provider is asked about.
    pub(super) fn starts_at(&self, id: BlockId, port: &Port) -> Option<Result<(), Refusal>> {
        let block = self.block(id).ok()?;
        let provider = self.provider(block).ok()?;
        block
            .call(|| {
                if !provider.offers(id, Action::ConnectFrom) {
                    return None;
                }
                provider.starts_connection(id, port)
            })
            .unwrap_or_else(|refusal| Some(Err(refusal)))
    }

    /// Whether a new line may start at this port now.
    pub(super) fn may_start(&self, id: BlockId, port: &Port) -> Result<(), Refusal> {
        self.action(id, Action::ConnectFrom)?;
        let endpoint = Endpoint {
            block: id,
            port: port.name.into(),
        };
        self.room(&endpoint, port, None)
    }

    /// What its provider adds to the menu of a block.
    pub(super) fn commands(&self, id: BlockId) -> Vec<Command> {
        let commands = || {
            let block = self.block(id)?;
            let provider = self.provider(block)?;
            block.call(|| provider.commands(id))
        };
        commands().unwrap_or_default()
    }

    pub fn view(&self, id: BlockId, zoom: Zoom) -> Option<BlockView> {
        let block = self.blocks.get(&id)?;
        Some(match self.block_display(id, block)? {
            BlockDisplay::Placeholder(view) => view,
            BlockDisplay::Visual(provider) => match block.call(|| provider.visual(id, zoom)) {
                Ok(visual) => BlockView::Known(visual),
                Err(refusal) => BlockView::Failed {
                    kind: block.kind.clone(),
                    refusal,
                },
            },
        })
    }

    fn block_display<'a>(&'a self, id: BlockId, block: &'a Block) -> Option<BlockDisplay<'a>> {
        let Ok(provider) = self.provider(block) else {
            return Some(BlockDisplay::Placeholder(BlockView::Unknown {
                kind: block.kind.clone(),
            }));
        };
        match self.action(id, Action::Look) {
            Ok(()) => Some(BlockDisplay::Visual(provider)),
            Err(refusal) => block.failed.get().then(|| {
                BlockDisplay::Placeholder(BlockView::Failed {
                    kind: block.kind.clone(),
                    refusal,
                })
            }),
        }
    }

    pub fn ports(&self, id: BlockId) -> Result<&[Port], Refusal> {
        self.action(id, Action::Look)?;
        let block = self.block(id)?;
        Ok(self
            .registry
            .get(&block.kind)
            .expect("known block kind")
            .kind
            .ports)
    }

    /// Use for hover feedback, and call again when either provider's answers
    /// change. A successful check alone does not reserve a port.
    pub fn check_connection(&self, start: &Endpoint, end: &Endpoint) -> Result<(), Refusal> {
        self.validate_connection(start, end, None).map(|_| ())
    }

    /// The gesture's starting point owns submission, even when it is an input.
    pub fn draft_connection(
        &mut self,
        start: Endpoint,
        end: Endpoint,
    ) -> Result<ConnectionId, Refusal> {
        self.check_connection(&start, &end)?;
        let id = self.connect(start, end, ConnectionState::Draft)?;
        self.history.push(Step::Drawn(id));
        Ok(id)
    }

    /// Record a connection that already exists in the app. No provider is
    /// asked and no port is too full, but the ports must exist and match. It
    /// takes the place of a draft between the same ports.
    pub fn observe_connection(
        &mut self,
        start: Endpoint,
        end: Endpoint,
    ) -> Result<ConnectionId, Refusal> {
        matching(self.port(&start)?.port, self.port(&end)?.port)?;
        self.connections.retain(|_, connection| {
            connection.state != ConnectionState::Draft || !connection.joins(&start, &end)
        });
        self.vacant(&start, &end, None)?;
        self.connect(start, end, ConnectionState::Real)
    }

    /// Record that the app no longer has this connection, whatever its state.
    pub fn forget_connection(&mut self, id: ConnectionId) -> Result<(), Refusal> {
        if !self.connections.contains_key(&id) {
            return Err(Refusal::new("This connection does not exist."));
        }
        self.take_out(id);
        Ok(())
    }

    /// Takes out a line that is gone. A removal that was on its way is what
    /// did it; without one it was someone else, which is not undone here.
    fn take_out(&mut self, id: ConnectionId) {
        let Some(line) = self.connections.remove(&id) else {
            return;
        };
        let removals = &self.removals;
        self.history.retain_mut(|step| {
            let Step::Removing(removal) = step else {
                return true;
            };
            match removals.get(removal) {
                Some(removal) if removal.connection != id => true,
                Some(removal) if removal.state == RemovalState::Busy => {
                    *step = Step::Removed(line.start.clone(), line.end.clone());
                    true
                }
                _ => false,
            }
        });
        self.removals.retain(|_, removal| removal.connection != id);
    }

    fn connect(
        &mut self,
        start: Endpoint,
        end: Endpoint,
        state: ConnectionState,
    ) -> Result<ConnectionId, Refusal> {
        let id = next_connection_id()?;
        self.connections
            .insert(id, Connection { start, end, state });
        Ok(id)
    }

    pub fn submit_connection(&mut self, id: ConnectionId) -> Result<(), Refusal> {
        let connection = self.in_state(id, &ConnectionState::Draft)?;
        let result = self.submit(id, connection);
        let connection = self.connections.get_mut(&id).expect("existing draft");
        connection.state = match &result {
            Ok(()) => ConnectionState::Busy,
            Err(refusal) => ConnectionState::Failed(refusal.clone()),
        };
        result
    }

    /// A delayed or duplicate reply cannot update a finished connection.
    pub fn finish_connection(
        &mut self,
        id: SubmissionId,
        result: Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        self.in_state(id.0, &ConnectionState::Busy)?;
        self.connections
            .get_mut(&id.0)
            .expect("busy connection")
            .state = match result {
            Ok(()) => ConnectionState::Real,
            Err(refusal) => ConnectionState::Failed(refusal),
        };
        Ok(())
    }

    /// Undo a local draft or dismiss a failure. Busy and real connections
    /// stay until their provider makes a change.
    pub fn discard_connection(&mut self, id: ConnectionId) -> Result<(), Refusal> {
        let Entry::Occupied(entry) = self.connections.entry(id) else {
            return Err(Refusal::new("This connection does not exist."));
        };
        if !matches!(
            entry.get().state,
            ConnectionState::Draft | ConnectionState::Failed(_)
        ) {
            return Err(Refusal::new(
                "Only a draft or failed connection can be discarded.",
            ));
        }
        entry.remove();
        self.history
            .retain(|step| !matches!(step, Step::Drawn(line) if *line == id));
        Ok(())
    }

    pub fn connection_state(&self, id: ConnectionId) -> Option<&ConnectionState> {
        self.connections
            .get(&id)
            .map(|connection| &connection.state)
    }

    /// Propose to remove an applied connection, for explicit approval.
    pub fn draft_removal(&mut self, connection: ConnectionId) -> Result<RemovalDraftId, Refusal> {
        let id = self.propose_removal(connection)?;
        self.history.push(Step::Removing(id));
        Ok(id)
    }

    fn propose_removal(&mut self, connection: ConnectionId) -> Result<RemovalDraftId, Refusal> {
        self.removable_connection(connection)?;
        if self.removal_of(connection).is_some() {
            return Err(Refusal::new(
                "This connection already has a pending removal.",
            ));
        }
        let id = RemovalDraftId(next_connection_id()?);
        self.removals.insert(
            id,
            ConnectionRemoval {
                connection,
                state: RemovalState::Draft,
            },
        );
        Ok(id)
    }

    pub fn discard_removal(&mut self, id: RemovalDraftId) -> Result<(), Refusal> {
        let Entry::Occupied(entry) = self.removals.entry(id) else {
            return Err(Refusal::new("This removal does not exist."));
        };
        if entry.get().state == RemovalState::Busy {
            return Err(Refusal::new("This removal has already been submitted."));
        }
        entry.remove();
        self.history
            .retain(|step| !matches!(step, Step::Removing(removal) if *removal == id));
        Ok(())
    }

    /// Every removal that was proposed and is not over.
    pub fn removals(
        &self,
    ) -> impl Iterator<Item = (RemovalDraftId, ConnectionId, &RemovalState)> + '_ {
        self.removals
            .iter()
            .map(|(&id, removal)| (id, removal.connection, &removal.state))
    }

    /// The removal of this connection that is a draft or on its way.
    pub(super) fn removal_of(
        &self,
        connection: ConnectionId,
    ) -> Option<(RemovalDraftId, &RemovalState)> {
        self.removals()
            .find(|(_, of, state)| *of == connection && !matches!(state, RemovalState::Failed(_)))
            .map(|(id, _, state)| (id, state))
    }

    pub fn removal_state(&self, id: RemovalDraftId) -> Option<&RemovalState> {
        self.removals.get(&id).map(|removal| &removal.state)
    }

    /// Explicit approval rechecks permissions before asking the original
    /// provider to remove its own submission.
    pub fn submit_removal(&mut self, id: RemovalDraftId) -> Result<(), Refusal> {
        let connection = self.removal_in_state(id, &RemovalState::Draft)?;
        let result = self.removable_connection(connection).and_then(|line| {
            let from = self.port(&line.start)?;
            let request = ConnectionRequest {
                id: SubmissionId(connection),
                block: line.start.block,
                port: from.port,
                peer_type: self.port(&line.end)?.port.kind,
            };
            from.block.call(|| {
                from.provider
                    .submit_removal(RemovalSubmissionId(id), request)
            })?
        });
        self.removals.get_mut(&id).expect("existing removal").state = match &result {
            Ok(()) => RemovalState::Busy,
            Err(refusal) => RemovalState::Failed(refusal.clone()),
        };
        result
    }

    /// Only a successful provider reply removes the applied line.
    pub fn finish_removal(
        &mut self,
        id: RemovalSubmissionId,
        result: Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let connection = self.removal_in_state(id.0, &RemovalState::Busy)?;
        match result {
            Ok(()) => {
                self.take_out(connection);
            }
            Err(refusal) => {
                self.removals
                    .get_mut(&id.0)
                    .expect("existing removal")
                    .state = RemovalState::Failed(refusal);
            }
        }
        Ok(())
    }

    fn removal_in_state(
        &self,
        id: RemovalDraftId,
        state: &RemovalState,
    ) -> Result<ConnectionId, Refusal> {
        self.removals
            .get(&id)
            .filter(|removal| &removal.state == state)
            .map(|removal| removal.connection)
            .ok_or_else(|| Refusal::new("The removal is no longer in the expected state."))
    }

    /// Whether this line can be taken back or proposed for removal.
    pub(super) fn may_remove(&self, id: ConnectionId) -> Result<(), Refusal> {
        match self.connection_state(id) {
            Some(ConnectionState::Draft) => Ok(()),
            Some(ConnectionState::Busy) => Err(Refusal::new(CONNECTING)),
            _ => self.removable_connection(id).map(|_| ()),
        }
    }

    /// Whether the proposed removal of this line can be taken back.
    pub(super) fn may_keep(&self, id: ConnectionId) -> Result<(), Refusal> {
        match self.removal_of(id) {
            Some((_, RemovalState::Busy)) => Err(Refusal::new(REMOVING)),
            _ => Ok(()),
        }
    }

    pub(super) fn may_undo(&self) -> Result<(), Refusal> {
        if self.history.is_empty() {
            return Err(Refusal::new("Nothing was changed."));
        }
        Ok(())
    }

    fn removable_connection(&self, id: ConnectionId) -> Result<&Connection, Refusal> {
        let line = self.in_state(id, &ConnectionState::Real)?;
        for endpoint in [&line.start, &line.end] {
            self.action(endpoint.block, Action::Look)?;
            self.action(endpoint.block, Action::Disconnect)?;
        }
        Ok(line)
    }

    /// Failed lines disappear, while their reason remains available by ID.
    pub fn visible_connections(&self) -> impl Iterator<Item = (ConnectionId, &Connection)> {
        self.connections
            .iter()
            .filter(|(_, connection)| {
                !matches!(connection.state, ConnectionState::Failed(_))
                    && self.action(connection.start.block, Action::Look).is_ok()
                    && self.action(connection.end.block, Action::Look).is_ok()
            })
            .map(|(&id, connection)| (id, connection))
    }

    pub fn create_group(&mut self, id: GroupId, label: impl Into<String>) -> Result<(), Refusal> {
        let Entry::Vacant(entry) = self.groups.entry(id) else {
            return Err(Refusal::new("This group ID already exists."));
        };
        entry.insert(Group {
            label: label.into(),
            collapsed: false,
        });
        Ok(())
    }

    /// Record layout supplied by the app. Membership never changes the owner
    /// of a block or which provider decides whether it can be displayed.
    pub fn set_block_group(
        &mut self,
        block: BlockId,
        group: Option<GroupId>,
    ) -> Result<(), Refusal> {
        self.block(block)?;
        if let Some(group) = group {
            if !self.groups.contains_key(&group) {
                return Err(Refusal::new("This group does not exist."));
            }
            self.memberships.insert(block, group);
        } else {
            self.memberships.remove(&block);
        }
        Ok(())
    }

    /// Record that the app no longer has this group. Its blocks stay.
    pub fn forget_group(&mut self, id: GroupId) -> Result<(), Refusal> {
        if self.groups.remove(&id).is_none() {
            return Err(Refusal::new("This group does not exist."));
        }
        self.memberships.retain(|_, group| *group != id);
        Ok(())
    }

    /// Every group with its label, and whether it is collapsed.
    pub fn groups(&self) -> impl Iterator<Item = (GroupId, &str, bool)> + '_ {
        self.groups
            .iter()
            .map(|(&id, group)| (id, group.label.as_str(), group.collapsed))
    }

    pub fn group_of(&self, block: BlockId) -> Option<GroupId> {
        self.memberships.get(&block).copied()
    }

    /// The blocks of a group that are shown when it is not collapsed. One that
    /// failed or has an unknown kind is, and one that may not be seen is not.
    pub fn group_members(&self, id: GroupId) -> impl Iterator<Item = BlockId> + '_ {
        self.memberships
            .iter()
            .filter(move |(_, &group)| group == id)
            .map(|(&block, _)| block)
            .filter(|id| {
                let block = self.blocks.get(id);
                block.is_some_and(|block| self.block_display(*id, block).is_some())
            })
    }

    pub(super) fn connection_ends(&self, id: ConnectionId) -> Option<[&Endpoint; 2]> {
        let line = self.connections.get(&id)?;
        Some([&line.start, &line.end])
    }

    pub fn set_group_collapsed(&mut self, id: GroupId, collapsed: bool) -> Result<(), Refusal> {
        self.groups
            .get_mut(&id)
            .ok_or_else(|| Refusal::new("This group does not exist."))?
            .collapsed = collapsed;
        Ok(())
    }

    /// A collapsed group has one display node if any of its members would
    /// be displayed on their own under the current provider decisions.
    pub fn display_nodes(&self, zoom: Zoom) -> impl Iterator<Item = DisplayNode<'_>> {
        let mut shown_groups = BTreeSet::new();
        self.blocks.iter().filter_map(move |(&id, block)| {
            if self.parent(id).is_some() {
                return None;
            }
            if let Some((group_id, group)) = self.collapsed_group(id) {
                if shown_groups.contains(&group_id) {
                    return None;
                }
                self.block_display(id, block)?;
                shown_groups.insert(group_id);
                Some(DisplayNode::Group {
                    id: group_id,
                    label: &group.label,
                })
            } else {
                self.view(id, zoom).map(|view| DisplayNode::Block {
                    id,
                    group: self.memberships.get(&id).copied(),
                    view,
                })
            }
        })
    }

    /// Route visible lines to collapsed groups at display time. An internal
    /// line is hidden while both endpoints are represented by the same group.
    pub fn display_connections(&self) -> impl Iterator<Item = DisplayConnection<'_>> {
        self.visible_connections().filter_map(|(id, connection)| {
            if self.parent(connection.start.block).is_some() || self.parent(connection.end.block).is_some() {
                return None;
            }
            let start = self.display_endpoint(&connection.start);
            let end = self.display_endpoint(&connection.end);
            if matches!((&start, &end), (DisplayEndpoint::Group(a), DisplayEndpoint::Group(b)) if a == b)
            {
                return None;
            }
            Some(DisplayConnection {
                id,
                start,
                end,
                state: &connection.state,
            })
        })
    }

    pub(super) fn parent(&self, id: BlockId) -> Option<BlockId> {
        let block = self.block(id).ok()?;
        let parent = self.provider(block).ok()?.parent(id)?;
        (id != parent && self.block(parent).is_ok()).then_some(parent)
    }

    pub(super) fn parts(&self) -> impl Iterator<Item = (BlockId, BlockId)> + '_ {
        self.blocks
            .keys()
            .filter_map(|&id| Some((id, self.parent(id)?)))
    }

    fn collapsed_group(&self, block: BlockId) -> Option<(GroupId, &Group)> {
        let id = *self.memberships.get(&block)?;
        let group = self
            .groups
            .get(&id)
            .expect("membership has an existing group");
        group.collapsed.then_some((id, group))
    }

    fn display_endpoint<'a>(&self, endpoint: &'a Endpoint) -> DisplayEndpoint<'a> {
        match self.collapsed_group(endpoint.block) {
            Some((id, _)) => DisplayEndpoint::Group(id),
            None => DisplayEndpoint::Port(endpoint),
        }
    }

    fn in_state(&self, id: ConnectionId, state: &ConnectionState) -> Result<&Connection, Refusal> {
        self.connections
            .get(&id)
            .filter(|connection| connection.state == *state)
            .ok_or_else(|| Refusal::new("The connection is no longer in the expected state."))
    }

    fn block(&self, id: BlockId) -> Result<&Block, Refusal> {
        self.blocks
            .get(&id)
            .ok_or_else(|| Refusal::new("This block does not exist."))
    }

    fn provider(&self, block: &Block) -> Result<&dyn Provider, Refusal> {
        self.registry
            .get(&block.kind)
            .map(|entry| entry.provider.as_ref())
            .ok_or_else(|| Refusal::new("This block kind is unavailable."))
    }

    fn port(&self, endpoint: &Endpoint) -> Result<ResolvedPort<'_>, Refusal> {
        let block = self.block(endpoint.block)?;
        let entry = self
            .registry
            .get(&block.kind)
            .ok_or_else(|| Refusal::new("This block kind is unavailable."))?;
        let port = entry
            .kind
            .ports
            .iter()
            .find(|port| port.name == endpoint.port)
            .ok_or_else(|| Refusal::new("This port does not exist."))?;
        Ok(ResolvedPort {
            block,
            provider: entry.provider.as_ref(),
            port,
        })
    }

    fn validate_connection(
        &self,
        start: &Endpoint,
        end: &Endpoint,
        except: Option<ConnectionId>,
    ) -> Result<(ResolvedPort<'_>, ResolvedPort<'_>), Refusal> {
        self.action(start.block, Action::Look)?;
        self.action(end.block, Action::Look)?;
        let from = self.port(start)?;
        let to = self.port(end)?;
        matching(from.port, to.port)?;
        if start.block == end.block
            && !from
                .block
                .call(|| from.provider.connects_to_itself(from.port))?
        {
            return Err(Refusal::new("This line needs two different blocks."));
        }
        self.connection_rule(start, &from, to.port, Action::ConnectFrom, except)?;
        self.connection_rule(end, &to, from.port, Action::ConnectTo, except)?;
        self.vacant(start, end, except)?;
        Ok((from, to))
    }

    fn vacant(
        &self,
        start: &Endpoint,
        end: &Endpoint,
        except: Option<ConnectionId>,
    ) -> Result<(), Refusal> {
        if self.connections.iter().any(|(id, connection)| {
            Some(*id) != except
                && !matches!(connection.state, ConnectionState::Failed(_))
                && connection.joins(start, end)
        }) {
            return Err(Refusal::new("These ports are already connected."));
        }
        Ok(())
    }

    fn connection_rule(
        &self,
        endpoint: &Endpoint,
        local: &ResolvedPort<'_>,
        peer: &Port,
        action: Action,
        except: Option<ConnectionId>,
    ) -> Result<(), Refusal> {
        let answer = local.block.call(|| {
            local
                .provider
                .connection(endpoint.block, local.port, peer.kind)
        })?;
        answer.unwrap_or_else(|| Err(Refusal::new("These two cannot be connected.")))?;
        self.action(endpoint.block, action)?;
        self.room(endpoint, local.port, except)
    }

    /// Whether the port can take one more line.
    fn room(
        &self,
        endpoint: &Endpoint,
        port: &Port,
        except: Option<ConnectionId>,
    ) -> Result<(), Refusal> {
        if let Some(capacity) = port.capacity {
            let count = self
                .connections
                .iter()
                .filter(|(id, connection)| {
                    Some(**id) != except
                        && !matches!(connection.state, ConnectionState::Failed(_))
                        && (&connection.start == endpoint || &connection.end == endpoint)
                })
                .take(capacity.get())
                .count();
            if count == capacity.get() {
                return Err(Refusal::new("This port has reached its connection limit."));
            }
        }
        Ok(())
    }

    fn submit(&self, id: ConnectionId, connection: &Connection) -> Result<(), Refusal> {
        let (from, to) = self.validate_connection(&connection.start, &connection.end, Some(id))?;
        from.block.call(|| {
            from.provider.submit_connection(ConnectionRequest {
                id: SubmissionId(id),
                block: connection.start.block,
                port: from.port,
                peer_type: to.port.kind,
            })
        })?
    }
}

fn matching(from: &Port, to: &Port) -> Result<(), Refusal> {
    if from.direction == to.direction || from.kind != to.kind {
        return Err(Refusal::new(
            "These ports have incompatible directions or types.",
        ));
    }
    Ok(())
}
