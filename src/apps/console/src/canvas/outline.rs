//! What a screen reader gets for the picture that is painted: an item for each
//! block, group and line, in its place. The canvas keeps the focus, and the
//! item with the mark of the keys is read as if it had it.

use std::collections::HashMap;

use gpui_kit::{
    div, point, px, AccessibleAction, App, Context, Div, InteractiveElement as _, IntoElement,
    ParentElement, Role, Stateful, StatefulInteractiveElement, Styled, TestSupportExt as _,
    WeakEntity, Window,
};

use super::{
    geometry::{Place, Rect},
    scene::{count, Frame, Item, Line, Node},
    view::{CanvasView, Gesture},
    ConnectionId, ConnectionState,
};

/// Adds to each name that is there more than once which one of them it is.
pub(super) fn told_apart(mut names: Vec<String>) -> Vec<String> {
    let mut all: HashMap<String, usize> = HashMap::new();
    for name in &names {
        *all.entry(name.clone()).or_default() += 1;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    for name in &mut names {
        let of = all[name.as_str()];
        if of > 1 {
            let number = seen.entry(name.clone()).or_default();
            *number += 1;
            *name = format!("{name}, {number} of {of} with this name");
        }
    }
    names
}

/// An item, which tests can find by its id.
trait ItemElement: StatefulInteractiveElement + ParentElement + Styled + IntoElement {}

impl<E: StatefulInteractiveElement + ParentElement + Styled + IntoElement> ItemElement for E {}

/// The items of one level, with their place among each other.
struct Level {
    /// Where the element that holds them is in the viewport.
    origin: Place,
    level: usize,
    size: usize,
}

impl CanvasView {
    /// Only made for a screen reader. Nobody else pays for it in each frame.
    pub(super) fn outline(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !window.is_a11y_active() || self.scene.nodes.is_empty() {
            return None;
        }
        let nodes = &self.scene.nodes;
        let names = told_apart(nodes.iter().map(Self::name).collect());
        let framed = |index: &usize| {
            let mut frames = self.scene.frames.iter();
            frames.any(|frame| frame.nodes.contains(index))
        };
        let single: Vec<_> = (0..nodes.len()).filter(|index| !framed(index)).collect();
        let top = Level {
            origin: Place::default(),
            level: 1,
            size: self.scene.frames.len() + single.len(),
        };
        let frames = self.scene.frames.iter().enumerate();
        let frames =
            frames.map(|(position, frame)| self.frame_item(frame, &names, &top, position + 1, cx));
        let position = self.scene.frames.len() + 1;
        let single = single.iter().enumerate().map(|(place, &index)| {
            self.node_item(&nodes[index], &names[index], &top, position + place, cx)
        });
        let blocks = tree("blocks", "Blocks").children(frames).children(single);

        let lines = &self.scene.lines;
        let names = told_apart(lines.iter().map(|line| self.line_words(line)).collect());
        let top = Level {
            size: lines.len(),
            ..top
        };
        let items = lines.iter().zip(&names).enumerate();
        let items = items.map(|(place, (line, name))| {
            let ends = [line.start, line.end].map(|tip| self.scene.dot(tip).at);
            let marked = self.selected_line == Some(line.id);
            let id = line.id;
            let item = self.item(
                ("line", id.number()),
                name,
                Rect::between(ends[0], ends[1]),
                &top,
                place + 1,
            );
            let item = item.aria_selected(marked);
            let item = with_actions(item, cx.weak_entity(), move |view, cx| {
                view.select_line(id, cx);
            });
            if marked {
                item.aria_active_descendant()
            } else {
                item
            }
        });
        let lines = (!lines.is_empty()).then(|| tree("lines", "Lines").children(items));
        Some(div().absolute().size_full().child(blocks).children(lines))
    }

    /// The name of a block, with all that its picture says at a glance.
    pub(super) fn name(node: &Node) -> String {
        let visual = &node.visual;
        let state = visual.state.as_ref().map(|state| state.text.clone());
        let parts = [Some(visual.label.clone()), visual.detail.clone(), state];
        parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
    }

    fn connected_to(&self, node: &Node) -> String {
        let ends = |line: &Line| [line.start, line.end].map(|tip| &self.scene.nodes[tip.node]);
        let lines = self.scene.lines.iter().map(ends);
        let others: Vec<_> = lines
            .filter_map(
                |[start, end]| match (start.id == node.id, end.id == node.id) {
                    (true, _) => Some(end.visual.label.as_str()),
                    (_, true) => Some(start.visual.label.as_str()),
                    _ => None,
                },
            )
            .collect();
        if others.is_empty() {
            "Not connected".into()
        } else {
            format!("Connected to {}", others.join(", "))
        }
    }

    pub(super) fn line_words(&self, line: &Line) -> String {
        let name = |tip: super::scene::Tip| &self.scene.nodes[tip.node].visual.label;
        let state = match (&line.drawn, line.removal) {
            (ConnectionState::Draft, None) => ", draft",
            (ConnectionState::Draft, Some(_)) => ", to be removed",
            (ConnectionState::Busy, None) => ", being changed",
            (ConnectionState::Busy, Some(_)) => ", being removed",
            _ => "",
        };
        let (start, end) = (name(line.start), name(line.end));
        format!("Line from {start} to {end}{state}")
    }

    fn item(
        &self,
        id: (&'static str, u64),
        name: &str,
        area: Rect,
        within: &Level,
        position: usize,
    ) -> impl ItemElement + use<> {
        let place = self.camera.project(area);
        div()
            .id(id)
            .test_support()
            .role(Role::TreeItem)
            .aria_label(name.to_owned())
            .aria_level(within.level)
            .aria_position_in_set(position)
            .aria_size_of_set(within.size)
            .absolute()
            .left(px(place.x - within.origin.x))
            .top(px(place.y - within.origin.y))
            .w(px(place.width))
            .h(px(place.height))
    }

    fn node_item(
        &self,
        node: &Node,
        name: &str,
        within: &Level,
        position: usize,
        cx: &Context<Self>,
    ) -> impl ItemElement + use<> {
        let area = node.area.moved(self.moved(node.id));
        let id = match node.id {
            Item::Block(id) => ("block", id.0),
            Item::Group(id) => ("group", id.0),
        };
        let item = self
            .item(id, name, area, within, position)
            .aria_description(self.connected_to(node))
            .aria_selected(self.selection.contains(&node.id));
        let id = node.id;
        let item = with_actions(item, cx.weak_entity(), move |view, cx| {
            view.select_item(Some(id), cx);
        });
        let item = match id {
            Item::Group(group) => {
                let view = cx.weak_entity();
                item.aria_expanded(false).on_a11y_action(
                    AccessibleAction::Expand,
                    move |_, _, cx| {
                        act(&view, cx, |view, cx| view.fold(group, false, cx));
                    },
                )
            }
            Item::Block(_) => item,
        };
        if self.selected_line.is_none() && self.current == Some(id) {
            item.aria_active_descendant()
        } else {
            item
        }
    }

    /// A group that is not collapsed, around its blocks.
    fn frame_item(
        &self,
        frame: &Frame,
        names: &[String],
        within: &Level,
        position: usize,
        cx: &Context<Self>,
    ) -> impl ItemElement + use<> {
        let area = self.scene.frame_area(frame, |id| self.moved(id));
        let place = self.camera.project(area);
        let inner = Level {
            origin: point(place.x, place.y),
            level: within.level + 1,
            size: frame.nodes.len(),
        };
        let nodes = frame.nodes.iter().enumerate().map(|(place, &index)| {
            let node = &self.scene.nodes[index];
            self.node_item(node, &names[index], &inner, place + 1, cx)
        });
        let name = format!("{}, {}", frame.label, count(frame.nodes.len()));
        let (group, view) = (frame.id, cx.weak_entity());
        self.item(("group", group.0), &name, area, within, position)
            .aria_expanded(true)
            .on_a11y_action(AccessibleAction::Collapse, move |_, _, cx| {
                act(&view, cx, |view, cx| view.fold(group, true, cx));
            })
            .children(nodes)
    }

    /// Selects a line and shows it.
    pub(super) fn select_line(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        let Some(line) = self.scene.lines.iter().find(|line| line.id == id) else {
            return;
        };
        let area = Rect::between(self.scene.dot(line.start).at, self.scene.dot(line.end).at);
        self.selected_line = Some(id);
        self.say("");
        self.reveal_area(area, cx);
        cx.emit(super::CanvasEvent::Selected);
        cx.notify();
    }
}

#[cfg(test)]
impl CanvasView {
    /// What a screen reader reads out for the item with the mark.
    pub fn read_out(&self) -> String {
        let line = self.selected_line;
        let line = line.and_then(|id| self.scene.lines.iter().find(|line| line.id == id));
        let node = self.current.and_then(|id| self.scene.node(id));
        match (line, node) {
            (Some(line), _) => self.line_words(line),
            (None, Some(node)) => format!("{}. {}", Self::name(node), self.connected_to(node)),
            (None, None) => String::new(),
        }
    }
}

fn tree(id: &'static str, name: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Tree)
        .aria_label(name)
        .absolute()
        .size_full()
}

/// While a line is drawn or something is dragged, the screen reader waits.
fn act(
    view: &WeakEntity<CanvasView>,
    cx: &mut App,
    what: impl FnOnce(&mut CanvasView, &mut Context<CanvasView>),
) {
    let _ = view.update(cx, |view, cx| {
        if matches!(view.gesture, Gesture::Idle) {
            what(view, cx);
        }
    });
}

/// Selecting it, and opening its menu.
fn with_actions<E: StatefulInteractiveElement>(
    item: E,
    view: WeakEntity<CanvasView>,
    select: impl Fn(&mut CanvasView, &mut Context<CanvasView>) + Clone + 'static,
) -> E {
    let (for_menu, select_first) = (view.clone(), select.clone());
    item.on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
        let _ = view.update(cx, |view, cx| window.focus(&view.focus, cx));
        act(&view, cx, &select);
    })
    .on_a11y_action(AccessibleAction::ShowContextMenu, move |_, window, cx| {
        act(&for_menu, cx, |view, cx| {
            select_first(view, cx);
            view.open_menu_with_keys(window, cx);
        });
    })
}
