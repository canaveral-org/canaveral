//! The pointer and the keyboard on the canvas.
//!
//! | Pointer | |
//! | -- | -- |
//! | Scroll, or drag an empty spot | Move around |
//! | Pinch, or scroll with Command or Control | Zoom around the pointer |
//! | Click, with Shift for more than one | Select |
//! | Double click | Open the block, or show the blocks of a group |
//! | Drag with Shift | Select an area |
//! | Drag a block, with Command or Control to not snap | Move |
//! | Drag from a port, or click it and then another | Draw a line |
//! | Right click, or click with Control on a Mac | Open the menu |
//! | Press or drag on the map | Show that part |
//!
//! | Key | |
//! | -- | -- |
//! | Arrows | Select the next block that way |
//! | Shift with arrows | Select that one as well |
//! | Space | Take the block out of the selection, or back in |
//! | Option or Alt with arrows, and Shift for further | Move the selection |
//! | C | Draw a line, again for the next port of the block |
//! | then arrows, and Shift for ports that do not fit | Choose where to |
//! | Enter | Connect, or open the block |
//! | L | Select the next line of the block |
//! | Delete | Take back a draft line, or propose to remove a line |
//! | G | Collapse the group of the block, or show its blocks again |
//! | M, or Shift with F10 | Open the menu of what is selected |
//! | Command or Control with F, or / | Find a block |
//! | Escape | Stop, or select nothing |
//! | F, and Command or Control with 0, + and - | Show all, 100%, zoom |
//! | Command or Control with A and Z | Select all, undo |

use gpui_kit::{
    Context, KeyDownEvent, Modifiers, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent,
    Pixels, Point, ScrollDelta, ScrollEvent, Window, point,
};

use super::{
    BlockView, Refusal, Zoom,
    geometry::{GRID, Place, Rect},
    scene::{Dot, Item, Tip, count},
    view::{CanvasEvent, CanvasView, Drag, Gesture},
};

/// How far a pressed pointer moves before it is a drag.
const SLOP: f32 = 4.;
/// The distance of a wheel that scrolls by lines.
const LINE: f32 = 40.;

/// Whether this key makes free of the snapping, zooms or selects all.
fn command(modifiers: &Modifiers) -> bool {
    modifiers.platform || modifiers.control
}

fn apart(a: Place, b: Place) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

impl CanvasView {
    /// A place in the window, in the viewport.
    fn local(&self, at: Point<Pixels>) -> Place {
        let at = at - self.bounds.origin;
        point(at.x.into(), at.y.into())
    }

    pub(super) fn on_press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu.is_some() {
            // This press only closes it.
            self.close_menu(window, cx);
            return;
        }
        window.focus(&self.focus, cx);
        self.selected_part = None;
        self.search = None;
        self.notice = None;
        cx.notify();
        let at = self.local(event.position);
        if let Gesture::Connect(connect) = &mut self.gesture {
            // The second click of a line that was started with one.
            connect.pointer = Some(self.camera.to_canvas(at));
            self.aim(None);
            self.finish_line(cx);
            return;
        }
        if let Some(map) = self.map_at(at) {
            // It takes hold of the part that shows, or brings that here.
            let (place, shown) = (map.to_canvas(at), self.camera.shown(self.viewport()));
            let middle = shown.center();
            let grip = if shown.contains(place) {
                point(middle.x - place.x, middle.y - place.y)
            } else {
                Place::default()
            };
            self.gesture = Gesture::Map { map, grip };
            self.look_from_map(at, cx);
            return;
        }
        let port = self.port_at(at);
        if let Some(tip) = port.filter(|&tip| self.scene.dot(tip).starts) {
            self.connect(tip, Some(at), cx);
            return;
        }
        let place = self.camera.to_canvas(at);
        if let Some(index) = self.block_at(place) {
            let node = &self.scene.nodes[index];
            let block = node.id;
            if !event.modifiers.modified() {
                if let Some(part) = node.part_at(place, self.camera.zoom) {
                    self.select(Some(part), cx);
                    if event.click_count == 2 {
                        self.open(block, cx);
                    } else {
                        self.gesture = Gesture::Press {
                            block,
                            at,
                            only: false,
                        };
                    }
                    return;
                }
            }
            if event.click_count == 2 {
                self.open(block, cx);
                return;
            }
            let had_line = self.selected_line.take().is_some();
            let selected = self.selection.contains(&block);
            self.current = Some(block);
            if event.modifiers.shift {
                if !self.selection.remove(&block) {
                    self.selection.insert(block);
                }
            } else if !selected {
                self.selection = [block].into();
            }
            if had_line || !selected || event.modifiers.shift {
                cx.emit(CanvasEvent::Selected);
            }
            self.gesture = Gesture::Press {
                block,
                at,
                only: selected && !event.modifiers.shift,
            };
            return;
        }
        self.current = None;
        if event.modifiers.shift {
            self.gesture = Gesture::Band {
                from: place,
                to: place,
                kept: self.selection.clone(),
            };
            return;
        }
        if let Some(line) = self.line_at(place) {
            self.selection.clear();
            self.selected_line = Some(line);
            cx.emit(CanvasEvent::Selected);
            return;
        }
        self.gesture = Gesture::Pan {
            last: at,
            moved: false,
        };
    }

    pub(super) fn on_middle_press(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.local(event.position);
        if matches!(self.gesture, Gesture::Idle) && self.map_at(at).is_none() {
            // Never a click on an empty spot, so the selection stays.
            self.gesture = Gesture::Pan {
                last: at,
                moved: true,
            };
            cx.notify();
        }
    }

    pub(super) fn on_right_press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = None;
        window.focus(&self.focus, cx);
        // Otherwise GPUI does the same after the menu has taken the focus.
        window.prevent_default();
        self.search = None;
        let at = self.local(event.position);
        if self.may_open_menu() && self.map_at(at).is_none() {
            self.open_menu_at(at, window, cx);
        }
        cx.notify();
    }

    pub(super) fn on_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let at = self.local(event.position);
        let place = self.camera.to_canvas(at);
        // The button came up where no one could tell this window.
        let held = !matches!(
            &self.gesture,
            Gesture::Idle | Gesture::Connect(super::view::Connect { pressed: None, .. })
        );
        if held && event.pressed_button.is_none() {
            self.release(cx);
        }
        match &mut self.gesture {
            Gesture::Idle => {
                self.hover(at, cx);
                return;
            }
            Gesture::Pan { last, moved } => {
                if !*moved && apart(*last, at) < SLOP {
                    return;
                }
                let by = point(at.x - last.x, at.y - last.y);
                (*last, *moved) = (at, true);
                self.look(self.camera.panned(by), cx);
            }
            Gesture::Map { .. } => return self.look_from_map(at, cx),
            Gesture::Press {
                block, at: from, ..
            } => {
                let (block, from) = (*block, *from);
                if apart(from, at) < SLOP || !self.selection.contains(&block) {
                    return;
                }
                self.gesture = match self.may_move() {
                    Ok(()) => Gesture::Drag(Drag {
                        start: self.camera.to_canvas(from),
                        block,
                        by: Place::default(),
                        guides: Vec::new(),
                    }),
                    Err(refusal) => {
                        self.say(refusal.reason.clone());
                        Gesture::Refused { refusal, at }
                    }
                };
                if matches!(self.gesture, Gesture::Drag(_)) {
                    self.moved_camera();
                }
                self.drag(place, command(&event.modifiers));
            }
            Gesture::Drag(_) => self.drag(place, command(&event.modifiers)),
            Gesture::Band { from, to, kept } => {
                *to = place;
                let area = Rect::between(*from, place);
                self.selection = kept.clone();
                let within = self
                    .scene
                    .nodes
                    .iter()
                    .filter(|node| node.area.meets(&area));
                self.selection.extend(within.map(|node| node.id));
            }
            Gesture::Connect(connect) => {
                if connect.pointer.is_none() && apart(*connect.rest.get_or_insert(at), at) < SLOP {
                    return;
                }
                connect.pointer = Some(place);
                self.aim(None);
            }
            Gesture::Refused { at: shown, .. } => *shown = at,
        }
        cx.notify();
    }

    pub(super) fn on_release(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clicked = match self.gesture {
            Gesture::Press {
                block: Item::Block(block),
                ..
            } if self.report_clicks && !event.modifiers.modified() => {
                Some(self.selected_part.unwrap_or(block))
            }
            _ => None,
        };
        self.release(cx);
        if let Some(block) = clicked {
            cx.emit(CanvasEvent::Clicked(block));
        }
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        if let Gesture::Connect(connect) = &mut self.gesture {
            let Some(pressed) = connect.pressed.take() else {
                return;
            };
            let pointer = connect.pointer.map(|at| self.camera.to_view(at));
            // A click alone starts a line that the next click ends.
            if pointer.is_some_and(|at| apart(at, pressed) >= SLOP) {
                self.finish_line(cx);
            }
            return;
        }
        match std::mem::replace(&mut self.gesture, Gesture::Idle) {
            Gesture::Idle => return,
            Gesture::Press { block, only, .. } => {
                if only && self.selection.len() > 1 {
                    self.selection = [block].into();
                    cx.emit(CanvasEvent::Selected);
                }
            }
            Gesture::Pan { moved: false, .. } => {
                if !self.selection.is_empty() || self.selected_line.is_some() {
                    self.selection.clear();
                    self.selected_line = None;
                    cx.emit(CanvasEvent::Selected);
                }
            }
            Gesture::Drag(drag) => {
                self.move_selection(drag.by, false, cx);
            }
            Gesture::Band { .. } => cx.emit(CanvasEvent::Selected),
            Gesture::Pan { .. }
            | Gesture::Map { .. }
            | Gesture::Connect(_)
            | Gesture::Refused { .. } => {}
        }
        cx.notify();
    }

    fn hover(&mut self, at: Place, cx: &mut Context<Self>) {
        // The map covers what is below it.
        let viewport = self.viewport();
        let open = (0. ..=viewport.x).contains(&at.x)
            && (0. ..=viewport.y).contains(&at.y)
            && self.map_at(at).is_none();
        let port = self.port_at(at).filter(|_| open);
        let block = self
            .block_at(self.camera.to_canvas(at))
            .filter(|_| open)
            .map(|index| self.scene.nodes[index].id);
        let line = (open && block.is_none() && port.is_none())
            .then(|| self.line_at(self.camera.to_canvas(at)))
            .flatten();
        if port == self.hovered_port && block == self.hovered && line == self.hovered_line {
            return;
        }
        if port != self.hovered_port {
            self.port_refusal = port.and_then(|tip| self.refusal_from(tip));
        }
        self.hovered_port = port;
        self.hovered = block;
        self.hovered_line = line;
        cx.notify();
    }

    pub(super) fn on_scroll(
        &mut self,
        event: &ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu.is_some() {
            return;
        }
        let by: Place = match event.delta {
            ScrollDelta::Pixels(by) => point(by.x.into(), by.y.into()),
            ScrollDelta::Lines(by) => point(by.x * LINE, by.y * LINE),
        };
        let camera = if command(&event.modifiers) {
            let zoom = self.camera.zoom * (by.y * 0.005).exp();
            self.camera.zoomed(zoom, self.local(event.position))
        } else {
            self.camera.panned(by)
        };
        self.look(camera, cx);
        cx.stop_propagation();
    }

    pub(super) fn on_pinch(&mut self, event: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            return;
        }
        let zoom = self.camera.zoom * (1. + event.delta).max(0.1);
        self.look(self.camera.zoomed(zoom, self.local(event.position)), cx);
    }

    pub(super) fn on_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The menu or the field has the keys.
        if self.menu.is_some() || self.search.is_some() {
            return;
        }
        let Modifiers { alt, shift, .. } = event.keystroke.modifiers;
        let command = command(&event.keystroke.modifiers);
        let key = event.keystroke.key.as_str();
        let way = match key {
            "left" => Some(point(-1., 0.)),
            "right" => Some(point(1., 0.)),
            "up" => Some(point(0., -1.)),
            "down" => Some(point(0., 1.)),
            _ => None,
        };
        // Some keyboards have it on another key, with Shift.
        let slash = key == "/" || event.keystroke.key_char.as_deref() == Some("/");
        let connecting = matches!(self.gesture, Gesture::Connect(_));
        if !matches!(self.gesture, Gesture::Idle) && !connecting && key != "escape" {
            return;
        }
        let notice = self.notice.take();
        match (key, way) {
            (_, Some(way)) if connecting => self.next_target(way.x + way.y > 0., shift, cx),
            (_, Some(way)) if alt => {
                let far = if shift { GRID * 5. } else { GRID };
                if self.move_selection(point(way.x * far, way.y * far), true, cx) {
                    self.moved_camera();
                    if !self.reflows_vertical_overlaps {
                        self.say_where();
                    }
                }
            }
            (_, Some(way)) if !command => self.walk(way, shift, cx),
            ("space", _) if !connecting && !command => {
                if let Some(id) = self.current.or_else(|| self.only_selected()) {
                    self.choose(id, !self.selection.contains(&id), cx);
                }
            }
            ("escape", _) => {
                if connecting {
                    self.say("No line is drawn.");
                } else if matches!(self.gesture, Gesture::Idle) && notice.is_none() {
                    self.select(None, cx);
                }
                self.gesture = Gesture::Idle;
            }
            ("enter", _) if connecting => {
                if let Some(refusal) = self.refusal_of_target().cloned() {
                    self.refuse(refusal);
                    self.gesture = Gesture::Idle;
                } else {
                    self.finish_line(cx);
                }
            }
            ("enter", _) => {
                if let Some(id) = self.only_selected() {
                    self.open(id, cx);
                }
            }
            ("a", _) if command => self.select_all(cx),
            ("g", _) if !command && !connecting => self.fold_with_keys(cx),
            ("m", _) if !command && !connecting => self.open_menu_with_keys(window, cx),
            ("f10", _) if shift && !connecting => self.open_menu_with_keys(window, cx),
            ("menu", _) if !connecting => self.open_menu_with_keys(window, cx),
            ("z", _) if command && !shift => self.undo(cx),
            ("=" | "+", _) if command => self.zoom_to(self.camera.zoom * 1.25, cx),
            ("-", _) if command => self.zoom_to(self.camera.zoom / 1.25, cx),
            ("0", _) if command => self.zoom_to(1., cx),
            ("f", _) if command && !connecting => self.find(window, cx),
            ("f", _) if !command => self.fit(cx),
            _ if slash && !command && !connecting => self.find(window, cx),
            ("c", _) if !command => self.start_with_keys(cx),
            ("l", _) if !command => self.next_line(cx),
            ("backspace" | "delete", _) => self.remove_selected_line(cx),
            _ => {
                self.notice = notice;
                return;
            }
        }
        cx.notify();
        cx.stop_propagation();
    }

    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected_part = None;
        self.selection = self.scene.nodes.iter().map(|node| node.id).collect();
        self.selected_line = None;
        let selected = count(self.selected_blocks().count());
        self.say(format!("{selected} selected."));
        cx.emit(CanvasEvent::Selected);
    }

    pub(super) fn only_selected(&self) -> Option<Item> {
        (self.selection.len() == 1).then(|| *self.selection.first().expect("one block"))
    }

    pub(crate) fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        self.zoom_to(self.aimed().zoom * factor, cx);
    }

    /// Zooms around the middle, where 1 is 100%.
    pub fn zoom_to(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.moved_camera();
        let viewport = self.viewport();
        let middle = point(viewport.x / 2., viewport.y / 2.);
        self.glide_to(self.camera.zoomed(zoom, middle), cx);
    }

    /// Selects the nearest block that way, or the one nearest the middle, and
    /// keeps the others selected if asked.
    fn walk(&mut self, way: Place, extend: bool, cx: &mut Context<Self>) {
        if !extend && way.x == 0. && self.walk_part(way.y > 0., cx) {
            return;
        }
        let from = self
            .current
            .or_else(|| self.selection.last().copied())
            .and_then(|id| self.scene.node(id))
            .map(|node| (node.id, node.area.center()));
        let away = |center: Place| match from {
            Some((_, from)) => {
                let (x, y) = (center.x - from.x, center.y - from.y);
                let ahead = x * way.x + y * way.y;
                let beside = (x * way.y).abs() + (y * way.x).abs();
                (ahead > 1. && beside <= ahead * 3.).then_some(ahead + beside * 2.)
            }
            None => {
                let middle = self.camera.shown(self.viewport()).center();
                Some(apart(center, middle))
            }
        };
        let next = self
            .scene
            .nodes
            .iter()
            .filter(|node| from.is_none_or(|(id, _)| id != node.id))
            .filter_map(|node| Some((node.id, away(node.area.center())?)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        match next {
            Some((id, _)) if extend => self.choose(id, true, cx),
            Some((id, _)) => self.select_item(Some(id), cx),
            None => {}
        }
    }

    /// Walks the parts of the visible block before leaving it.
    fn walk_part(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let Some(Item::Block(parent)) = self.current.or_else(|| self.only_selected()) else {
            return false;
        };
        let Some(parts) = self
            .scene
            .node(Item::Block(parent))
            .and_then(|node| node.visual.decoration.as_ref())
            .map(|decoration| &decoration.parts)
        else {
            return false;
        };
        let current = self
            .selected_part
            .and_then(|part| parts.iter().position(|&id| id == part));
        let next = match (current, down) {
            (None, false) => None,
            (None, true) => parts.first().copied(),
            (Some(current), true) => parts.get(current + 1).copied(),
            (Some(current), false) => {
                Some(current.checked_sub(1).map_or(parent, |prior| parts[prior]))
            }
        };
        if let Some(next) = next {
            self.select(Some(next), cx);
            return true;
        }
        false
    }

    /// Starts a line at the first port of the selected block, or moves on to
    /// its next one.
    pub(super) fn start_with_keys(&mut self, cx: &mut Context<Self>) {
        // A port may be full, and one block of a collapsed group may refuse
        // for now, while another is free.
        let ready = |dot: &Dot| dot.starts && self.canvas.may_start(dot.block, &dot.port).is_ok();
        let from = match &self.gesture {
            Gesture::Connect(connect) => {
                let from = connect.from;
                let count = self.scene.nodes[from.node].dots.len();
                let others = (1..=count).map(|step| Tip {
                    dot: (from.dot + step) % count,
                    ..from
                });
                let mut others = others.filter(|&tip| ready(self.scene.dot(tip)));
                others.next().unwrap_or(from)
            }
            _ => {
                let Some(id) = self.only_selected() else {
                    self.refuse(Refusal::new("Select one block to draw a line from."));
                    return;
                };
                let Some(node) = self.scene.nodes.iter().position(|node| node.id == id) else {
                    return;
                };
                if self.scene.nodes[node].dots.is_empty() {
                    self.refuse(Refusal::new("This block has no connection points."));
                    return;
                }
                let dots = &self.scene.nodes[node].dots;
                let first = dots.iter().position(ready);
                let Some(dot) = first.or_else(|| dots.iter().position(|dot| dot.starts)) else {
                    let refusal = self.refusal_to_start(&self.scene.nodes[node]);
                    let unknown = || Refusal::new("No line can start at this block.");
                    self.refuse(refusal.unwrap_or_else(unknown));
                    return;
                };
                Tip { node, dot }
            }
        };
        self.gesture = Gesture::Idle;
        self.connect(from, None, cx);
        if matches!(self.gesture, Gesture::Connect(_)) {
            let port = self.scene.dot(from).port.name;
            let within = self.block_within(from);
            let name = within.map_or(port.into(), |block| format!("{block}, {port}"));
            self.say(format!(
                "Drawing a line from {name}. Choose where to with the arrow keys, then press Enter."
            ));
        }
    }

    /// The name of the block that a port of a collapsed group belongs to.
    fn block_within(&self, tip: Tip) -> Option<String> {
        let Item::Group(_) = self.scene.nodes[tip.node].id else {
            return None;
        };
        match self.canvas.view(self.scene.dot(tip).block, Zoom::Normal)? {
            BlockView::Known(visual) => Some(visual.label),
            _ => None,
        }
    }

    /// Goes through the ports, the nearest first, and shows each.
    fn next_target(&mut self, forward: bool, all: bool, cx: &mut Context<Self>) {
        self.ask_where(|_| true);
        let Gesture::Connect(connect) = &self.gesture else {
            return;
        };
        let mut tips: Vec<_> = self
            .scene
            .nodes
            .iter()
            .enumerate()
            .flat_map(|(node, content)| (0..content.dots.len()).map(move |dot| Tip { node, dot }))
            .filter(|&tip| tip != connect.from)
            .filter(|&tip| all || connect.fits(tip))
            .collect();
        let from = self.scene.dot(connect.from).at;
        let away = |tip: Tip| apart(self.scene.dot(tip).at, from);
        tips.sort_by(|&a, &b| away(a).total_cmp(&away(b)));
        if tips.is_empty() {
            self.refuse(Refusal::new("No connection point fits this one."));
            return;
        }
        let current = connect
            .target
            .and_then(|target| tips.iter().position(|&tip| tip == target));
        let next = match (current, forward) {
            (Some(index), true) => (index + 1) % tips.len(),
            (Some(index), false) => (index + tips.len() - 1) % tips.len(),
            (None, _) => 0,
        };
        let tip = tips[next];
        if let Gesture::Connect(connect) = &mut self.gesture {
            (connect.pointer, connect.rest) = (None, None);
        }
        self.aim(Some(tip));
        self.reveal_area(self.scene.nodes[tip.node].area, cx);
        let node = &self.scene.nodes[tip.node];
        let mut words = node.visual.label.clone();
        if let Some(block) = self.block_within(tip) {
            words = format!("{words}, {block}");
        }
        words = format!("{words}, {}", self.scene.dot(tip).port.name);
        if let Some(refusal) = self.refusal_of_target() {
            words = format!("{words}. {}", super::view::words(refusal));
        }
        self.say(words);
        cx.notify();
    }

    /// Goes through the lines of the selected block, or all lines.
    fn next_line(&mut self, cx: &mut Context<Self>) {
        let visible = self
            .scene
            .lines
            .iter()
            .filter(|line| {
                self.selected_part.is_none()
                    && (self.selection.is_empty()
                        || [line.start, line.end]
                            .iter()
                            .any(|tip| self.selection.contains(&self.scene.nodes[tip.node].id)))
            })
            .map(|line| line.id);
        let internal = self.scene.inner.iter().filter_map(|&(id, _)| {
            let part = self.selected_part?;
            let ends = self.canvas.connection_ends(id)?;
            ends.iter().any(|end| end.block == part).then_some(id)
        });
        let ids: Vec<_> = visible.chain(internal).collect();
        if ids.is_empty() {
            return;
        }
        let current = self
            .selected_line
            .and_then(|line| ids.iter().position(|&id| id == line));
        let id = ids[current.map_or(0, |index| (index + 1) % ids.len())];
        self.select_line(id, cx);
    }

    fn remove_selected_line(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_line {
            self.remove_line(id, cx);
        }
    }
}
