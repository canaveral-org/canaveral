//! One node, reached from the Nodes screen: every field of it, its capacity,
//! and the changes an operator can make to it.

use canaveral_sdk::types::{Id, Node, NodeUsage, OrganisationListItem};
use gpui_kit::{
    div, prelude::FluentBuilder as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit,
    model::{
        format,
        forms::{self, BudgetForm},
        text::nodes::{self as words, Names},
    },
};

use super::change_dialog::{self, Change, ChangeDialog, FieldSpec};

/// The reads, made once an operator is signed in.
struct Reads {
    node: Entity<Live<Node>>,
    usage: Entity<Live<NodeUsage>>,
    /// The names behind the IDs that a node's record has.
    nodes: Entity<Live<Vec<Node>>>,
    organisations: Entity<Live<Vec<OrganisationListItem>>>,
    _observing: [Subscription; 4],
}

pub struct NodeScreen {
    session: Entity<Session>,
    id: Id,
    reads: Option<Reads>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _session: Subscription,
}

fn field(id: &'static str, label: &'static str, value: String) -> FieldSpec {
    FieldSpec {
        id,
        label,
        secret: false,
        value,
    }
}

impl NodeScreen {
    pub fn new(id: Id, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |this, _, cx| {
            this.start(cx);
            cx.notify();
        });
        let mut this = Self {
            session,
            id,
            reads: None,
            dialog: None,
            _session: observing,
        };
        this.start(cx);
        this
    }

    /// Starts reading once an operator is signed in, as the Nodes screen does.
    fn start(&mut self, cx: &mut Context<Self>) {
        let operator = match self.session.read(cx).state().me() {
            Some(me) => me.account.operator,
            None => return,
        };
        if !operator {
            self.reads = None;
            return;
        }
        if self.reads.is_some() {
            return;
        }
        let node = live::node(self.id, cx);
        let usage = live::node_usage(self.id, cx);
        let nodes = live::nodes(cx);
        let organisations = live::organisations(cx);
        self.reads = Some(Reads {
            _observing: [
                cx.observe(&node, |_, _, cx| cx.notify()),
                cx.observe(&usage, |_, _, cx| cx.notify()),
                cx.observe(&nodes, |_, _, cx| cx.notify()),
                cx.observe(&organisations, |_, _, cx| cx.notify()),
            ],
            node,
            usage,
            nodes,
            organisations,
        });
    }

    pub fn node(&self) -> Option<&Entity<Live<Node>>> {
        self.reads.as_ref().map(|reads| &reads.node)
    }

    pub fn usage(&self) -> Option<&Entity<Live<NodeUsage>>> {
        self.reads.as_ref().map(|reads| &reads.usage)
    }

    /// The change dialog, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    fn open(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog =
            Some(change_dialog::open_versioned(change, Default::default(), window, cx).downgrade());
    }

    /// Opens the dialog that edits the node's name, roles and budgets. It
    /// starts with what the node has.
    pub fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(live), Some(usage)) = (self.node().cloned(), self.usage().cloned()) else {
            return;
        };
        let Some(node) = live.read(cx).state().loaded().cloned() else {
            return;
        };
        let entry = |pick: fn(&Node) -> String| pick(&node);
        let change = Change {
            title: words::EDIT_TITLE,
            intro: words::EDIT_INTRO,
            fields: vec![
                field("node-name", words::NAME, entry(|node| node.name.clone())),
                field(
                    "node-roles",
                    words::ROLES,
                    entry(|node| forms::roles_entry(&node.cluster.roles)),
                ),
                field(
                    "node-permanent",
                    words::PERMANENT,
                    entry(|node| forms::amounts_entry(&node.cluster.budgets.permanent)),
                ),
                field(
                    "node-ephemeral",
                    words::EPHEMERAL,
                    entry(|node| forms::amounts_entry(&node.cluster.budgets.ephemeral)),
                ),
                field(
                    "node-headroom",
                    words::HEADROOM,
                    entry(|node| forms::amounts_entry(&node.cluster.budgets.headroom)),
                ),
            ],
            submit: words::SAVE,
            send: Box::new(move |values, cx| {
                let budgets = BudgetForm {
                    permanent: &values[2],
                    ephemeral: &values[3],
                    headroom: &values[4],
                };
                api::edit_node(&live, &usage, &node, &values[0], &values[1], &budgets, cx)
            }),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.open(change, window, cx);
    }

    /// Opens the dialog that replaces the node's public identity. It starts
    /// with the node's current key and endpoints.
    pub fn rotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.node().cloned() else {
            return;
        };
        let Some(node) = live.read(cx).state().loaded() else {
            return;
        };
        let (id, version) = (node.id, node.version);
        let identity = &node.cluster.identity;
        let change = Change {
            title: words::ROTATE_TITLE,
            intro: words::ROTATE_INTRO,
            fields: vec![
                field(
                    "mesh-key",
                    words::MESH_KEY,
                    identity.mesh_public_key.clone(),
                ),
                field("endpoints", words::ENDPOINTS, identity.endpoints.join(", ")),
            ],
            submit: words::ROTATE_SUBMIT,
            send: Box::new(move |values, cx| {
                api::rotate_identity(&live, id, version, &values[0], &values[1], cx)
            }),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.open(change, window, cx);
    }

    /// Opens the dialog that removes the node, with its reservations where
    /// `force`.
    pub fn remove(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.node().cloned() else {
            return;
        };
        let Some(node) = live.read(cx).state().loaded() else {
            return;
        };
        let (id, version) = (node.id, node.version);
        let (title, intro, submit) = if force {
            (
                words::FORCE_REMOVE_TITLE,
                words::FORCE_REMOVE_INTRO,
                words::FORCE_REMOVE,
            )
        } else {
            (words::REMOVE_TITLE, words::REMOVE_INTRO, words::REMOVE)
        };
        let change = Change {
            title,
            intro,
            fields: Vec::new(),
            submit,
            send: Box::new(move |_, cx| api::remove_node(&live, id, version, force, cx)),
            describe: change_dialog::describe,
            clear_on_refusal: false,
        };
        self.open(change, window, cx);
    }
}

impl Render for NodeScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me() else {
            return super::signed_out(&self.session, cx);
        };
        let operator = me.account.operator;
        let Some(reads) = self.reads.as_ref().filter(|_| operator) else {
            return kit::paragraphs("operator-only", words::operator_only(), cx).into_any_element();
        };
        let node = reads.node.clone();
        let nodes = super::nodes::names(&reads.nodes, cx);
        let organisations: Names = reads
            .organisations
            .read(cx)
            .state()
            .loaded()
            .into_iter()
            .flatten()
            .map(|organisation| (organisation.id, organisation.name.clone()))
            .collect();
        let details = kit::live(
            "node-data",
            reads.node.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING_NODE,
                empty: Vec::new(),
            },
            move |_, _, cx| node.update(cx, |live, cx| live.reload(cx)),
            |node| {
                let now = format::now();
                let problems = words::problems(node, now);
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .when(!problems.is_empty(), |this| {
                        this.child(kit::problems("problems", problems, cx))
                    })
                    .child(kit::row(
                        "node-actions",
                        vec![
                            kit::action(
                                "edit",
                                words::EDIT,
                                None,
                                true,
                                cx.listener(|this, _, window, cx| this.edit(window, cx)),
                            )
                            .into_any_element(),
                            kit::action(
                                "rotate",
                                words::ROTATE,
                                None,
                                true,
                                cx.listener(|this, _, window, cx| this.rotate(window, cx)),
                            )
                            .into_any_element(),
                        ],
                    ))
                    .child(kit::fields(
                        "node-fields",
                        words::summary(node, &organisations, now),
                        cx,
                    ))
                    .into_any_element()
            },
            cx,
        );
        let parts = reads.node.read(cx).state().loaded().map(|node| {
            words::parts(node, &nodes)
                .map(|part| {
                    let fields = kit::fields("fields", part.fields, cx);
                    kit::section(part.id, part.title, fields, cx)
                })
                .into_iter()
        });
        let remove = parts.is_some().then(|| {
            let action = |id, label, force| {
                kit::action(
                    id,
                    label,
                    None,
                    true,
                    cx.listener(move |this, _, window, cx| this.remove(force, window, cx)),
                )
                .into_any_element()
            };
            let actions = kit::row(
                "remove-actions",
                vec![
                    action("remove", words::REMOVE, false),
                    action("force-remove", words::FORCE_REMOVE, true),
                ],
            );
            // Apart from the everyday actions at the top of the screen.
            kit::section("remove-section", words::REMOVE_SECTION, actions, cx)
        });
        let usage = reads.usage.clone();
        let capacity = kit::live(
            "usage-data",
            reads.usage.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING_USAGE,
                empty: Vec::new(),
            },
            move |_, _, cx| usage.update(cx, |live, cx| live.reload(cx)),
            |usage| kit::fields("usage-fields", words::usage(usage), cx).into_any_element(),
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(kit::section("details", words::DETAILS_SECTION, details, cx))
            .child(kit::section(
                "capacity",
                words::CAPACITY_SECTION,
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(kit::paragraphs(
                        "capacity-intro",
                        vec![words::CAPACITY_INTRO.into()],
                        cx,
                    ))
                    .child(capacity),
                cx,
            ))
            .children(parts.into_iter().flatten())
            .children(remove)
            .into_any_element()
    }
}
