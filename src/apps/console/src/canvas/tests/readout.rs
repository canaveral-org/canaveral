//! A second provider consuming the shared number port type.

use super::super::{
    Action, BlockColor, BlockId, BlockKind, BlockRow, BlockState, BlockVisual, ConnectionRequest,
    Direction, Port, PortType, Provider, Refusal, Registry, RemovalSubmissionId, Rgb, Side,
    SubmissionId, Tone, Zoom,
};
use std::{
    cell::{Cell, RefCell},
    num::NonZeroUsize,
    rc::Rc,
};

pub(super) const KIND: &str = "readout";
pub(super) const INPUT: &str = "value";
pub(super) const MULTIPLE_INPUT: &str = "values";
const PORTS: &[Port] = &[
    Port {
        name: INPUT,
        side: Side::Left,
        kind: PortType("number"),
        direction: Direction::Input,
        capacity: NonZeroUsize::new(1),
    },
    Port {
        name: MULTIPLE_INPUT,
        side: Side::Left,
        kind: PortType("number"),
        direction: Direction::Input,
        capacity: None,
    },
];

type Submission = (SubmissionId, BlockId, &'static str, PortType);
type Answer = Option<Result<(), Refusal>>;

#[derive(Default)]
pub(super) struct ReadoutState {
    pub(super) rule_override: RefCell<Option<Answer>>,
    /// The answer for one port, before that for all of them.
    pub(super) port_override: RefCell<Option<(&'static str, Answer)>>,
    pub(super) unsupported: Cell<Option<Action>>,
    pub(super) action_override: RefCell<Option<(Action, Answer)>>,
    pub(super) removal: RefCell<Option<(RemovalSubmissionId, Submission)>>,
    pub(super) submission: RefCell<Option<SubmissionId>>,
    pub(super) panic_in_overview: Cell<bool>,
    pub(super) warning: Cell<bool>,
    pub(super) state: RefCell<Option<BlockState>>,
    pub(super) indicators: Cell<usize>,
}

struct Readout(Rc<ReadoutState>);

pub(super) fn register(registry: &mut Registry) -> Rc<ReadoutState> {
    let state = Rc::new(ReadoutState::default());
    registry
        .register(
            BlockKind {
                name: KIND,
                icon: "icons/chart-pie.svg",
                color: BlockColor::Fixed {
                    light: Rgb(0x0099_500f),
                    dark: Rgb(0x00ed_a06a),
                },
                ports: PORTS,
            },
            Readout(Rc::clone(&state)),
        )
        .unwrap();
    state
}

impl Provider for Readout {
    fn visual(&self, _: BlockId, zoom: Zoom) -> BlockVisual {
        assert!(
            zoom != Zoom::Overview || !self.0.panic_in_overview.get(),
            "readout visual failed at overview zoom"
        );
        BlockVisual {
            label: "Readout".into(),
            detail: None,
            rows: vec![
                BlockRow::Text {
                    name: "Highest".into(),
                    value: "1,204".into(),
                },
                BlockRow::Meter {
                    name: "Full".into(),
                    value: "72%".into(),
                    share: 0.72,
                },
            ],
            state: self.0.state.borrow().clone().or_else(|| {
                self.0.warning.get().then(|| BlockState {
                    tone: Tone::Warning,
                    text: "Almost full".into(),
                })
            }),
            indicators: vec![Tone::Active; self.0.indicators.get()],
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
        self.0.submission.replace(Some(request.id));
        Ok(())
    }

    fn submit_removal(
        &self,
        id: RemovalSubmissionId,
        line: ConnectionRequest<'_>,
    ) -> Result<(), Refusal> {
        let described = (line.id, line.block, line.port.name, line.peer_type);
        self.0.removal.replace(Some((id, described)));
        Ok(())
    }
}
