use super::*;

#[test]
fn applied_connection_undo_dispatches_only_after_approval_to_its_original_provider() {
    for reverse in [false, true] {
        let (mut canvas, counter, readout) = fixture();
        let (start, end) = points();
        let (start, end) = if reverse { (end, start) } else { (start, end) };
        let line = canvas.draft_connection(start.clone(), end.clone()).unwrap();
        assert!(canvas.draft_removal(line).is_err());
        canvas.submit_connection(line).unwrap();
        assert!(canvas.draft_removal(line).is_err());
        let original = if reverse {
            readout.submission.borrow().unwrap()
        } else {
            counter.submissions.borrow()[0].0
        };
        canvas.finish_connection(original, Ok(())).unwrap();

        let canceled = canvas.draft_removal(line).unwrap();
        assert_eq!(canvas.removal_state(canceled), Some(&RemovalState::Draft));
        assert!(canvas.draft_removal(line).is_err());
        canvas.discard_removal(canceled).unwrap();
        assert!(canvas.submit_removal(canceled).is_err());
        let draft = canvas.draft_removal(line).unwrap();
        assert_ne!(draft, canceled);
        assert!(counter.removal.borrow().is_none());
        assert!(readout.removal.borrow().is_none());
        assert_eq!(canvas.connection_state(line), Some(&ConnectionState::Real));

        canvas.submit_removal(draft).unwrap();
        assert_eq!(canvas.removal_state(draft), Some(&RemovalState::Busy));
        assert!(canvas.submit_removal(draft).is_err());
        assert!(canvas.discard_removal(draft).is_err());
        assert!(canvas.draft_removal(line).is_err());
        let (owner, other) = if reverse {
            (&readout.removal, &counter.removal)
        } else {
            (&counter.removal, &readout.removal)
        };
        assert!(other.borrow().is_none());
        let (submission, previous) = owner.borrow().unwrap();
        let (block, port) = if reverse {
            (READOUT, readout::INPUT)
        } else {
            (COUNTER, counter::OUTPUT)
        };
        assert_eq!(previous, (original, block, port, PortType("number")));
        assert_eq!(canvas.connection_state(line), Some(&ConnectionState::Real));
        assert!(canvas.check_connection(&start, &end).is_err());
        canvas.finish_removal(submission, Ok(())).unwrap();
        assert_eq!(canvas.connection_state(line), None);
        assert_eq!(canvas.removal_state(draft), None);
        assert!(canvas.finish_removal(submission, Ok(())).is_err());
        assert!(canvas.check_connection(&start, &end).is_ok());
    }
}

#[test]
fn changed_removal_permissions_and_provider_failure_keep_applied_line() {
    let (mut canvas, counter, readout) = fixture();
    let (start, end) = points();
    let line = canvas.draft_connection(start, end).unwrap();
    canvas.submit_connection(line).unwrap();
    canvas
        .finish_connection(counter.submissions.borrow()[0].0, Ok(()))
        .unwrap();
    counter
        .action_override
        .replace(Some((Action::Disconnect, None)));
    assert!(canvas.draft_removal(line).is_err());
    counter.action_override.replace(None);

    let draft = canvas.draft_removal(line).unwrap();
    let refusal = Refusal {
        reason: "Removal is disabled.".into(),
        requirement: Some("Ask for access.".into()),
    };
    readout
        .action_override
        .replace(Some((Action::Disconnect, Some(Err(refusal.clone())))));
    assert_eq!(canvas.submit_removal(draft), Err(refusal.clone()));
    assert_eq!(
        canvas.removal_state(draft),
        Some(&RemovalState::Failed(refusal))
    );
    assert!(counter.removal.borrow().is_none());
    assert!(readout.removal.borrow().is_none());
    assert_eq!(canvas.connection_state(line), Some(&ConnectionState::Real));
    canvas.discard_removal(draft).unwrap();

    readout.action_override.replace(None);
    let retry = canvas.draft_removal(line).unwrap();
    canvas.submit_removal(retry).unwrap();
    let (submission, _) = counter.removal.borrow().unwrap();
    let failure = Refusal::new("The provider refused removal.");
    canvas
        .finish_removal(submission, Err(failure.clone()))
        .unwrap();
    assert_eq!(
        canvas.removal_state(retry),
        Some(&RemovalState::Failed(failure))
    );
    assert!(canvas.finish_removal(submission, Ok(())).is_err());
    assert_eq!(canvas.connection_state(line), Some(&ConnectionState::Real));
    assert_eq!(canvas.visible_connections().count(), 1);
}

#[test]
fn undo_goes_back_through_moves_lines_and_removals_in_order() {
    let (mut canvas, counter, _) = fixture();
    let (start, end) = points();
    let place = BlockPosition { x: 10., y: 20. };
    canvas.move_block(COUNTER, place).unwrap();
    let line = canvas.draft_connection(start.clone(), end.clone()).unwrap();
    canvas.submit_connection(line).unwrap();
    let busy = canvas.undo().unwrap_err();
    assert_eq!(busy.reason, "This line is still being connected.");
    let submission = counter.submissions.borrow()[0].0;
    canvas.finish_connection(submission, Ok(())).unwrap();

    // An applied removal comes back as a draft of the line.
    let removal = canvas.draft_removal(line).unwrap();
    canvas.submit_removal(removal).unwrap();
    assert!(canvas.undo().is_err());
    let (submission, _) = counter.removal.borrow().unwrap();
    canvas.finish_removal(submission, Ok(())).unwrap();
    let Ok(Undone::Drafted(again)) = canvas.undo() else {
        panic!("the line is not proposed again");
    };
    assert_ne!(again, line);
    assert_eq!(
        canvas.connection_state(again),
        Some(&ConnectionState::Draft)
    );
    // The line itself is gone, so the move is next.
    assert_eq!(canvas.undo(), Ok(Undone::Moved(vec![COUNTER])));
    assert_eq!(canvas.undo(), Ok(Undone::Nothing));
    canvas.discard_connection(again).unwrap();

    // An applied line comes back as a draft of its removal.
    let line = canvas.draft_connection(start.clone(), end.clone()).unwrap();
    canvas.submit_connection(line).unwrap();
    let submission = counter.submissions.borrow()[1].0;
    canvas.finish_connection(submission, Ok(())).unwrap();
    let Ok(Undone::Removing(removal)) = canvas.undo() else {
        panic!("removing the line is not proposed");
    };
    assert_eq!(canvas.removal_state(removal), Some(&RemovalState::Draft));
    assert_eq!(
        canvas.removals().collect::<Vec<_>>(),
        [(removal, line, &RemovalState::Draft)]
    );
    canvas.discard_removal(removal).unwrap();

    // What someone else did is not undone here.
    let removal = canvas.draft_removal(line).unwrap();
    canvas.forget_connection(line).unwrap();
    assert_eq!(canvas.removal_state(removal), None);
    assert_eq!(canvas.undo(), Ok(Undone::Nothing));
    let line = canvas
        .observe_connection(start.clone(), end.clone())
        .unwrap();
    let removal = canvas.draft_removal(line).unwrap();
    canvas.submit_removal(removal).unwrap();
    canvas.forget_connection(line).unwrap();
    canvas.observe_connection(start, end).unwrap();
    assert_eq!(canvas.undo(), Ok(Undone::Nothing));
    assert_eq!(canvas.visible_connections().count(), 1);

    // Nor is a removal left once one of its blocks is gone.
    let line = canvas.visible_connections().next().unwrap().0;
    canvas.draft_removal(line).unwrap();
    canvas.forget_block(READOUT).unwrap();
    assert_eq!(canvas.undo(), Ok(Undone::Nothing));
}

#[test]
fn a_removal_that_did_not_happen_is_not_undone() {
    let (mut canvas, counter, _) = fixture();
    let (start, end) = points();
    let line = canvas
        .observe_connection(start.clone(), end.clone())
        .unwrap();
    let place = BlockPosition { x: 10., y: 20. };
    canvas.move_block(COUNTER, place).unwrap();

    // It was kept, and then someone else removed the line.
    let kept = canvas.draft_removal(line).unwrap();
    canvas.discard_removal(kept).unwrap();
    canvas.forget_connection(line).unwrap();
    assert_eq!(canvas.undo(), Ok(Undone::Moved(vec![COUNTER])));
    assert_eq!(canvas.undo(), Ok(Undone::Nothing));

    // It was kept once, failed once and then worked, which is one step.
    let line = canvas.observe_connection(start, end).unwrap();
    let kept = canvas.draft_removal(line).unwrap();
    canvas.discard_removal(kept).unwrap();
    for result in [Err(Refusal::new("Try again.")), Ok(())] {
        let removal = canvas.draft_removal(line).unwrap();
        canvas.submit_removal(removal).unwrap();
        let (submission, _) = counter.removal.borrow().unwrap();
        canvas.finish_removal(submission, result).unwrap();
    }
    assert_eq!(canvas.removals().count(), 0);
    let Ok(Undone::Drafted(again)) = canvas.undo() else {
        panic!("the line is not proposed again");
    };
    canvas.discard_connection(again).unwrap();
    assert_eq!(canvas.undo(), Ok(Undone::Nothing));
    assert_eq!(canvas.visible_connections().count(), 0);
}

#[test]
fn a_line_is_removed_and_a_block_is_removed_by_their_own_answers() {
    let (mut canvas, counter, _) = fixture();
    let (start, end) = points();
    let line = canvas.observe_connection(start, end).unwrap();
    counter
        .action_override
        .replace(Some((Action::Remove, None)));
    let removal = canvas.draft_removal(line).unwrap();
    canvas.discard_removal(removal).unwrap();
    counter
        .action_override
        .replace(Some((Action::Disconnect, None)));
    assert_eq!(canvas.action(COUNTER, Action::Remove), Ok(()));
    assert!(canvas.draft_removal(line).is_err());
}
