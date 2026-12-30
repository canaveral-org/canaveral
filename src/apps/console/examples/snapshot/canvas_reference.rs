//! The four cards from the design, shown beside the live project panel and bar.

use std::collections::BTreeMap;

use canaveral_console::{
    canvas::{
        Action, BlockChange, BlockColor, BlockFooter, BlockId, BlockKind, BlockPosition,
        BlockState, BlockVisual, Canvas, Direction, Endpoint, Port, PortType, Provider, Refusal,
        Registry, Side, Tone, Zoom,
    },
    model::look::Kind,
};

struct Reference(BTreeMap<BlockId, BlockVisual>);

impl Provider for Reference {
    fn visual(&self, block: BlockId, _zoom: Zoom) -> BlockVisual {
        self.0[&block].clone()
    }

    fn action(&self, _: BlockId, action: Action) -> Option<Result<(), Refusal>> {
        (action == Action::Look).then_some(Ok(()))
    }
}

const DATA: PortType = PortType("dependency");
const IN: Port = Port {
    name: "used by",
    side: Side::Left,
    kind: DATA,
    direction: Direction::Input,
    capacity: None,
};
const OUT: Port = Port {
    name: "uses",
    side: Side::Right,
    direction: Direction::Output,
    ..IN
};
const DOWN: Port = Port {
    name: "sends to",
    side: Side::Bottom,
    ..OUT
};
const UP: Port = Port {
    name: "receives",
    side: Side::Top,
    ..IN
};

fn block(
    label: &str,
    detail: &str,
    state: (&str, Tone),
    volume: Option<(&str, u32)>,
) -> BlockVisual {
    let mut visual = BlockVisual {
        label: label.into(),
        detail: Some(detail.into()),
        state: Some(BlockState {
            text: state.0.into(),
            tone: state.1,
        }),
        ..Default::default()
    };
    if let Some((label, used)) = volume {
        visual.decorate().footer.push(BlockFooter {
            icon: Some("icons/hard-drive.svg"),
            label: label.into(),
            value: format!("{used}% used"),
            fill: Some(used as f32 / 100.),
            ..Default::default()
        });
    }
    visual
}

pub(super) fn graph(web: BlockId, broken: bool) -> Canvas {
    let [mailer, api, orders] = [
        BlockId(u64::MAX - 2),
        BlockId(u64::MAX - 1),
        BlockId(u64::MAX),
    ];
    let mut planned = block("api", "api.example.com", ("Healthy", Tone::Active), None);
    planned.decorate().change = Some(BlockChange {
        label: "Waiting for you".into(),
        icon: "icons/pencil.svg",
    });
    let mut registry = Registry::default();
    registry
        .register(
            BlockKind {
                name: "service",
                icon: "icons/box.svg",
                color: BlockColor::Kind(Kind::Service),
                ports: &[UP, OUT, DOWN],
            },
            Reference(BTreeMap::from([
                (
                    web,
                    block(
                        "web",
                        "shop.example.com",
                        if broken {
                            ("Keeps stopping", Tone::Danger)
                        } else {
                            ("3 of 3 healthy", Tone::Active)
                        },
                        Some(("web-data", 23)),
                    ),
                ),
                (
                    mailer,
                    block(
                        "mailer",
                        "example/mailer:4.1",
                        ("Keeps stopping", Tone::Danger),
                        None,
                    ),
                ),
                (api, planned),
            ])),
        )
        .unwrap();
    registry
        .register(
            BlockKind {
                name: "database",
                icon: "icons/database.svg",
                color: BlockColor::Kind(Kind::Database),
                ports: &[IN],
            },
            Reference(BTreeMap::from([(
                orders,
                block(
                    "orders",
                    "PostgreSQL 18",
                    ("Healthy", Tone::Active),
                    Some(("orders-data", 38)),
                ),
            )])),
        )
        .unwrap();
    let mut canvas = Canvas::new(registry);
    for (id, kind, x, y) in [
        (web, "service", 0., 0.),
        (mailer, "service", 240., 0.),
        (api, "service", 0., 176.),
        (orders, "database", 240., 176.),
    ] {
        canvas
            .observe_block_at(id, kind, BlockPosition { x, y })
            .unwrap();
    }
    // The design models traffic between services, which the API does not
    // currently report. An observed fixture line exercises the real painter.
    let tip = |block, port: Port| Endpoint {
        block,
        port: port.name.into(),
    };
    canvas
        .observe_connection(tip(web, DOWN), tip(api, UP))
        .unwrap();
    canvas
        .observe_connection(tip(api, OUT), tip(orders, IN))
        .unwrap();
    canvas
}
