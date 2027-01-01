//! The canvas on screen. It owns the graph, the camera and what the person is
//! doing; `input` turns the pointer and keys into calls of this.

use std::{
    collections::{BTreeSet, HashMap},
    time::Duration,
};
use web_time::Instant;

use gpui_kit::{
    App, Bounds, BoxShadow, Context, CursorStyle, Div, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, MouseMoveEvent, ParentElement as _, Pixels,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window, base::A11yDisabledExt as _, canvas as drawing, div, point,
    prelude::FluentBuilder as _, px, rgb, size,
};

use super::{
    Action, BlockId, BlockPosition, Canvas, Command, ConnectionId, ConnectionState, Endpoint,
    GroupId, Refusal, RemovalDraftId, RemovalState, Side, Undone,
    geometry::{Camera, End, Guide, Place, Rect, Route, snap, step_up},
    map::Map,
    menu::Subject,
    paint,
    scene::{Item, Node, Scene, Tip, count},
    search::Search,
};
use crate::{
    kit::{self, menu::Menu},
    model::palette::{Appearance, Palette},
};

/// How close on screen counts as being in line with another block.
const SNAP_REACH: f32 = 6.;
const PORT_REACH: f32 = 11.;
const GLIDE: Duration = Duration::from_millis(180);
const PULSE: Duration = Duration::from_millis(1600);

/// What the person did, for the part of the application that shows a canvas.
#[derive(Clone, Debug, PartialEq)]
pub enum CanvasEvent {
    /// The block may be opened, and was asked to.
    Open(BlockId),
    /// A block clicked without moving the pointer or extending the selection.
    Clicked(BlockId),
    /// The selection changed.
    Selected,
    /// These blocks have a new place, also after an undo.
    Moved(Vec<BlockId>),
    /// The person moved these blocks and the host settles and announces their places.
    Placed(Vec<BlockId>),
    /// A line was drawn, or one that was removed is proposed again. It is a
    /// draft until it is submitted.
    Drafted(ConnectionId),
    /// Removing a line was proposed. It is a draft until it is submitted.
    Removing(RemovalDraftId),
    /// A draft of a line, or of the removal of one, was taken back.
    Withdrawn,
    /// A group was collapsed, or its blocks are shown again.
    Folded { group: GroupId, collapsed: bool },
    /// The block may be changed, and was asked to.
    Change(BlockId),
    /// The block may be removed, and was asked to. It stays until it is
    /// forgotten.
    Remove(BlockId),
    /// An entry that its provider added to the menu of this block.
    BlockCommand { name: &'static str, block: BlockId },
    /// An entry of [`CanvasView::set_commands`], chosen for this place.
    Command {
        name: &'static str,
        at: BlockPosition,
    },
}

/// Draws a [`Canvas`] and lets a person work with it.
pub struct CanvasView {
    pub(super) canvas: Canvas,
    pub(super) scene: Scene,
    pub(super) camera: Camera,
    /// None follows the window.
    appearance: Option<Appearance>,
    pub(super) selection: BTreeSet<Item>,
    pub(super) selected_part: Option<BlockId>,
    /// The block the arrow keys go on from. It may be out of the selection.
    pub(super) current: Option<Item>,
    pub(super) selected_line: Option<ConnectionId>,
    pub(super) hovered: Option<Item>,
    pub(super) hovered_line: Option<ConnectionId>,
    pub(super) hovered_port: Option<Tip>,
    /// Why no line may start at the port under the pointer.
    pub(super) port_refusal: Option<Refusal>,
    pub(super) gesture: Gesture,
    pub(super) focused: bool,
    /// How far the marks on busy lines are, from 0 to 1.
    pub(super) pulse: f32,
    pub(super) bounds: Bounds<Pixels>,
    /// Why the last action did not happen. It stays until the next one.
    pub(super) notice: Option<Refusal>,
    pub(super) focus: FocusHandle,
    pub(super) spoken: SharedString,
    pub(super) menu: Option<(Subject, Menu)>,
    pub(super) search: Option<Search>,
    /// To be in sight from the next frame on.
    revealing: Option<BlockId>,
    /// What the menu of an empty spot has for the application.
    pub(super) commands: Vec<Command>,
    pub(crate) report_clicks: bool,
    /// The host reflows blocks vertically to resolve overlaps.
    pub(crate) reflows_vertical_overlaps: bool,

    placed: bool,
    start_inset: Option<Place>,
    controls: Option<(Bounds<Pixels>, Bounds<Pixels>)>,
    framing: Framing,
    glide: Option<(Camera, Camera, Instant)>,
    started: Instant,
    _appearance: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Framing {
    First,
    All,
    Moved,
}

/// What the pointer or the keyboard is in the middle of.
pub(super) enum Gesture {
    Idle,
    Pan {
        last: Place,
        moved: bool,
    },
    /// Looking around on the map, which stays as it was meanwhile.
    Map {
        map: Map,
        /// From the pointer to the middle of what shows, on the canvas.
        grip: Place,
    },
    /// The button is down on a block and has not moved yet.
    Press {
        block: Item,
        at: Place,
        only: bool,
    },
    Drag(Drag),
    Band {
        from: Place,
        to: Place,
        kept: BTreeSet<Item>,
    },
    Connect(Connect),
    /// A drag that is not allowed, until the button is up.
    Refused {
        refusal: Refusal,
        at: Place,
    },
}

/// Moving the selected blocks.
pub(super) struct Drag {
    /// Where the pointer took hold, on the canvas.
    pub start: Place,
    /// The block it took hold of, which is the one that settles.
    pub block: Item,
    pub by: Place,
    pub guides: Vec<Guide>,
}

/// Drawing a line.
pub(super) struct Connect {
    pub from: Tip,
    /// The pointer on the canvas. None when only keys are used.
    pub pointer: Option<Place>,
    pub target: Option<Tip>,
    /// Where the button went down in the viewport, while it is down.
    pub pressed: Option<Place>,
    /// Where the pointer rests in the viewport while keys choose. It takes
    /// over again once it really moves.
    pub rest: Option<Place>,
    start: Endpoint,
    /// Asked once for each port that shows, until an answer may have changed.
    answers: HashMap<Tip, Result<(), Refusal>>,
}

impl Connect {
    pub(super) fn fits(&self, tip: Tip) -> bool {
        matches!(self.answers.get(&tip), Some(Ok(())))
    }

    fn refusal(&self) -> Option<&Refusal> {
        self.answers.get(&self.target?)?.as_ref().err()
    }

    /// The line as it would be now.
    pub(super) fn route(&self, scene: &Scene) -> Option<Route> {
        let still = |_| Place::default();
        let start = scene.end(self.from, still);
        let target = self
            .target
            .filter(|&tip| self.pointer.is_none() || self.fits(tip));
        if let Some(target) = target {
            return Some(scene.route_around(self.from, target, 0., still));
        }
        let at = self.pointer?;
        let end = End {
            at,
            side: match start.side {
                Side::Left => Side::Right,
                Side::Right => Side::Left,
                Side::Top => Side::Bottom,
                Side::Bottom => Side::Top,
            },
            block: Rect::between(at, at),
        };
        Some(Route::new(start, end, 0.))
    }
}

impl EventEmitter<CanvasEvent> for CanvasView {}

impl Focusable for CanvasView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl CanvasView {
    pub fn new(canvas: Canvas, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let appearance = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        Self {
            scene: Scene::new(&canvas, Scene::default()),
            canvas,
            camera: Camera::default(),
            appearance: None,
            selection: BTreeSet::new(),
            selected_part: None,
            current: None,
            selected_line: None,
            hovered: None,
            hovered_line: None,
            hovered_port: None,
            port_refusal: None,
            gesture: Gesture::Idle,
            focused: false,
            pulse: 0.5,
            bounds: Bounds::default(),
            notice: None,
            focus: cx.focus_handle().tab_stop(true),
            spoken: SharedString::default(),
            menu: None,
            search: None,
            revealing: None,
            commands: Vec::new(),
            report_clicks: false,
            reflows_vertical_overlaps: false,

            placed: false,
            start_inset: None,
            controls: None,
            framing: Framing::First,
            glide: None,
            started: cx.background_executor().now(),
            _appearance: appearance,
        }
    }

    pub fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    /// Changes the graph and shows the result.
    pub fn update<R>(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Canvas) -> R,
    ) -> R {
        let result = change(&mut self.canvas);
        self.refresh(cx);
        result
    }

    /// Asks every provider again. Call this when a block looks different or
    /// an answer changed. It takes effect at once, also halfway a gesture.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        // Also a line within a collapsed group, which has no other sign.
        let lines = self.scene.lines.iter().map(|line| (line.id, line.removal));
        let mut lines = lines.chain(self.scene.inner.iter().copied());
        let failed = lines.find_map(|(id, removal)| {
            let removal = removal.and_then(|id| self.canvas.removal_state(id));
            match (self.canvas.connection_state(id), removal) {
                (Some(ConnectionState::Failed(refusal)), _)
                | (_, Some(RemovalState::Failed(refusal))) => Some(refusal.clone()),
                _ => None,
            }
        });
        let chosen = match &self.gesture {
            Gesture::Connect(connect) if connect.pointer.is_none() => {
                connect.target.map(|tip| self.scene.endpoint(tip))
            }
            _ => None,
        };
        let hovered_port = self.hovered_port.map(|tip| self.scene.endpoint(tip));
        let kept = self.selected_part.or_else(|| match self.only_selected() {
            Some(Item::Block(block)) => Some(block),
            _ => None,
        });
        let held = match (&self.gesture, self.reflows_vertical_overlaps) {
            (Gesture::Drag(drag), true) => self.scene.node(drag.block).map(|node| node.area),
            _ => None,
        };
        let nodes = self.scene.nodes.iter();
        let before: Vec<_> = nodes.map(|node| (node.id, node.blocks.clone())).collect();
        self.scene = Scene::new(&self.canvas, std::mem::take(&mut self.scene));
        if let (Some(before), Gesture::Drag(drag)) = (held, &mut self.gesture) {
            if let Some(after) = self.scene.node(drag.block).map(|node| node.area) {
                let shift = point(after.x - before.x, after.y - before.y);
                if shift != Place::default() {
                    drag.start += shift;
                    drag.by -= shift;
                    drag.guides.clear();
                }
            }
        }
        if let Some(search) = &mut self.search {
            search.stale = true;
        }
        let shown = |id: Item| self.scene.node(id).is_some();
        let all_shown = before.iter().all(|(id, blocks)| {
            let mut blocks = blocks.iter();
            shown(*id) && blocks.all(|&block| self.scene.node_for(block).is_some())
        });
        if !all_shown {
            // The last words may be about a block that is hidden now, also
            // about one in a group that is still there.
            self.spoken = SharedString::default();
        }
        self.selection.retain(|&id| shown(id));
        if let Some((block, id)) =
            kept.and_then(|block| Some((block, self.scene.node_for(block)?.id)))
        {
            let parent = self.canvas.parent(block);
            if self.selected_part.is_some() || parent.is_some() {
                self.current = Some(id);
                self.selection = [id].into();
            }
            self.selected_part = parent.map(|_| block);
        } else {
            self.selected_part = None;
        }
        self.current = self.current.filter(|&id| shown(id));
        match &mut self.gesture {
            Gesture::Band { kept, .. } => kept.retain(|&id| shown(id)),
            Gesture::Press { block, .. } if !shown(*block) => self.gesture = Gesture::Idle,
            _ => {}
        }
        if let Some(refusal) = failed {
            self.refuse(refusal);
        }
        self.selected_line = self.selected_line.filter(|&id| {
            self.scene.lines.iter().any(|line| line.id == id)
                || self.selected_part.is_some() && self.scene.inner.iter().any(|line| line.0 == id)
        });
        // The pointer may rest on a block while its data changes.
        self.hovered = self.hovered.filter(|&id| self.scene.node(id).is_some());
        self.hovered_line = self
            .hovered_line
            .filter(|&id| self.scene.lines.iter().any(|line| line.id == id));
        self.hovered_port = hovered_port.and_then(|port| self.scene.tip(&port));
        self.port_refusal = self.hovered_port.and_then(|tip| self.refusal_from(tip));

        let stopped = match &self.gesture {
            Gesture::Connect(connect) => match self.scene.tip(&connect.start) {
                None => Some(Refusal::new("This block is no longer shown.")),
                Some(tip) => {
                    let dot = self.scene.dot(tip);
                    self.canvas.may_start(dot.block, &dot.port).err()
                }
            },
            Gesture::Drag(drag) if self.scene.node(drag.block).is_none() => {
                Some(Refusal::new("This block is no longer shown."))
            }
            Gesture::Drag(_) => self.may_move().err(),
            _ => None,
        };
        if let Some(refusal) = stopped {
            self.gesture = Gesture::Idle;
            self.refuse(refusal);
        }
        if let Gesture::Connect(connect) = &mut self.gesture {
            connect.answers.clear();
            connect.from = self.scene.tip(&connect.start).expect("checked above");
            // The scene is new, so a port is looked up again by its name.
            let chosen = chosen.and_then(|end| self.scene.tip(&end));
            self.aim(chosen);
        }
        cx.notify();
    }

    /// Where a block is drawn in the window, to put something beside it. In a
    /// collapsed group it is where the group is.
    pub fn block_bounds(&self, id: BlockId) -> Option<Bounds<Pixels>> {
        let node = self.scene.node_for(id)?;
        let area = node.area.moved(self.moved(node.id));
        let origin = self.camera.to_view(point(area.x, area.y));
        let long = |length: f32| px(length * self.camera.magnification());
        Some(Bounds {
            origin: self.bounds.origin + point(px(origin.x), px(origin.y)),
            size: size(long(area.width), long(area.height)),
        })
    }

    /// The selected blocks, without those in a collapsed group.
    pub fn selection(&self) -> impl Iterator<Item = BlockId> + '_ {
        self.selection
            .iter()
            .filter_map(|item| match (self.selected_part, item) {
                (Some(part), _) if self.selection.len() == 1 => Some(part),
                (_, Item::Block(id)) => Some(*id),
                _ => None,
            })
    }

    /// Selects one block and shows it, or selects none. For a block in a
    /// collapsed group that is the group.
    pub fn select(&mut self, block: Option<BlockId>, cx: &mut Context<Self>) {
        let node = block.and_then(|id| self.scene.node_for(id));
        let part = block.filter(|&id| self.canvas.parent(id).is_some() && node.is_some());
        self.select_item(node.map(|node| node.id), cx);
        self.selected_part = part;
    }

    pub(super) fn select_item(&mut self, item: Option<Item>, cx: &mut Context<Self>) {
        self.selected_part = None;
        self.current = item;
        self.selection = self.current.into_iter().collect();
        self.selected_line = None;
        // The item with the mark is read by itself.
        self.say("");
        if let Some(node) = self.current.and_then(|id| self.scene.node(id)) {
            let area = node.area;
            self.reveal_area(area, cx);
        }
        cx.emit(CanvasEvent::Selected);
        cx.notify();
    }

    /// Adds a block to the selection or takes it out, and shows it.
    pub(super) fn choose(&mut self, block: Item, chosen: bool, cx: &mut Context<Self>) {
        self.selected_part = None;
        let Some(node) = self.scene.node(block) else {
            return;
        };
        let area = node.area;
        if chosen {
            self.selection.insert(block);
        } else {
            self.selection.remove(&block);
        }
        self.current = Some(block);
        self.selected_line = None;
        let selected = count(self.selected_blocks().count());
        self.say(format!("{selected} selected."));
        self.reveal_area(area, cx);
        cx.emit(CanvasEvent::Selected);
        cx.notify();
    }

    /// The window's own appearance is used until this is called.
    pub fn set_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        self.appearance = Some(appearance);
        cx.notify();
    }

    pub(super) fn appearance(&self, cx: &App) -> Appearance {
        self.appearance.unwrap_or_else(|| kit::theme::shown(cx))
    }

    /// Shows the whole graph, no larger than 100%.
    pub fn fit(&mut self, cx: &mut Context<Self>) {
        self.framing = Framing::All;
        if let Some(area) = self.scene.area() {
            self.glide_to(self.fitted(area), cx);
        }
    }

    pub(super) fn fitted(&self, area: Rect) -> Camera {
        let viewport = self.viewport();
        if self.start_inset.is_some() {
            let free = self.free_area(viewport, None);
            let mut camera = self.camera.fitting(area, free);
            let roomy = viewport.x >= kit::measure::CANVAS_ROOMY_WIDTH
                && viewport.y >= kit::measure::CANVAS_ROOMY_HEIGHT;
            if self.framing == Framing::First && !roomy {
                camera.zoom = camera.zoom.max(Self::FIRST_ZOOM);
                self.align_first(area, &mut camera, free);
                if let Some(map) = self.corner_map(camera) {
                    let free = self.free_area(viewport, Some(map.place));
                    camera = camera.fitting(area, free);
                    camera.zoom = camera.zoom.max(Self::FIRST_ZOOM);
                    self.align_first(area, &mut camera, free);
                }
            }
            camera
        } else {
            self.camera
                .fitting(area.grown(48.), Rect::between(Place::default(), viewport))
        }
    }

    const FIRST_ZOOM: f32 = 0.55;

    fn align_first(&self, area: Rect, camera: &mut Camera, free: Rect) {
        let scale = camera.magnification();
        camera.origin = point(area.x - free.x / scale, area.y - free.y / scale);
    }

    fn free_area(&self, viewport: Place, overview: Option<Rect>) -> Rect {
        let scale = self.camera.text_scale;
        let inset = self.start_inset.unwrap_or_default();
        let gap = crate::kit::measure::CANVAS_GRID * scale;
        let mut left = inset.x * scale;
        let mut top = inset.y * scale;
        let bottom = overview.map_or(viewport.y, |map| map.y) - gap;
        if let Some((headers, tools)) = self.controls {
            let from = self.bounds.origin;
            left = left.max(f32::from(tools.bottom_right().x - from.x) + gap);
            top = top.max(f32::from(headers.bottom_right().y - from.y) + gap / 2.);
        }
        let left = left.min((viewport.x - gap - 1.).max(0.));
        let top = top.min((bottom - 1.).max(0.));
        Rect {
            x: left,
            y: top,
            width: (viewport.x - left - gap).max(1.),
            height: (bottom - top).max(1.),
        }
    }

    pub(super) fn viewport(&self) -> Place {
        point(
            f32::from(self.bounds.size.width).max(1.),
            f32::from(self.bounds.size.height).max(1.),
        )
    }

    /// Moves the canvas as far as needed to have a block in sight, and not at
    /// all if it is. For a block in a collapsed group that is the group. The
    /// next frame decides, so something that takes room beside the canvas can
    /// open in the same update.
    pub fn reveal(&mut self, block: BlockId, cx: &mut Context<Self>) {
        self.revealing = Some(block);
        cx.notify();
    }

    pub(super) fn reveal_area(&mut self, area: Rect, cx: &mut Context<Self>) {
        let aimed = self.aimed();
        let map = |camera| {
            self.corner_map(camera)
                .filter(|_| !matches!(self.gesture, Gesture::Connect(_)))
        };
        let camera = if self.start_inset.is_some() {
            let free = self.free_area(self.viewport(), map(aimed).map(|map| map.place));
            let shown = aimed.project(area);
            if shown.width > free.width || shown.height > free.height {
                aimed.fitting(area, free)
            } else {
                aimed.revealing_with_margin(area, free, 0.)
            }
        } else {
            let camera = aimed.revealing(area, self.viewport());
            map(camera).map_or(camera, |map| map.uncover(area, camera))
        };
        if self.start_inset.is_some() && camera != aimed {
            self.moved_camera();
        }
        self.glide_to(camera, cx);
    }

    pub(crate) fn set_controls(
        &mut self,
        top: Bounds<Pixels>,
        tools: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let controls = Some((top, tools));
        if self.controls == controls {
            return;
        }
        let visible = self.selected_in_sight(self.viewport());
        self.controls = controls;
        if let Some(area) = visible {
            self.reveal_area(area, cx);
        } else if self.selection.is_empty()
            && self.framing != Framing::Moved
            && matches!(self.gesture, Gesture::Idle | Gesture::Press { .. })
        {
            self.frame_now(cx);
        }
    }

    fn frame_now(&mut self, cx: &mut Context<Self>) {
        if let Some(area) = self.scene.area() {
            self.camera = self.fitted(area);
            self.glide = None;
            cx.notify();
        }
    }

    /// The camera at the end of the glide, if there is one.
    pub(super) fn aimed(&self) -> Camera {
        self.glide.map_or(self.camera, |(_, to, _)| to)
    }

    /// The map in its corner, while there is something to see on it.
    pub(super) fn map(&self) -> Option<Map> {
        match self.gesture {
            Gesture::Map { map, .. } => Some(map),
            // A line can end on what would be below it.
            Gesture::Connect(_) => None,
            _ => {
                let map = self.corner_map(self.camera)?;
                // Never over the one block that the person works with.
                let selected = self.only_selected().and_then(|id| self.scene.node(id));
                match selected {
                    Some(node) => {
                        let area = node.area.moved(self.moved(node.id));
                        if self.start_inset.is_some() {
                            Some(map)
                        } else {
                            map.beside(self.camera.project(area))
                        }
                    }
                    None => Some(map),
                }
            }
        }
    }

    /// The map in the lower right corner, whatever is below it there.
    fn corner_map(&self, camera: Camera) -> Option<Map> {
        let viewport = self.viewport();
        Map::new(
            self.scene.area()?,
            camera.shown(viewport),
            viewport,
            self.start_inset.map(|_| camera.text_scale),
        )
    }

    /// The map, if it is at this place in the viewport.
    pub(super) fn map_at(&self, at: Place) -> Option<Map> {
        self.map().filter(|map| map.place.contains(at))
    }

    /// Shows the part of the canvas that the pointer is at on the map.
    pub(super) fn look_from_map(&mut self, at: Place, cx: &mut Context<Self>) {
        if let Gesture::Map { map, grip } = &self.gesture {
            let place = map.to_canvas(at);
            let middle = point(place.x + grip.x, place.y + grip.y);
            self.look(self.camera.centered(middle, self.viewport()), cx);
        }
    }

    /// Something beside the canvas may have opened for the selected block and
    /// left less room. That block stays in sight if it was.
    fn keep_in_sight(&mut self, before: Place, window: &Window, cx: &mut Context<Self>) {
        let now = self.viewport();
        if now.x < before.x || now.y < before.y {
            if let Some(area) = self.selected_in_sight(before) {
                self.reveal_now(area, window, cx);
            }
        }
    }

    fn selected_in_sight(&self, before: Place) -> Option<Rect> {
        if !matches!(self.gesture, Gesture::Idle | Gesture::Press { .. }) {
            return None;
        }
        let area = self.scene.node(self.only_selected()?)?.area;
        area.meets(&self.aimed().shown(before)).then_some(area)
    }

    /// Reveals an area while a frame is being made.
    fn reveal_now(&mut self, area: Rect, window: &Window, cx: &mut Context<Self>) {
        self.reveal_area(area, cx);
        if self.glide.is_some() {
            window.request_animation_frame();
        }
    }

    pub(super) fn glide_to(&mut self, camera: Camera, cx: &mut Context<Self>) {
        // Before the first frame there is no place to look from.
        if !self.placed {
            return;
        }
        if cx.reduce_motion() {
            self.camera = camera;
            self.glide = None;
        } else if camera != self.camera {
            self.glide = Some((self.camera, camera, cx.background_executor().now()));
        }
        cx.notify();
    }

    /// The pointer takes the camera over from a glide.
    pub(super) fn look(&mut self, camera: Camera, cx: &mut Context<Self>) {
        self.moved_camera();
        self.glide = None;
        self.camera = camera;
        cx.notify();
    }

    pub(super) fn moved_camera(&mut self) {
        self.framing = Framing::Moved;
    }

    pub(super) fn refuse(&mut self, refusal: Refusal) {
        self.spoken = words(&refusal).into();
        self.notice = Some(refusal);
    }

    pub(super) fn say(&mut self, text: impl Into<SharedString>) {
        self.spoken = text.into();
    }

    /// Whether every selected block may move.
    pub(super) fn may_move(&self) -> Result<(), Refusal> {
        self.selected_blocks()
            .try_for_each(|id| self.canvas.action(id, Action::Move))
    }

    /// Every block that is selected, also as a part of a group.
    pub(super) fn selected_blocks(&self) -> impl Iterator<Item = BlockId> + '_ {
        let nodes = self.selection.iter().filter_map(|&id| self.scene.node(id));
        nodes.flat_map(|node| node.blocks.iter().copied())
    }

    /// Collapses a group or shows its blocks again, and selects the result.
    pub(super) fn fold(&mut self, group: GroupId, collapsed: bool, cx: &mut Context<Self>) {
        if let Err(refusal) = self.update(cx, |canvas| canvas.set_group_collapsed(group, collapsed))
        {
            self.refuse(refusal);
            return;
        }
        let blocks: Vec<_> = self.canvas.group_members(group).collect();
        let nodes = blocks.iter().filter_map(|&id| self.scene.node_for(id));
        self.selection = nodes.clone().map(|node| node.id).collect();
        self.current = self.selection.first().copied();
        self.selected_line = None;
        let area = nodes
            .map(|node| node.area)
            .reduce(|all, area| all.joined(&area));
        let label = self
            .canvas
            .groups()
            .find_map(|(id, label, _)| (id == group).then_some(label))
            .unwrap_or_default();
        let done = if collapsed { "collapsed" } else { "expanded" };
        self.say(format!("{label} {done}, {}.", count(blocks.len())));
        if let Some(area) = area {
            self.reveal_area(area, cx);
        }
        cx.emit(CanvasEvent::Folded { group, collapsed });
        cx.emit(CanvasEvent::Selected);
        cx.notify();
    }

    /// Collapses the group of the current block, or expands this group.
    pub(super) fn fold_with_keys(&mut self, cx: &mut Context<Self>) {
        match self.current.or_else(|| self.only_selected()) {
            Some(Item::Group(group)) => self.fold(group, false, cx),
            Some(Item::Block(block)) => match self.canvas.group_of(block) {
                Some(group) => self.fold(group, true, cx),
                None => self.refuse(Refusal::new("This block is not in a group.")),
            },
            None => self.refuse(Refusal::new("Select a block of a group first.")),
        }
    }

    /// Follows the pointer with the selected blocks.
    pub(super) fn drag(&mut self, to: Place, freely: bool) {
        let shown = self.camera.shown(self.viewport());
        let reach = SNAP_REACH / self.camera.magnification();
        let Gesture::Drag(drag) = &mut self.gesture else {
            return;
        };
        drag.by = point(to.x - drag.start.x, to.y - drag.start.y);
        drag.guides.clear();
        let Some(node) = self.scene.node(drag.block).filter(|_| !freely) else {
            return;
        };
        let others = self
            .scene
            .nodes
            .iter()
            .filter(|other| !self.selection.contains(&other.id) && other.area.meets(&shown))
            .map(|other| other.area);
        let (shift, guides) = snap(node.area.moved(drag.by), others, reach);
        drag.by = point(drag.by.x + shift.x, drag.by.y + shift.y);
        drag.guides = guides;
    }

    /// Gives the selected blocks a new place, as one step to undo. Returns
    /// whether they moved.
    pub(super) fn move_selection(
        &mut self,
        by: Place,
        keyboard: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let moves: Vec<_> = self
            .selected_blocks()
            .filter_map(|id| {
                let from = self.canvas.block_position(id)?;
                let dy = if keyboard && self.reflows_vertical_overlaps && by.y < 0. {
                    self.step_up(id, by.y)
                } else {
                    by.y
                };
                let position = BlockPosition {
                    x: from.x + by.x,
                    y: from.y + dy,
                };
                Some((id, position))
            })
            .collect();
        if by == Place::default() || moves.is_empty() {
            return false;
        }
        match self.update(cx, |canvas| canvas.move_blocks(&moves)) {
            Ok(()) => {
                let blocks = moves.into_iter().map(|(id, _)| id).collect();
                let event = if self.reflows_vertical_overlaps {
                    CanvasEvent::Placed(blocks)
                } else {
                    CanvasEvent::Moved(blocks)
                };
                cx.emit(event);
                true
            }
            Err(refusal) => {
                self.refuse(refusal);
                false
            }
        }
    }

    fn step_up(&self, id: BlockId, by: f32) -> f32 {
        let Some(node) = self.scene.node(Item::Block(id)) else {
            return by;
        };
        let obstacles = self
            .scene
            .nodes
            .iter()
            .filter(|other| !self.selection.contains(&other.id))
            .map(|other| other.area);
        step_up(node.area, by, obstacles)
    }

    /// Where the keys moved the selection to. The keys can have led to a
    /// block that is not in it, and that one did not move.
    pub(super) fn say_where(&mut self) {
        let moved = self.current.filter(|id| self.selection.contains(id));
        let moved = moved.or_else(|| self.selection.first().copied());
        let Some(area) = moved
            .and_then(|id| self.scene.node(id))
            .map(|node| node.area)
        else {
            return;
        };
        self.say(format!("Moved to {} across, {} down.", area.x, area.y));
    }

    /// Announces the places from the layout that settled the move.
    pub(crate) fn say_placed(&mut self, blocks: &[BlockId], cx: &mut Context<Self>) {
        let mut nodes = blocks.iter().filter_map(|&id| self.scene.node_for(id));
        let words = if blocks.len() == 1 {
            let Some(node) = nodes.next() else {
                return;
            };
            format!("Moved to {} across, {} down.", node.area.x, node.area.y)
        } else {
            nodes
                .map(|node| {
                    format!(
                        "{} moved to {} across, {} down.",
                        node.visual.label, node.area.x, node.area.y
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        self.say(words);
        cx.notify();
    }

    pub(crate) fn undo(&mut self, cx: &mut Context<Self>) {
        match self.update(cx, Canvas::undo) {
            Ok(Undone::Nothing) => {}
            Ok(Undone::Moved(blocks)) => {
                self.say(format!("{} moved back.", count(blocks.len())));
                cx.emit(CanvasEvent::Moved(blocks));
            }
            Ok(Undone::Withdrawn) => {
                self.say("Draft taken back.");
                cx.emit(CanvasEvent::Withdrawn);
            }
            Ok(Undone::Removing(id)) => {
                self.say("Removing this line is a draft now.");
                cx.emit(CanvasEvent::Removing(id));
            }
            Ok(Undone::Drafted(id)) => {
                self.say("This line is a draft again.");
                cx.emit(CanvasEvent::Drafted(id));
            }
            Err(refusal) => self.refuse(refusal),
        }
    }

    /// Why no line can start at any port of this, if its provider says why.
    pub(super) fn refusal_to_start(&self, node: &Node) -> Option<Refusal> {
        node.dots.iter().find_map(|dot| {
            let block = self.canvas.offered(dot.block, Action::ConnectFrom)?;
            let port = || self.canvas.starts_at(dot.block, &dot.port)?.err();
            block.err().or_else(port)
        })
    }

    /// Why no line may start at this port.
    pub(super) fn refusal_from(&self, port: Tip) -> Option<Refusal> {
        let dot = self.scene.dot(port);
        // A port with no start action may still be the end of a line.
        if !dot.starts {
            return None;
        }
        self.canvas.may_start(dot.block, &dot.port).err()
    }

    /// Starts a line at a port, or says why not.
    pub(super) fn connect(&mut self, from: Tip, pointer: Option<Place>, cx: &mut Context<Self>) {
        let start = self.scene.endpoint(from);
        cx.notify();
        let port = &self.scene.dot(from).port;
        if let Err(refusal) = self.canvas.may_start(start.block, port) {
            match pointer {
                Some(at) => self.gesture = Gesture::Refused { refusal, at },
                None => self.refuse(refusal),
            }
            return;
        }
        self.gesture = Gesture::Connect(Connect {
            from,
            pointer: pointer.map(|at| self.camera.to_canvas(at)),
            target: None,
            pressed: pointer,
            rest: None,
            start,
            answers: HashMap::new(),
        });
        self.ask();
    }

    /// Asks each port that shows whether the line may end there.
    pub(super) fn ask(&mut self) {
        let shown = self.camera.shown(self.viewport()).grown(16.);
        self.ask_where(|node| node.area.meets(&shown));
    }

    pub(super) fn ask_where(&mut self, wanted: impl Fn(&Node) -> bool) {
        let Gesture::Connect(connect) = &mut self.gesture else {
            return;
        };
        for (index, node) in self.scene.nodes.iter().enumerate() {
            if !wanted(node) {
                continue;
            }
            for dot in 0..node.dots.len() {
                let tip = Tip { node: index, dot };
                if tip != connect.from {
                    connect.answers.entry(tip).or_insert_with(|| {
                        self.canvas
                            .check_connection(&connect.start, &self.scene.endpoint(tip))
                    });
                }
            }
        }
    }

    /// Chooses what a line would connect to: this port, or what is under the
    /// pointer.
    pub(super) fn aim(&mut self, chosen: Option<Tip>) {
        self.ask();
        let Gesture::Connect(connect) = &self.gesture else {
            return;
        };
        let target = chosen.or_else(|| {
            let at = connect.pointer?;
            let from = connect.from;
            let near = |reach: f32, wanted: &dyn Fn(Tip) -> bool| {
                self.port_near(self.camera.to_view(at), reach, |tip| {
                    tip != from && wanted(tip)
                })
            };
            // A port that fits draws the line to it from further away.
            let near = near(8., &|_| true)
                .or_else(|| near(24., &|tip| connect.fits(tip)))
                .or_else(|| near(16., &|_| true));
            near.or_else(|| {
                // Anywhere on a block means the port of it that fits best.
                let node = self.block_at(at).filter(|&node| node != from.node)?;
                let port = self.scene.dot(from).port;
                let tips = || (0..self.scene.nodes[node].dots.len()).map(|dot| Tip { node, dot });
                tips()
                    .find(|&tip| connect.fits(tip))
                    .or_else(|| {
                        tips().find(|&tip| {
                            let other = self.scene.dot(tip).port;
                            other.kind == port.kind && other.direction != port.direction
                        })
                    })
                    .or_else(|| tips().next())
            })
        });
        if let Gesture::Connect(connect) = &mut self.gesture {
            connect.target = target;
        }
    }

    /// Ends drawing a line, on the port it is over if that fits.
    pub(super) fn finish_line(&mut self, cx: &mut Context<Self>) {
        let Gesture::Connect(connect) = std::mem::replace(&mut self.gesture, Gesture::Idle) else {
            return;
        };
        cx.notify();
        let Some(target) = connect.target else {
            return;
        };
        let end = self.scene.endpoint(target);
        // Both blocks are asked again here: the answers may have changed.
        match self.update(cx, |canvas| canvas.draft_connection(connect.start, end)) {
            Ok(id) => {
                self.say("Line drawn as a draft.");
                cx.emit(CanvasEvent::Drafted(id));
            }
            // A pointer has just seen the reason.
            Err(refusal) if connect.pointer.is_none() => self.refuse(refusal),
            Err(_) => {}
        }
    }

    /// Whether this may be done with a block that may be seen.
    pub(super) fn asked(&self, id: BlockId, action: Action) -> Result<(), Refusal> {
        [Action::Look, action]
            .into_iter()
            .try_for_each(|action| self.canvas.action(id, action))
    }

    /// Opens a block, or shows the blocks of a group.
    pub(super) fn open(&mut self, id: Item, cx: &mut Context<Self>) {
        let id = match (self.selected_part, id) {
            (Some(part), _) if self.current == Some(id) => part,
            (_, Item::Block(id)) => id,
            (_, Item::Group(group)) => return self.fold(group, false, cx),
        };
        match self.asked(id, Action::Open) {
            Ok(()) => cx.emit(CanvasEvent::Open(id)),
            Err(refusal) => self.refuse(refusal),
        }
        cx.notify();
    }

    /// The port to start a line from at a place in the viewport. From far
    /// away there is none, because a block is too small to be pressed beside it.
    pub(super) fn port_at(&self, at: Place) -> Option<Tip> {
        (self.camera.zoom >= paint::NAMELESS)
            .then(|| {
                let canvas_at = self.camera.to_canvas(at);
                self.port_near(at, PORT_REACH, |tip| {
                    let dot = self.scene.dot(tip);
                    (dot.starts || dot.connected)
                        && self.scene.nodes[tip.node]
                            .part_at(canvas_at, self.camera.zoom)
                            .is_none()
                })
            })
            .flatten()
    }

    /// The nearest port to a place in the viewport. The reach is for 100%, and
    /// smaller when the blocks are.
    fn port_near(&self, at: Place, reach: f32, wanted: impl Fn(Tip) -> bool) -> Option<Tip> {
        let reach = reach * self.camera.magnification().min(1.5);
        let mut best = None;
        for (node, content) in self.scene.nodes.iter().enumerate() {
            for (dot, content) in content.dots.iter().enumerate() {
                if !wanted(Tip { node, dot }) {
                    continue;
                }
                let place = self.camera.to_view(content.at);
                let away = (place.x - at.x).hypot(place.y - at.y);
                if away <= reach && best.is_none_or(|(least, _)| away < least) {
                    best = Some((away, Tip { node, dot }));
                }
            }
        }
        best.map(|(_, tip)| tip)
    }

    /// The block on top at a place on the canvas.
    pub(super) fn block_at(&self, at: Place) -> Option<usize> {
        let under = |index: &usize| self.scene.nodes[*index].area.contains(at);
        let selected = |index: &usize| self.selection.contains(&self.scene.nodes[*index].id);
        let all = || (0..self.scene.nodes.len()).rev().filter(under);
        all().find(selected).or_else(|| all().next())
    }

    pub(super) fn line_at(&self, at: Place) -> Option<ConnectionId> {
        let reach = 6. / self.camera.magnification();
        self.scene
            .lines
            .iter()
            .map(|line| (line.id, self.scene.route(line, &[], |_| Place::default())))
            .map(|(id, route)| (id, route.route.distance(at)))
            .filter(|(_, away)| *away <= reach)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }

    /// The port whose name is worth showing now.
    pub(super) fn named_port(&self) -> Option<Tip> {
        match &self.gesture {
            Gesture::Connect(connect) => connect.target,
            Gesture::Idle => self.hovered_port,
            _ => None,
        }
    }

    /// The reason to show beside the pointer, and where that is.
    pub(super) fn hint(&self) -> Option<(&Refusal, Place)> {
        match &self.gesture {
            Gesture::Connect(connect) => {
                let at = connect
                    .pointer
                    .or_else(|| Some(self.scene.dot(connect.target?).at))?;
                Some((connect.refusal()?, self.camera.to_view(at)))
            }
            Gesture::Refused { refusal, at } => Some((refusal, *at)),
            Gesture::Idle => {
                let at = self.scene.dot(self.hovered_port?).at;
                Some((self.port_refusal.as_ref()?, self.camera.to_view(at)))
            }
            _ => None,
        }
    }

    pub(super) fn refusal_of_target(&self) -> Option<&Refusal> {
        match &self.gesture {
            Gesture::Connect(connect) => connect.refusal(),
            _ => None,
        }
    }

    /// Begin at ordinary size with this much space before the first block.
    pub(crate) fn start_inset(&mut self, left: f32, top: f32) {
        self.start_inset = Some(point(left, top));
    }

    /// Takes in the place of this frame before it is drawn.
    fn prepare(&mut self, bounds: Bounds<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let before = self.viewport();
        let camera = self.camera;
        self.bounds = bounds;
        if self.start_inset.is_some() {
            let scale = f32::from(kit::text_size::percent(cx)) / 100.;
            if self.camera.text_scale != scale {
                self.camera.text_scale = scale;
                self.glide = None;
            }
        }
        let revealing = self.revealing.take();
        if self.placed {
            let resized = before != self.viewport() || camera.text_scale != self.camera.text_scale;
            if resized
                && self.start_inset.is_some()
                && self.framing != Framing::Moved
                && self.selection.is_empty()
                && matches!(self.gesture, Gesture::Idle)
            {
                self.frame_now(cx);
            }
            self.keep_in_sight(before, window, cx);
            let node = revealing.and_then(|id| self.scene.node_for(id));
            if let Some(area) = node.map(|node| node.area) {
                // What the pointer holds stays below it.
                if matches!(self.gesture, Gesture::Idle | Gesture::Press { .. }) {
                    self.reveal_now(area, window, cx);
                }
            }
        } else {
            self.placed = true;
            if let Some(area) = self.scene.area() {
                self.camera = self.fitted(area);
            }
        }
        // The items for a screen reader are where the blocks were before this.
        if self.camera != camera && window.is_a11y_active() {
            window.request_animation_frame();
        }
        // Moving around while drawing a line brings other ports into view.
        self.ask();
    }

    /// Moves what moves by itself, and asks for another frame if any does.
    fn animate(&mut self, window: &Window, cx: &Context<Self>) {
        let now = cx.background_executor().now();
        if let Some((from, to, since)) = self.glide {
            let share = (now - since).as_secs_f32() / GLIDE.as_secs_f32();
            if share >= 1. {
                self.camera = to;
                self.glide = None;
            } else {
                self.camera = from.towards(to, 1. - (1. - share).powi(3));
                window.request_animation_frame();
            }
        }
        let busy = |line: &super::scene::Line| line.drawn == ConnectionState::Busy;
        if cx.reduce_motion() {
            self.pulse = 0.5;
        } else if self.scene.lines.iter().any(busy) {
            self.pulse = ((now - self.started).as_secs_f32() / PULSE.as_secs_f32()).fract();
            window.request_animation_frame();
        }
    }
}

pub(super) fn words(refusal: &Refusal) -> String {
    match &refusal.requirement {
        Some(requirement) => format!("{} {requirement}", refusal.reason),
        None => refusal.reason.clone(),
    }
}

/// What a screen reader says about the canvas as a whole.
const KEYS: &str = "The arrow keys go from block to block, L goes through the lines, \
    M opens the menu, and slash finds a block.";

/// Something that lies over the canvas.
pub(super) fn surface(palette: &Palette, appearance: Appearance) -> Div {
    div()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(rgb(palette.edge.0))
        .bg(rgb(palette.raised.0))
        .when(appearance == Appearance::Light, |surface| {
            surface.shadow(vec![BoxShadow {
                color: gpui_kit::black().opacity(0.1),
                offset: point(px(0.), px(3.)),
                blur_radius: px(10.),
                spread_radius: px(0.),
                inset: false,
            }])
        })
        .text_size(kit::points(12.))
        .line_height(kit::points(17.))
        .text_color(rgb(palette.ink.0))
}

impl Render for CanvasView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.animate(window, cx);
        if !self.menu_applies() {
            self.close_menu(window, cx);
        }
        self.look_up(cx);
        let left = |search: &Search| !search.field.has_focus(window, cx);
        if self.search.as_ref().is_some_and(left) {
            self.search = None;
        }
        self.focused = self.focus.is_focused(window) || self.menu.is_some();
        let appearance = self.appearance(cx);
        let palette = kit::theme::palette_for(appearance, cx);
        let view = cx.entity();
        let cursor = match &self.gesture {
            Gesture::Pan { moved: true, .. } | Gesture::Map { .. } => CursorStyle::ClosedHand,
            Gesture::Connect(_) => CursorStyle::Crosshair,
            Gesture::Refused { .. } => CursorStyle::OperationNotAllowed,
            _ if self.port_refusal.is_some() => CursorStyle::OperationNotAllowed,
            _ if self
                .hovered_port
                .is_some_and(|tip| self.scene.dot(tip).starts) =>
            {
                CursorStyle::Crosshair
            }
            _ => CursorStyle::Arrow,
        };
        let reason = |refusal: &Refusal| {
            surface(palette, appearance)
                .id("reason")
                .test_support()
                .absolute()
                .gap_0p5()
                .px_2p5()
                .py_1p5()
                .child(SharedString::from(refusal.reason.clone()))
                .children(refusal.requirement.clone().map(|requirement| {
                    div()
                        .id("requirement")
                        .test_support()
                        .text_color(rgb(palette.quiet.0))
                        .child(SharedString::from(requirement))
                }))
        };
        let viewport = self.viewport();
        let scale = kit::text_size::scale(cx);
        let hint = self.hint().map(|(refusal, at)| {
            // Beside the pointer, on the side that has room. Large text may
            // find enough on neither side, and then takes the better one.
            let (before, after) = (at.x - 18., viewport.x - at.x - 20.);
            let (width, height) = (260. * scale, 90. * scale);
            let left_of_it = after < width && before > after;
            let room = if left_of_it { before } else { after };
            let hint = reason(refusal)
                .role(Role::Group)
                .aria_description(words(refusal))
                .max_w(px(width.min(room)));
            let hint = if left_of_it {
                hint.right(px(viewport.x - at.x + 14.))
            } else {
                hint.left(px(at.x + 16.))
            };
            if at.y > viewport.y - height && at.y > viewport.y / 2. {
                hint.bottom(px(viewport.y - at.y + 14.))
            } else {
                hint.top(px(at.y + 18.))
            }
        });
        let notice = self.notice.as_ref().map(|refusal| {
            div()
                .absolute()
                .bottom_4()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    reason(refusal)
                        .relative()
                        .max_w(px((420. * scale).min(viewport.x - 32.))),
                )
        });

        div()
            .id("canvas")
            .test_support()
            .role(Role::Group)
            .aria_label("Canvas")
            // Its keys for a closer look are those for larger text elsewhere.
            .key_context("Canvas")
            .aria_description(KEYS)
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_press))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_press))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_press))
            .on_mouse_move(cx.listener(|view, event, _, cx| view.on_move(event, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_release))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_release))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_release))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_release))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_pinch(cx.listener(Self::on_pinch))
            .on_key_down(cx.listener(Self::on_key))
            .child(
                drawing(
                    {
                        let view = view.clone();
                        move |bounds, window, cx| {
                            view.update(cx, |view, cx| view.prepare(bounds, window, cx));
                        }
                    },
                    move |bounds, (), window, cx| {
                        paint::paint(view.read(cx), bounds, window, cx);
                        // A gesture goes on outside the canvas.
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase.bubble() && !bounds.contains(&event.position) {
                                view.update(cx, |view, cx| view.on_move(event, cx));
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(
                (self.start_inset.is_some()
                    && self.focus.is_focused(window)
                    && window.last_input_was_keyboard()
                    && self.current.is_none()
                    && self.selection.is_empty())
                .then(|| kit::canvas_controls::focus_outline(cx)),
            )
            .children(self.outline(window, cx))
            // The map is painted. The keys go over the blocks, so for a screen
            // reader it only has its name.
            .children(self.map().map(|map| {
                let place = map.place;
                div()
                    .id("overview")
                    .test_support()
                    .role(Role::Image)
                    .aria_label("Overview")
                    .absolute()
                    .left(px(place.x))
                    .top(px(place.y))
                    .w(px(place.width))
                    .h(px(place.height))
            }))
            .children(hint)
            .children(notice)
            .children(self.render_search(appearance, cx))
            .children(self.menu.as_ref().map(|(_, menu)| menu.render()))
            .child(kit::announcement(
                "canvas-announcement",
                self.spoken.clone(),
            ))
            // The keyboard brings it into view where what is around it scrolls.
            .a11y_disabled(false)
    }
}
