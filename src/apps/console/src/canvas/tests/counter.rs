//! Example provider. Register its descriptor and implementation together.

use super::super::{
    Action, BlockColor, BlockId, BlockKind, BlockRow, BlockState, BlockVisual, Command,
    ConnectionRequest, Direction, Port, PortType, Provider, Refusal, Registry, RemovalSubmissionId,
    Rgb, Side, SubmissionId, Tone, Zoom,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

pub(super) const KIND: &str = "counter";
pub(super) const OUTPUT: &str = "total";
pub(super) const OTHER_OUTPUT: &str = "label";

type Answer = Option<Result<(), Refusal>>;
type Submission = (SubmissionId, BlockId, &'static str, PortType);

#[derive(Default)]
pub(super) struct CounterState {
    pub(super) unsupported: Cell<Option<Action>>,
    pub(super) action_override: RefCell<Option<(Action, Answer)>>,
    pub(super) rule_override: RefCell<Option<Answer>>,
    /// The answer for one port, before that for all of them.
    pub(super) port_override: RefCell<Option<(&'static str, Answer)>>,
    pub(super) submissions: RefCell<Vec<Submission>>,
    pub(super) removal: RefCell<Option<(RemovalSubmissionId, Submission)>>,
    pub(super) commands: RefCell<Vec<Command>>,
    pub(super) panic_in_commands: Cell<bool>,
}

pub(super) struct Counter(Rc<CounterState>);

pub(super) fn register(registry: &mut Registry) -> Rc<CounterState> {
    let state = Rc::new(CounterState::default());
    registry
        .register(
            BlockKind {
                name: KIND,
                icon: "icons/asterisk.svg",
                color: BlockColor::Fixed {
                    light: Rgb(0x002b_5fb0),
                    dark: Rgb(0x007f_b0f5),
                },
                ports: &[
                    Port {
                        name: OUTPUT,
                        side: Side::Right,
                        kind: PortType("number"),
                        direction: Direction::Output,
                        capacity: None,
                    },
                    Port {
                        name: OTHER_OUTPUT,
                        side: Side::Right,
                        kind: PortType("text"),
                        direction: Direction::Output,
                        capacity: None,
                    },
                ],
            },
            Counter(Rc::clone(&state)),
        )
        .unwrap();
    state
}

impl Provider for Counter {
    fn visual(&self, block: BlockId, zoom: Zoom) -> BlockVisual {
        BlockVisual {
            label: format!("Counter {}", block.0),
            detail: (zoom == Zoom::Normal).then(|| "Counting".into()),
            rows: vec![BlockRow::Chart(
                (0..32)
                    .map(|step| {
                        let step = (step + block.0 * 5) as f32;
                        (step * 0.35).sin() + (step * 0.9).cos() * 0.4
                    })
                    .collect(),
            )],
            state: Some(BlockState {
                tone: Tone::Active,
                text: "Counting now".into(),
            }),
            indicators: (0..block.0 % 4)
                .map(|indicator| match indicator {
                    2 => Tone::Busy,
                    _ => Tone::Active,
                })
                .collect(),
            draft: false,
            ..Default::default()
        }
    }

    fn offers(&self, _: BlockId, action: Action) -> bool {
        self.0.unsupported.get() != Some(action)
    }

    fn action(&self, _: BlockId, action: Action) -> Answer {
        match self.0.action_override.borrow().as_ref() {
            Some((target, answer)) if *target == action => answer.clone(),
            _ => Some(Ok(())),
        }
    }

    fn commands(&self, _: BlockId) -> Vec<Command> {
        assert!(!self.0.panic_in_commands.get(), "the provider failed");
        self.0.commands.borrow().clone()
    }

    fn connection(&self, _: BlockId, port: &Port, _: PortType) -> Answer {
        if let Some((name, answer)) = self.0.port_override.borrow().as_ref() {
            if *name == port.name {
                return answer.clone();
            }
        }
        self.0
            .rule_override
            .borrow()
            .clone()
            .unwrap_or(Some(Ok(())))
    }

    fn submit_connection(&self, request: ConnectionRequest<'_>) -> Result<(), Refusal> {
        self.0.submissions.borrow_mut().push(submission(&request));
        Ok(())
    }

    fn submit_removal(
        &self,
        id: RemovalSubmissionId,
        line: ConnectionRequest<'_>,
    ) -> Result<(), Refusal> {
        self.0.removal.replace(Some((id, submission(&line))));
        Ok(())
    }
}

fn submission(request: &ConnectionRequest<'_>) -> Submission {
    (
        request.id,
        request.block,
        request.port.name,
        request.peer_type,
    )
}
