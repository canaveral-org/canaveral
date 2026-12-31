//! Walks a screen or a dialog the way a person with only a keyboard does, and
//! reads it the way a screen reader does. It returns what is wrong in words,
//! so one run names every problem of a screen.

use std::collections::{HashMap, HashSet};

use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Point, TestAppContext, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use serde_json::Value;

/// More Tab stops than any screen has.
const MOST_STOPS: usize = 300;

/// Roles that a person acts on. Each needs a name and a way to reach it.
const CONTROLS: &[&str] = &[
    "Button",
    "CheckBox",
    "ComboBox",
    "DefaultButton",
    "Link",
    "ListBoxOption",
    "MenuItem",
    "MultilineTextInput",
    "NumberInput",
    "PasswordInput",
    "RadioButton",
    "SearchInput",
    "Slider",
    "SpinButton",
    "Switch",
    "Tab",
    "TextInput",
    "TreeItem",
];

/// Controls that share one Tab stop with the others of their group: the arrow
/// keys move between them.
const GROUPED: &[&str] = &[
    "ListBoxOption",
    "MenuItem",
    "RadioButton",
    "Tab",
    "TreeItem",
];

/// Controls that are on or off, and have to say which.
const STATEFUL: &[&str] = &["CheckBox", "RadioButton", "Switch"];

/// A node of the tree that a screen reader gets.
#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub id: String,
    pub role: String,
    pub name: String,
    pub description: String,
    /// Whether it shows what is in it, for something that can.
    pub expanded: Option<bool>,
    pub level: Option<u64>,
    /// The id of the element, for a test that acts on it.
    pub element: String,
    parent: Option<String>,
    pub actions: Vec<String>,
    has_state: bool,
    pub selected: bool,
}

impl Node {
    fn is_control(&self) -> bool {
        CONTROLS.contains(&self.role.as_str())
    }

    /// A disabled control offers nothing to do.
    pub(crate) fn is_enabled(&self) -> bool {
        self.actions
            .iter()
            .any(|action| action == "Click" || action == "Focus")
    }

    fn describe(&self) -> String {
        format!("{} \"{}\" ({})", self.role, self.name, self.element)
    }
}

/// The tree of the last frame, in reading order.
pub(crate) struct Tree {
    pub nodes: Vec<Node>,
    pub focus: Option<String>,
    /// What the arrow keys mark in the element with the focus, which a screen
    /// reader reads as if that had the focus.
    pub marked: Option<String>,
    tab_stops: usize,
}

impl Tree {
    pub(crate) fn read(cx: &mut TestAppContext, window: AnyWindowHandle) -> Self {
        let json: Value = serde_json::from_str(&super::spoken(cx, window)).unwrap();
        let mut nodes = Vec::new();
        collect(
            &json["nodes"],
            json["root"].as_str().unwrap(),
            None,
            &mut nodes,
        );
        let id = |key: &str| {
            let short = json[key].as_str()?;
            Some(json["nodes"][short]["accesskit_id"].as_str()?.to_owned())
        };
        Self {
            nodes,
            focus: id("gpui_focus"),
            marked: id("active_descendant_focus"),
            tab_stops: json["frame"]["tab_stop_count"].as_u64().unwrap_or(0) as usize,
        }
    }

    pub(crate) fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// The value paired with a label inside a particular card or section.
    pub(crate) fn field(&self, scope: &str, label: &str) -> Option<&str> {
        let element = format!("Name({scope:?})");
        let scope = self.nodes.iter().find(|node| node.element == element)?;
        let mut children = self
            .nodes
            .iter()
            .filter(|node| self.within(node, &scope.id));
        let name = children.find(|node| node.element == r#"Name("name")"# && node.name == label)?;
        children
            .next()
            .filter(|node| node.element == r#"Name("value")"# && node.parent == name.parent)
            .map(|node| node.name.as_str())
    }

    pub(crate) fn focused(&self) -> Option<&Node> {
        self.node(self.focus.as_deref()?)
    }

    fn within(&self, node: &Node, ancestor: &str) -> bool {
        let mut parent = node.parent.as_deref();
        while let Some(id) = parent {
            if id == ancestor {
                return true;
            }
            parent = self.node(id).and_then(|node| node.parent.as_deref());
        }
        false
    }

    /// The name of the closest group around the node that has one.
    fn group_of(&self, node: &Node) -> &str {
        let mut parent = node.parent.as_deref();
        while let Some(around) = parent.and_then(|id| self.node(id)) {
            if around.role == "Group" && !around.name.is_empty() {
                return &around.name;
            }
            parent = around.parent.as_deref();
        }
        ""
    }

    /// The dialog on top, which holds the keyboard until it closes. The
    /// component library also calls what floats around a menu a dialog.
    pub(crate) fn dialog(&self) -> Option<&Node> {
        let menu = self.menu();
        self.nodes.iter().rev().find(|node| {
            (node.role == "Dialog" || node.role == "AlertDialog")
                && !menu.is_some_and(|menu| self.within(menu, &node.id))
        })
    }

    /// The menu that is open.
    pub(crate) fn menu(&self) -> Option<&Node> {
        self.nodes.iter().find(|node| node.role == "Menu")
    }

    /// What a person can use now: the whole window, or the dialog on top.
    pub(crate) fn usable(&self) -> Vec<&Node> {
        match self.dialog() {
            None => self.nodes.iter().collect(),
            Some(dialog) => {
                let inside = |node: &&Node| self.within(node, &dialog.id);
                self.nodes.iter().filter(inside).collect()
            }
        }
    }
}

fn collect(nodes: &Value, short: &str, parent: Option<&str>, out: &mut Vec<Node>) {
    let node = &nodes[short];
    let aria = &node["aria"];
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let id = text(&node["accesskit_id"]);
    let element = text(&node["element_id"]);
    out.push(Node {
        id: id.clone(),
        role: text(&aria["role"]),
        name: if matches!(element.as_str(), r#"Name("name")"# | r#"Name("value")"#) {
            text(aria.get("label").unwrap_or(&aria["value"]))
        } else {
            text(&aria["label"])
        },
        description: text(&aria["description"]),
        expanded: aria["expanded"].as_bool(),
        level: aria["level"].as_u64(),
        element,
        parent: parent.map(str::to_owned),
        actions: aria["on_action"]
            .as_array()
            .map_or_default(|actions| actions.iter().map(text).collect()),
        selected: aria["selected"].as_bool() == Some(true),
        has_state: aria.get("toggled").is_some() || aria.get("selected").is_some(),
    });
    for child in node["children"].as_array().into_iter().flatten() {
        collect(nodes, child.as_str().unwrap(), Some(&id), out);
    }
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    cx.update_window(window, |_, window, cx| {
        window.press(key, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Why the control with the focus cannot be seen, if it cannot.
pub(crate) fn hidden_focus(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let elements = window.elements();
        let focused = elements
            .iter()
            .filter(|element| element.focused() == Some(true))
            .max_by_key(|element| element.path().len());
        let Some(focused) = focused else {
            return Some("nothing on the screen has the focus".to_owned());
        };
        let bounds = focused.bounds();
        // What scrolls is cut off at the edge of its area, and that one can be
        // in another.
        let area = elements
            .iter()
            .filter(|it| it.path().last() == Some(&"scroll-area".into()))
            .filter(|it| focused.path().starts_with(it.path()))
            .fold(
                Bounds::new(Point::default(), window.viewport_size()),
                |seen, it| seen.intersect(&it.bounds()),
            );
        // A card can be taller than the area.
        let fits = bounds.size.height <= area.size.height;
        let outside = bounds.top() < area.top() - px(1.)
            || bounds.left() < area.left() - px(1.)
            || bounds.right() > area.right() + px(1.)
            || bounds.bottom() > area.bottom() + px(1.);
        (!focused.visible() || (fits && outside)).then(|| {
            format!(
                "the focus is out of sight at {bounds:?} on {:?}",
                focused.label()
            )
        })
    })
    .unwrap()
}

/// The areas that scroll and show too little at a time to read in.
pub(crate) fn too_low(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let least = window.viewport_size().height / 4.;
        let areas = window.elements().into_iter();
        areas
            .filter(|it| it.path().last() == Some(&"scroll-area".into()))
            .map(|it| it.bounds().size.height)
            .filter(|height| *height < least)
            .map(|height| format!("only {height:?} of what scrolls is in sight"))
            .collect()
    })
    .unwrap()
}

/// Presses `key` until the focus is back where the walk began. Returns the
/// stops in order, the places that the arrow keys lead to in a bar on the way,
/// and what is wrong with them.
fn round(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    key: &str,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut problems = Vec::new();
    let mut rows = Vec::new();
    let mut stops: Vec<String> = Vec::new();
    for _ in 0..MOST_STOPS {
        press(cx, window, key);
        let tree = Tree::read(cx, window);
        let Some(focused) = tree.focused().cloned() else {
            let before = stops.last().and_then(|id| tree.node(id));
            problems.push(format!(
                "{key} after {} goes to something a screen reader does not get",
                before.map_or_else(|| "the start".to_owned(), Node::describe)
            ));
            return (stops, rows, problems);
        };
        if stops.first() == Some(&focused.id) {
            return (stops, rows, problems);
        }
        if stops.contains(&focused.id) {
            problems.push(format!("{key} is trapped at {}", focused.describe()));
            return (stops, rows, problems);
        }
        if let Some(hidden) = hidden_focus(cx, window) {
            problems.push(format!("{key} to {}: {hidden}", focused.describe()));
        }
        if key == "tab" && focused.role == "Tab" {
            rows.extend(arrow_through(cx, window, &focused, &mut problems));
        }
        stops.push(focused.id);
    }
    problems.push(format!("{key} does not come back to where it started"));
    (stops, rows, problems)
}

/// The places of a bar, from its first to its last. In a bar the arrow keys
/// only move, along it. The focus ends where it was, at `start`.
fn arrow_through(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    start: &Node,
    problems: &mut Vec<String>,
) -> Vec<String> {
    let mut places: Vec<String> = Vec::new();
    press(cx, window, "home");
    while let Some(place) = Tree::read(cx, window).focused().cloned() {
        if places.contains(&place.id) {
            break;
        }
        if let Some(hidden) = hidden_focus(cx, window) {
            problems.push(format!("an arrow key to {}: {hidden}", place.describe()));
        }
        places.push(place.id);
        press(cx, window, "down");
        if Tree::read(cx, window).focus.as_ref() == places.last() {
            press(cx, window, "right");
        }
    }
    for _ in &places {
        if Tree::read(cx, window).focus.as_ref() == Some(&start.id) {
            return places;
        }
        press(cx, window, "up");
        press(cx, window, "left");
    }
    if Tree::read(cx, window).focus.as_ref() != Some(&start.id) {
        problems.push(format!(
            "the arrow keys do not lead back to {}",
            start.describe()
        ));
    }
    places
}

/// Everything wrong with what is on the screen now, or in the dialog on top.
/// Leaves the focus on the first Tab stop.
pub(crate) fn problems(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let tree = Tree::read(cx, window);
    let mut problems = Vec::new();
    if let Some(dialog) = tree.dialog() {
        if dialog.name.trim().is_empty() {
            problems.push("the dialog has no name".to_owned());
        }
    }
    for node in tree.usable() {
        if node.is_control() && node.name.trim().is_empty() {
            problems.push(format!("{} has no name", node.describe()));
        }
        if STATEFUL.contains(&node.role.as_str()) && !node.has_state {
            problems.push(format!("{} does not say its state", node.describe()));
        }
        // What can be clicked has to say what it is.
        if !node.is_control() && node.actions.iter().any(|action| action == "Click") {
            problems.push(format!(
                "{} can be clicked but has no role",
                node.describe()
            ));
        }
    }
    problems.extend(same_name(&tree));

    let (stops, rows, found) = round(cx, window, "tab");
    problems.extend(found);
    let tree = Tree::read(cx, window);
    for node in tree.usable() {
        if node.is_control()
            && node.is_enabled()
            && !rows.contains(&node.id)
            && !reachable(&tree, node, &stops)
        {
            problems.push(format!("Tab does not reach {}", node.describe()));
        }
    }
    if tree.dialog().is_none() && tree.tab_stops > stops.len() {
        problems.push(format!(
            "{} of {} Tab stops are reached",
            stops.len(),
            tree.tab_stops
        ));
    }
    problems.extend(out_of_order(&tree, &stops));

    // Back again, from the first stop, meets the same stops the other way.
    // In a dialog the first step back, around to the last stop, is enough.
    let back = if tree.dialog().is_some() {
        press(cx, window, "shift-tab");
        Vec::from_iter(Tree::read(cx, window).focus)
    } else {
        let (back, _, found) = round(cx, window, "shift-tab");
        problems.extend(found);
        back
    };
    if !stops.iter().rev().take(back.len().max(1)).eq(&back)
        || (tree.dialog().is_none() && back.len() != stops.len())
    {
        problems.push("Shift-Tab does not go back the way Tab came".to_owned());
    }
    problems
}

/// Everything wrong with the menu that `key` opened on `button`, which is open
/// now. Leaves it closed.
pub(crate) fn menu_problems(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    button: &Node,
    key: &str,
) -> Vec<String> {
    let mut problems = Vec::new();
    let tree = Tree::read(cx, window);
    let Some(menu) = tree.menu() else {
        return vec!["no menu is open".to_owned()];
    };
    if menu.name.trim().is_empty() {
        problems.push("the menu has no name".to_owned());
    }
    if tree.focus.as_ref() != Some(&menu.id) {
        problems.push("the menu does not have the focus".to_owned());
    }
    let items: Vec<_> = tree
        .nodes
        .iter()
        .filter(|node| node.role == "MenuItem" && node.is_enabled())
        .collect();
    let mut selected = HashSet::new();
    for _ in &items {
        press(cx, window, "down");
        let tree = Tree::read(cx, window);
        let marked = tree
            .nodes
            .iter()
            .filter(|node| node.role == "MenuItem" && node.selected);
        selected.extend(marked.map(|node| node.id.clone()));
    }
    for item in items {
        if item.name.trim().is_empty() {
            problems.push(format!("{} has no name", item.describe()));
        }
        if !selected.contains(&item.id) {
            problems.push(format!("Down does not reach {}", item.describe()));
        }
    }
    // Each of these closes it and leads back to its button.
    for close in ["tab", "shift-tab", "escape"] {
        if Tree::read(cx, window).menu().is_none() {
            press(cx, window, key);
        }
        press(cx, window, close);
        let tree = Tree::read(cx, window);
        if tree.menu().is_some() {
            problems.push(format!("{close} does not close the menu"));
        }
        let back = tree.focused().map(|node| &node.name);
        if back != Some(&button.name) {
            problems.push(format!("{close} leaves the focus on {back:?}"));
        }
    }
    problems
}

/// Whether one of `stops` is the control or its group's one Tab stop.
fn reachable(tree: &Tree, node: &Node, stops: &[String]) -> bool {
    if stops.contains(&node.id) {
        return true;
    }
    // The walk has gone through the places of a bar.
    if node.role == "Tab" {
        return false;
    }
    GROUPED.contains(&node.role.as_str())
        && stops.iter().filter_map(|stop| tree.node(stop)).any(|stop| {
            tree.within(node, &stop.id) || (stop.role == node.role && stop.parent == node.parent)
        })
}

/// Two controls of one kind and name cannot be told apart without seeing them.
fn same_name(tree: &Tree) -> Vec<String> {
    let mut seen: HashMap<(&str, &str, &str), usize> = HashMap::new();
    for node in tree.usable() {
        if node.is_control() && !node.name.is_empty() {
            // The group they are in tells options apart, and its name tells
            // fields apart. A button is also in a list without its group.
            let group = match node.role.as_str() {
                role if GROUPED.contains(&role) => node.parent.as_deref().unwrap_or_default(),
                role if role.ends_with("Input") => tree.group_of(node),
                _ => "",
            };
            *seen.entry((&node.role, &node.name, group)).or_default() += 1;
        }
    }
    let mut twice: Vec<_> = seen
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|((role, name, _), count)| format!("{count} times {role} \"{name}\""))
        .collect();
    twice.sort();
    twice
}

/// The stops follow the reading order, starting anywhere in it once.
fn out_of_order(tree: &Tree, stops: &[String]) -> Vec<String> {
    let place = |id: &String| tree.nodes.iter().position(|node| node.id == *id);
    let places: Vec<_> = stops.iter().filter_map(place).collect();
    let turns = (0..places.len())
        .filter(|&index| places[index] > places[(index + 1) % places.len()])
        .count();
    if turns <= 1 {
        return Vec::new();
    }
    let names: Vec<_> = stops
        .iter()
        .filter_map(|id| tree.node(id))
        .map(Node::describe)
        .collect();
    vec![format!("Tab jumps around: {}", names.join(", "))]
}

/// Presses Tab until the control with this name and element has the focus.
/// Returns whether it was reached.
pub(crate) fn go_to(cx: &mut TestAppContext, window: AnyWindowHandle, target: &Node) -> bool {
    let mut seen = HashSet::new();
    for _ in 0..MOST_STOPS {
        let tree = Tree::read(cx, window);
        if let Some(focused) = tree.focused() {
            // A project's picture can arrive while Tab is travelling to it.
            // Its element identifies the project and its label gains the read.
            let project_card = target.element.starts_with("Name(\"open-")
                && target.name.starts_with("Open project ");
            if focused.element == target.element && (focused.name == target.name || project_card) {
                return true;
            }
            if !seen.insert(focused.id.clone()) {
                return false;
            }
        }
        press(cx, window, "tab");
    }
    false
}

/// The buttons a person can press in the content of the screen.
pub(crate) fn buttons(tree: &Tree) -> Vec<Node> {
    let Some(main) = tree.nodes.iter().find(|node| node.role == "Main") else {
        return Vec::new();
    };
    tree.nodes
        .iter()
        .filter(|node| node.role == "Button" && node.is_enabled() && tree.within(node, &main.id))
        .cloned()
        .collect()
}
