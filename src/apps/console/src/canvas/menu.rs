//! The menus of a block, a line and an empty spot. Every entry asks again
//! when it is chosen, because a menu can stay open while answers change.

use gpui_kit::{point, px, Context, Pixels, Point, Window};

use super::{
    geometry::Place,
    scene::Item,
    view::{words, CanvasEvent, CanvasView, Gesture},
    Action, BlockId, BlockPosition, BlockView, Command, ConnectionId, ConnectionState, GroupId,
    Refusal, Zoom,
};
use crate::kit::menu::{Menu, MenuEntry};

/// What a menu is about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Subject {
    Block(BlockId),
    /// A collapsed group.
    Group(GroupId),
    Line(ConnectionId),
    /// An empty spot, at this place on the canvas.
    Spot(Place),
}

impl Subject {
    fn of(item: Item) -> Self {
        match item {
            Item::Block(id) => Self::Block(id),
            Item::Group(id) => Self::Group(id),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Choice {
    /// Open or change this block, draw a line from it, or remove it.
    Do(Action),
    BlockCommand(&'static str),
    /// Collapse the group of the block.
    Collapse(GroupId),
    /// Show the blocks of the group again.
    Expand,
    RemoveLine,
    KeepLine,
    Command(&'static str),
    Find,
    ShowAll,
    SelectAll,
    Arrange,
    Undo,
}

#[derive(Debug, PartialEq)]
pub(super) struct Entry {
    pub label: String,
    pub choice: Choice,
    pub answer: Result<(), Refusal>,
}

impl Entry {
    fn new(label: impl Into<String>, choice: Choice, answer: Result<(), Refusal>) -> Self {
        Self {
            label: label.into(),
            choice,
            answer,
        }
    }

    fn shown(&self) -> MenuEntry {
        MenuEntry {
            label: self.label.clone(),
            unavailable: self.answer.as_ref().err().map(words),
            danger: matches!(self.choice, Choice::Do(Action::Remove) | Choice::RemoveLine),
        }
    }
}

impl CanvasView {
    /// Adds these entries to the menu of an empty spot, before its own.
    pub fn set_commands(&mut self, commands: Vec<Command>) {
        self.commands = commands;
    }

    /// What can be done with this, in the sections of its menu.
    pub(super) fn entries(&self, subject: Subject) -> Vec<Vec<Entry>> {
        let mut sections = match subject {
            Subject::Block(id) => self.block_entries(id),
            Subject::Group(_) => {
                vec![vec![Entry::new("Show its blocks", Choice::Expand, Ok(()))]]
            }
            Subject::Line(id) => vec![self.line_entries(id)],
            Subject::Spot(_) => vec![
                self.commands
                    .iter()
                    .map(|command| {
                        let choice = Choice::Command(command.name);
                        Entry::new(&command.label, choice, command.answer.clone())
                    })
                    .collect(),
                [
                    Some(Entry::new("Find a block…", Choice::Find, Ok(()))),
                    Some(Entry::new("Show all", Choice::ShowAll, Ok(()))),
                    Some(Entry::new("Select all", Choice::SelectAll, Ok(()))),
                    self.may_arrange()
                        .map(|answer| Entry::new("Arrange all", Choice::Arrange, answer)),
                    // With nothing to undo there is no reason worth reading.
                    self.canvas
                        .may_undo()
                        .is_ok()
                        .then(|| Entry::new("Undo", Choice::Undo, Ok(()))),
                ]
                .into_iter()
                .flatten()
                .collect(),
            ],
        };
        sections.retain(|section| !section.is_empty());
        sections
    }

    fn block_entries(&self, id: BlockId) -> Vec<Vec<Entry>> {
        let Some(node) = self.scene.node_for(id) else {
            return Vec::new();
        };
        let offered = |action, label: &str| {
            let answer = self.canvas.offered(id, action)?;
            Some(Entry::new(label, Choice::Do(action), answer))
        };
        let line = offered(Action::ConnectFrom, "Draw a line").and_then(|entry| {
            if entry.answer.is_err() {
                return Some(entry);
            }
            let starts = node.dots.iter().filter(|dot| dot.starts && dot.block == id);
            let mut answers = starts.map(|dot| self.canvas.may_start(dot.block, &dot.port));
            let answer = match answers.next() {
                Some(Err(_)) if answers.any(|answer| answer.is_ok()) => Ok(()),
                Some(first) => first,
                // Ports that never offer a new line do not put one in the menu.
                None => Err(self.refusal_to_start(node)?),
            };
            Some(Entry { answer, ..entry })
        });
        let collapse = |group| {
            let mut groups = self.canvas.groups();
            let label = groups.find_map(|(id, label, _)| (id == group).then_some(label));
            let label = format!("Collapse {}", label.unwrap_or("its group"));
            Entry::new(label, Choice::Collapse(group), Ok(()))
        };
        let commands = self.canvas.commands(id).into_iter().map(|command| {
            Entry::new(
                command.label,
                Choice::BlockCommand(command.name),
                command.answer,
            )
        });
        vec![
            [
                offered(Action::Open, "Open"),
                offered(Action::Change, "Change…"),
                line,
            ]
            .into_iter()
            .flatten()
            .collect(),
            commands.collect(),
            self.canvas.group_of(id).map(collapse).into_iter().collect(),
            offered(Action::Remove, "Remove…").into_iter().collect(),
        ]
    }

    fn line_entries(&self, id: ConnectionId) -> Vec<Entry> {
        if self.canvas.removal_of(id).is_some() {
            let answer = self.canvas.may_keep(id);
            return vec![Entry::new("Keep this line", Choice::KeepLine, answer)];
        }
        let label = match self.canvas.connection_state(id) {
            Some(ConnectionState::Draft) => "Take back this draft",
            _ => "Remove this line…",
        };
        let answer = self.canvas.may_remove(id);
        vec![Entry::new(label, Choice::RemoveLine, answer)]
    }

    /// The menu of what is selected, or of an empty spot in the middle.
    pub(super) fn open_menu_with_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let viewport = self.viewport();
        let middle = point(viewport.x / 2., viewport.y / 2.);
        let line = self
            .selected_line
            .and_then(|id| self.scene.lines.iter().find(|line| line.id == id));
        let block = self.current.or_else(|| self.only_selected());
        let (subject, at) = if let Some(line) = line {
            let along = self
                .scene
                .route(line, &[], |_| Place::default())
                .route
                .along(0.5);
            (Subject::Line(line.id), self.camera.to_view(along))
        } else if let Some(node) = block.and_then(|id| self.scene.node(id)) {
            let below = point(node.area.x, node.area.bottom());
            let subject = if let Some(line) = self.selected_line {
                Subject::Line(line)
            } else {
                self.selected_part
                    .map_or_else(|| Subject::of(node.id), Subject::Block)
            };
            (subject, self.camera.to_view(below))
        } else {
            (Subject::Spot(self.camera.to_canvas(middle)), middle)
        };
        // It opens in view, also for what is not.
        let at = point(at.x.clamp(0., viewport.x), at.y.clamp(0., viewport.y));
        self.open_menu(subject, at, window, cx);
    }

    /// Opens the menu of what is at a place in the viewport, and selects it.
    pub(super) fn open_menu_at(&mut self, at: Place, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.camera.to_canvas(at);
        let subject = if let Some(index) = self.block_at(place) {
            Subject::of(self.scene.nodes[index].id)
        } else if let Some(line) = self.line_at(place) {
            Subject::Line(line)
        } else {
            Subject::Spot(place)
        };
        self.open_menu(subject, at, window, cx);
    }

    fn open_menu(
        &mut self,
        subject: Subject,
        at: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An entry is about this one, so nothing else stays selected.
        let selection = match subject {
            Subject::Block(id) => Some((Some(Item::Block(id)), None)),
            Subject::Group(id) => Some((Some(Item::Group(id)), None)),
            Subject::Line(id) => Some((None, Some(id))),
            Subject::Spot(_) => None,
        };
        if let Some((block, line)) = selection {
            let part = match block {
                Some(Item::Block(id)) if self.canvas.parent(id).is_some() => Some(id),
                _ => None,
            };
            if let Some(part) = part {
                self.select(Some(part), cx);
            } else {
                self.selected_part = None;
                let same = self.selected_line == line && self.selection.iter().copied().eq(block);
                self.current = block;
                self.selection = block.into_iter().collect();
                self.selected_line = line;
                if !same {
                    cx.emit(CanvasEvent::Selected);
                }
            }
        }
        cx.notify();
        let sections = self.entries(subject);
        if let Subject::Block(id) = subject {
            // Its provider may have failed just now, over what was asked here.
            let view = self.canvas.view(id, Zoom::Normal);
            if let Some(BlockView::Failed { refusal, .. }) = view {
                self.refresh(cx);
                self.refuse(refusal);
                return;
            }
        }
        if sections.is_empty() {
            self.refuse(Refusal::new("There is nothing to choose for this."));
            return;
        }
        let shown = sections
            .iter()
            .map(|section| section.iter().map(Entry::shown).collect())
            .collect();
        let choices: Vec<_> = sections
            .into_iter()
            .flatten()
            .map(|entry| entry.choice)
            .collect();
        let node = selection
            .and_then(|(item, _)| item)
            .and_then(|item| self.scene.node(item));
        let name = match (subject, node) {
            (_, Some(node)) => node.visual.label.clone(),
            (Subject::Spot(_), _) => "Canvas".into(),
            _ => "Line".into(),
        };
        let place: Point<Pixels> = self.bounds.origin + point(px(at.x), px(at.y));
        let menu = Menu::open(
            name,
            shown,
            place,
            move |view: &mut Self, index, window, cx| {
                view.close_menu(window, cx);
                view.act(subject, &choices[index], window, cx);
            },
            Self::close_menu,
            window,
            cx,
        );
        self.menu = Some((subject, menu));
    }

    /// The keys work on the canvas again.
    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, menu)) = self.menu.take() {
            // Unless something else was chosen, which closes it as well.
            if menu.has_focus(window, cx) {
                window.focus(&self.focus, cx);
            }
            cx.notify();
        }
    }

    /// Whether what the open menu is about can still be seen.
    pub(super) fn menu_applies(&self) -> bool {
        match &self.menu {
            Some((Subject::Block(id), _)) => self.scene.node_for(*id).is_some(),
            Some((Subject::Group(id), _)) => self.scene.node(Item::Group(*id)).is_some(),
            Some((Subject::Line(id), _)) => {
                self.scene.lines.iter().any(|line| line.id == *id)
                    || self.scene.inner.iter().any(|line| line.0 == *id)
            }
            Some((Subject::Spot(_), _)) | None => true,
        }
    }

    fn act(
        &mut self,
        subject: Subject,
        choice: &Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = None;
        cx.notify();
        match (subject, choice) {
            (Subject::Block(id), Choice::Do(Action::Open)) => self.open(id.into(), cx),
            (Subject::Block(_), Choice::Collapse(group)) => self.fold(*group, true, cx),
            (Subject::Group(id), Choice::Expand) => self.fold(id, false, cx),
            (Subject::Block(id), Choice::Do(Action::ConnectFrom)) => {
                self.select(Some(id), cx);
                self.start_with_keys(cx);
            }
            (Subject::Block(id), Choice::Do(action)) => match self.asked(id, *action) {
                Ok(()) if *action == Action::Change => cx.emit(CanvasEvent::Change(id)),
                Ok(()) => cx.emit(CanvasEvent::Remove(id)),
                Err(refusal) => self.refuse(refusal),
            },
            (Subject::Block(id), Choice::BlockCommand(name)) => {
                let command = self
                    .canvas
                    .action(id, Action::Look)
                    .and_then(|()| self.answer_of(&self.canvas.commands(id), name));
                match command {
                    Ok(()) => cx.emit(CanvasEvent::BlockCommand { name, block: id }),
                    Err(refusal) => self.refuse(refusal),
                }
            }
            (Subject::Line(id), Choice::RemoveLine) => self.remove_line(id, cx),
            (Subject::Line(id), Choice::KeepLine) => self.keep_line(id, cx),
            (Subject::Spot(at), Choice::Command(name)) => {
                match self.answer_of(&self.commands, name) {
                    Ok(()) => cx.emit(CanvasEvent::Command {
                        name,
                        at: BlockPosition { x: at.x, y: at.y },
                    }),
                    Err(refusal) => self.refuse(refusal),
                }
            }
            (_, Choice::Find) => self.find(window, cx),
            (_, Choice::ShowAll) => self.fit(cx),
            (_, Choice::SelectAll) => self.select_all(cx),
            (_, Choice::Arrange) => self.arrange(cx),
            (_, Choice::Undo) => self.undo(cx),
            // The other choices are not in the menu of this subject.
            _ => {}
        }
    }

    fn answer_of(&self, commands: &[Command], name: &str) -> Result<(), Refusal> {
        commands
            .iter()
            .find(|command| command.name == name)
            .map_or_else(
                || Err(Refusal::new("This is no longer possible.")),
                |command| command.answer.clone(),
            )
    }

    /// Takes back a draft, or proposes to remove a line that exists.
    pub(super) fn remove_line(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        if self.canvas.connection_state(id) == Some(&ConnectionState::Draft) {
            match self.update(cx, |canvas| canvas.discard_connection(id)) {
                Ok(()) => {
                    self.say("Draft taken back.");
                    cx.emit(CanvasEvent::Withdrawn);
                    cx.emit(CanvasEvent::Selected);
                }
                Err(refusal) => self.refuse(refusal),
            }
            return;
        }
        let proposed = self
            .canvas
            .may_remove(id)
            .and_then(|()| self.update(cx, |canvas| canvas.draft_removal(id)));
        match proposed {
            Ok(removal) => {
                self.say("Removing this line is a draft now.");
                cx.emit(CanvasEvent::Removing(removal));
            }
            Err(refusal) => self.refuse(refusal),
        }
    }

    fn keep_line(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        let Some((removal, _)) = self.canvas.removal_of(id) else {
            return;
        };
        match self.update(cx, |canvas| canvas.discard_removal(removal)) {
            Ok(()) => {
                self.say("The line stays.");
                cx.emit(CanvasEvent::Withdrawn);
            }
            Err(refusal) => self.refuse(refusal),
        }
    }

    /// The menu is drawn over everything, but only while a gesture is not.
    pub(super) fn may_open_menu(&self) -> bool {
        matches!(self.gesture, Gesture::Idle)
    }
}
