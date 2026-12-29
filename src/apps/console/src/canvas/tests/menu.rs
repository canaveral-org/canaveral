//! The menus, opened and used with the pointer and with the keyboard.

use gpui_kit::{
    point, px,
    test::{TestQueryExt as _, TestWindowExt as _},
    App, Modifiers, Pixels, Point, TestAppContext, Window,
};

use super::{
    super::{menu::Subject, view::CanvasEvent},
    view::{click, keys, right_click, stage, stage_twice, Stage},
    *,
};

fn command(name: &'static str, answer: Result<(), Refusal>) -> Command {
    Command {
        name,
        label: name.into(),
        answer,
    }
}

impl Stage {
    /// The entries of the open menu, with why some cannot be chosen.
    pub(super) fn menu(&self, cx: &App) -> Vec<String> {
        let view = self.view.read(cx);
        let Some((subject, _)) = &view.menu else {
            return Vec::new();
        };
        let entries = view.entries(*subject).into_iter().flatten();
        let words = entries.map(|entry| match entry.answer {
            Ok(()) => entry.label,
            Err(refusal) => format!("{}: {}", entry.label, super::super::view::words(&refusal)),
        });
        words.collect()
    }

    /// A line that exists, from the counter to the readout.
    fn line(&self, cx: &mut App) -> ConnectionId {
        let (start, end) = points();
        self.view.update(cx, |view, cx| {
            view.update(cx, |canvas| canvas.observe_connection(start, end))
                .unwrap()
        })
    }

    fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.view.read(cx).focus.is_focused(window)
    }

    fn removal(&self, line: ConnectionId, cx: &App) -> Option<RemovalState> {
        let removal = self.view.read(cx).canvas().removal_of(line);
        removal.map(|(_, state)| state.clone())
    }

    /// Closes the menu.
    fn press_beside(&self, window: &mut Window, cx: &mut App) {
        let beside = self.on(OTHER_COUNTER, 20., 60., cx);
        click(beside, Modifiers::none(), window, cx);
        assert!(self.menu(cx).is_empty());
    }

    fn middle_of_line(&self, cx: &App) -> Point<Pixels> {
        let from = self.on(COUNTER, 240., 28., cx);
        let to = self.on(READOUT, 0., 28., cx);
        point((from.x + to.x) / 2., (from.y + to.y) / 2.)
    }
}

#[gpui_kit::test]
fn the_menu_of_a_block_has_what_its_provider_offers(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        let refusal = Refusal {
            reason: "This value is locked.".into(),
            requirement: Some("Ask an admin.".into()),
        };
        stage.counter.commands.replace(vec![
            command("Count again", Ok(())),
            command("Reset", Err(refusal.clone())),
        ]);
        let answer = Some((Action::Change, Some(Err(refusal))));
        stage.counter.action_override.replace(answer);
        let at = stage.on(COUNTER, 60., 30., cx);
        right_click(at, window, cx);
        assert_eq!(stage.selection(cx), [COUNTER]);
        assert_eq!(
            stage.menu(cx),
            [
                "Open",
                "Change…: This value is locked. Ask an admin.",
                "Draw a line",
                "Count again",
                "Reset: This value is locked. Ask an admin.",
                "Remove…",
            ]
        );
        let row = window.find_by_label("Change…. This value is locked. Ask an admin.");
        assert!(row.visible());
        assert_eq!(row.disabled(), Some(true));
        assert!(!stage.has_focus(window, cx));
        // The entry below the pointer.
        click(at + point(px(40.), px(18.)), Modifiers::none(), window, cx);
        assert!(stage.menu(cx).is_empty());
        assert!(stage.has_focus(window, cx));

        // Keys pass what cannot be chosen.
        keys(&["m", "down", "down", "down", "enter"], window, cx);
        assert!(stage.has_focus(window, cx));
        keys(&["shift-f10", "up", "enter"], window, cx);
        keys(&["menu", "down", "down", "enter"], window, cx);
        assert_eq!(stage.fits(cx), [true, true]);
        keys(&["escape"], window, cx);

        for (action, label) in [
            (Action::Open, "Open"),
            (Action::Change, "Change…"),
            (Action::ConnectFrom, "Draw a line"),
            (Action::Remove, "Remove…"),
        ] {
            let close = |window: &mut Window, cx: &mut App| {
                stage
                    .view
                    .update(cx, |view, cx| view.close_menu(window, cx));
                window.render_frame(cx);
            };
            close(window, cx);
            stage.counter.action_override.replace(Some((action, None)));
            stage.refresh(cx);
            right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
            assert!(stage.menu(cx).contains(&format!("{label}: Not known yet.")));
            let name = format!("{label}. Not known yet.");
            let row = window.find_by_label(&name);
            assert!(row.visible());
            assert_eq!(row.disabled(), Some(true));
            close(window, cx);

            stage.counter.action_override.take();
            stage.counter.unsupported.set(Some(action));
            stage.refresh(cx);
            right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
            assert!(!stage.menu(cx).iter().any(|entry| entry.starts_with(label)));
            close(window, cx);
            stage.counter.unsupported.set(None);
        }

        right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
        // A line needs a port that it can start at.
        let line = |answer: Option<Result<(), Refusal>>, cx: &mut App| {
            stage.counter.rule_override.replace(Some(answer));
            stage.refresh(cx);
            let mut entries = stage.menu(cx).into_iter();
            entries.find(|entry| entry.starts_with("Draw a line"))
        };
        let refused = line(Some(Err(Refusal::new("Made elsewhere."))), cx);
        assert_eq!(refused.as_deref(), Some("Draw a line: Made elsewhere."));
        assert_eq!(line(None, cx), None);
    });
    let chosen: Vec<_> = events
        .into_iter()
        .filter(|event| *event != CanvasEvent::Selected)
        .collect();
    assert_eq!(
        chosen,
        [
            CanvasEvent::Open(COUNTER),
            CanvasEvent::BlockCommand {
                name: "Count again",
                block: COUNTER
            },
            CanvasEvent::Remove(COUNTER),
        ]
    );
}

#[gpui_kit::test]
fn the_menu_is_about_one_block_and_a_press_beside_it_closes_it(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        keys(&["secondary-a"], window, cx);
        assert_eq!(stage.selection(cx).len(), 3);
        right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
        assert_eq!(stage.selection(cx), [COUNTER]);
        // A second press moves it to another block.
        right_click(stage.on(READOUT, 200., 60., cx), window, cx);
        assert_eq!(stage.selection(cx), [READOUT]);
        assert!(matches!(
            stage.view.read(cx).menu,
            Some((Subject::Block(READOUT), _))
        ));
        let beside = stage.on(OTHER_COUNTER, 20., 60., cx);
        click(beside, Modifiers::none(), window, cx);
        assert!(stage.menu(cx).is_empty());
        assert_eq!(stage.selection(cx), [READOUT]);
        assert!(stage.has_focus(window, cx));
        click(beside, Modifiers::none(), window, cx);
        assert_eq!(stage.selection(cx), [OTHER_COUNTER]);
    });
}

#[gpui_kit::test]
fn escape_closes_only_the_menu(cx: &mut TestAppContext) {
    let first = |stage: &Stage, window: &mut Window, cx: &mut App| {
        right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
        // The arrow keys are for the menu, and so is this.
        keys(&["right", "down", "escape"], window, cx);
        assert_eq!(stage.selection(cx), [COUNTER]);
    };
    stage_twice(cx, first, |stage, window, cx| {
        assert!(stage.menu(cx).is_empty());
        assert_eq!(stage.selection(cx), [COUNTER]);
        assert!(stage.has_focus(window, cx));
        keys(&["right"], window, cx);
        assert_eq!(stage.selection(cx), [READOUT]);
    });
}

#[gpui_kit::test]
fn a_screen_reader_closes_the_menu_and_leaves_the_keys_to_the_canvas(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let choose = |window: &mut Window, cx: &mut App| {
            stage.view.update(cx, |view, cx| {
                view.answer_reader(window, cx, |view, _, cx| view.select(Some(READOUT), cx));
            });
            window.render_frame(cx);
        };
        right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
        choose(window, cx);
        assert!(stage.view.read(cx).menu.is_none());
        assert_eq!(stage.selection(cx), [COUNTER], "as a press beside it");
        assert!(stage.has_focus(window, cx));
        choose(window, cx);
        assert_eq!(stage.selection(cx), [READOUT]);
        keys(&["left"], window, cx);
        assert_eq!(stage.selection(cx), [COUNTER]);

        // An open search closes too, and an old refusal goes away.
        stage.view.update(cx, |view, cx| view.find(window, cx));
        window.render_frame(cx);
        stage
            .view
            .update(cx, |view, _| view.refuse(Refusal::new("Not here.")));
        choose(window, cx);
        assert!(stage.view.read(cx).search.is_none());
        assert_eq!(stage.notice(cx), None);
        assert!(stage.has_focus(window, cx));
        keys(&["left"], window, cx);
        assert_eq!(stage.selection(cx), [COUNTER]);

        // While a line is drawn it changes nothing.
        keys(&["c"], window, cx);
        choose(window, cx);
        assert_eq!(stage.selection(cx), [COUNTER]);
    });
}

#[gpui_kit::test]
fn an_open_menu_asks_again_and_closes_with_its_block(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        let refusal = Refusal::new("No longer allowed.");
        for action in [Action::Remove, Action::Look] {
            stage.counter.action_override.replace(None);
            stage.refresh(cx);
            right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
            let answer = Some((action, Some(Err(refusal.clone()))));
            stage.counter.action_override.replace(answer);
            // The view was not told about the new answer yet.
            keys(&["up", "enter"], window, cx);
            assert_eq!(stage.notice(cx).as_deref(), Some("No longer allowed."));
        }

        stage.counter.action_override.replace(None);
        stage
            .counter
            .commands
            .replace(vec![command("Reset", Ok(()))]);
        stage.refresh(cx);
        right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
        stage.counter.commands.take();
        keys(&["up", "up", "enter"], window, cx);
        let gone = Some("This is no longer possible.");
        assert_eq!(stage.notice(cx).as_deref(), gone);

        right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
        let answer = Some((Action::Look, Some(Err(refusal))));
        stage.counter.action_override.replace(answer);
        stage.refresh(cx);
        window.render_frame(cx);
        assert!(stage.view.read(cx).menu.is_none());
        assert!(stage.has_focus(window, cx));
    });
    assert!(events.iter().all(|event| *event == CanvasEvent::Selected));
}

#[gpui_kit::test]
fn a_provider_that_fails_over_its_menu_shows_that_it_failed(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.counter.panic_in_commands.set(true);
        // The second time the block has failed already.
        for _ in 0..2 {
            window.blur(cx);
            right_click(stage.on(COUNTER, 60., 30., cx), window, cx);
            assert!(stage.menu(cx).is_empty());
            assert!(stage.has_focus(window, cx));
            let failed = "This block's provider failed.";
            assert_eq!(stage.notice(cx).as_deref(), Some(failed));
            let view = stage.view.read(cx);
            let state = view.scene.node(COUNTER).unwrap().visual.state.clone();
            assert_eq!(state.unwrap().tone, Tone::Danger);
        }
        stage.counter.panic_in_commands.set(false);
        right_click(stage.on(OTHER_COUNTER, 60., 30., cx), window, cx);
        assert_eq!(stage.menu(cx).len(), 4);
    });
}

#[gpui_kit::test]
fn the_menu_of_an_empty_spot_has_the_commands_of_the_application(cx: &mut TestAppContext) {
    let mut place = BlockPosition::default();
    let events = stage(cx, |stage, window, cx| {
        stage.view.update(cx, |view, _| {
            let refusal = Refusal::new("There is no room.");
            view.set_commands(vec![command("Add", Ok(())), command("Paste", Err(refusal))]);
        });
        stage.view.update(cx, |view, cx| view.select(None, cx));
        let at = stage.on(READOUT, 60., 220., cx);
        right_click(at, window, cx);
        assert_eq!(
            stage.menu(cx),
            [
                "Add",
                "Paste: There is no room.",
                "Find a block…",
                "Show all",
                "Select all",
                "Arrange all",
            ]
        );
        keys(&["down", "enter"], window, cx);
        place = BlockPosition { x: 460., y: 220. };

        // Without a selection the keys open it as well.
        keys(&["m", "up", "up", "enter"], window, cx);
        assert_eq!(stage.selection(cx).len(), 3);
        stage.view.update(cx, |view, cx| view.select(None, cx));
        stage.view.update(cx, |view, cx| view.zoom_to(0.5, cx));
        keys(&["m", "down", "down", "down", "enter"], window, cx);
        assert_eq!(stage.view.read(cx).camera.zoom, 1.);

        stage
            .view
            .update(cx, |view, cx| view.select(Some(COUNTER), cx));
        keys(&["alt-down", "escape", "m", "up", "enter"], window, cx);
        assert_eq!(stage.position(COUNTER, cx), (0., 0.));
    });
    let added = events.iter().find_map(|event| match event {
        CanvasEvent::Command { name: "Add", at } => Some(*at),
        _ => None,
    });
    let added = added.expect("the command was chosen");
    assert!((added.x - place.x).abs() < 0.5 && (added.y - place.y).abs() < 0.5);
}

#[gpui_kit::test]
fn removing_a_line_is_a_draft_that_can_be_taken_back(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        let line = stage.line(cx);
        window.render_frame(cx);
        let state = |cx: &App| stage.view.read(cx).scene.lines[0].drawn.clone();
        assert_eq!(state(cx), ConnectionState::Real);

        // With the pointer, from its menu.
        right_click(stage.middle_of_line(cx), window, cx);
        assert_eq!(stage.menu(cx), ["Remove this line…"]);
        keys(&["down", "enter"], window, cx);
        assert_eq!(stage.removal(line, cx), Some(RemovalState::Draft));
        assert_eq!(state(cx), ConnectionState::Draft);
        right_click(stage.middle_of_line(cx), window, cx);
        assert_eq!(stage.menu(cx), ["Keep this line"]);
        keys(&["down", "enter"], window, cx);
        assert_eq!(stage.removal(line, cx), None);

        // With the keyboard.
        keys(&["escape", "l", "delete"], window, cx);
        assert_eq!(stage.removal(line, cx), Some(RemovalState::Draft));
        keys(&["delete"], window, cx);
        let twice = "This connection already has a pending removal.";
        assert_eq!(stage.notice(cx).as_deref(), Some(twice));
        keys(&["l"], window, cx);
        let words = "Line from Counter 1 to Readout, to be removed";
        assert_eq!(stage.view.read(cx).read_out(), words);
        keys(&["secondary-z"], window, cx);
        assert_eq!(stage.removal(line, cx), None);
        assert!(stage.counter.removal.borrow().is_none());

        // A refusal says why, and nothing is proposed.
        let refusal = Refusal::new("Ask an admin.");
        let answer = Some((Action::Disconnect, Some(Err(refusal))));
        stage.readout.action_override.replace(answer);
        keys(&["m"], window, cx);
        assert_eq!(stage.menu(cx), ["Remove this line…: Ask an admin."]);
        stage.press_beside(window, cx);
        keys(&["delete"], window, cx);
        assert_eq!(stage.notice(cx).as_deref(), Some("Ask an admin."));
        assert_eq!(stage.removal(line, cx), None);
        stage.readout.action_override.replace(None);

        // While it is on its way it can neither be kept nor undone.
        keys(&["delete"], window, cx);
        let removal = stage.view.read(cx).canvas().removal_of(line).unwrap().0;
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| canvas.submit_removal(removal))
                .unwrap();
        });
        assert_eq!(state(cx), ConnectionState::Busy);
        keys(&["m"], window, cx);
        let busy = "This line is still being removed.";
        assert_eq!(stage.menu(cx), [format!("Keep this line: {busy}")]);
        stage.press_beside(window, cx);
        keys(&["secondary-z"], window, cx);
        assert_eq!(stage.notice(cx).as_deref(), Some(busy));

        // It failed, so the line stays and says why.
        let (submission, _) = stage.counter.removal.borrow().unwrap();
        stage.view.update(cx, |view, cx| {
            let failure = Refusal::new("The other side is away.");
            view.update(cx, |canvas| canvas.finish_removal(submission, Err(failure)))
                .unwrap();
        });
        window.render_frame(cx);
        let away = Some("The other side is away.");
        assert_eq!(stage.notice(cx).as_deref(), away);
        assert_eq!(state(cx), ConnectionState::Real);
    });
    let told: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            CanvasEvent::Removing(_) => Some("removing"),
            CanvasEvent::Withdrawn => Some("withdrawn"),
            CanvasEvent::Drafted(_) => Some("drafted"),
            _ => None,
        })
        .collect();
    assert_eq!(
        told,
        ["removing", "withdrawn", "removing", "withdrawn", "removing"]
    );
}

#[gpui_kit::test]
fn a_drawn_line_is_taken_back_from_its_menu(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        let (start, end) = points();
        for undo in [false, true] {
            stage.view.update(cx, |view, cx| {
                view.update(cx, |canvas| {
                    canvas.draft_connection(start.clone(), end.clone())
                })
                .unwrap();
            });
            window.render_frame(cx);
            if undo {
                keys(&["secondary-z"], window, cx);
            } else {
                right_click(stage.middle_of_line(cx), window, cx);
                assert_eq!(stage.menu(cx), ["Take back this draft"]);
                keys(&["down", "enter"], window, cx);
            }
            assert!(stage.drafts(cx).is_empty());
            assert!(stage.view.read(cx).selected_line.is_none());
        }
    });
    let withdrawn = events
        .iter()
        .filter(|event| **event == CanvasEvent::Withdrawn);
    assert_eq!(withdrawn.count(), 2);
}
