//! Where the installation would place a request, reached from the Nodes
//! screen. The form is checked before anything is sent; the answer lists
//! each node's decision and the node chosen, if any. Nothing is reserved.

use canaveral_sdk::types::{HostRoleV1, Id, Node, OrganisationListItem, PlacementExplanation};
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, Context, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window,
};

use crate::{
    api::{live, Live, Session},
    kit::{self, Field, ListRow, Pick},
    model::{
        errors::Wording,
        forms::{self, Bucket, PlacementQuery},
        text::{self, cluster, nodes},
    },
};

/// The fields of the form, in order, with what they start with. They are made
/// on the first draw.
const FIELDS: [(&str, &str, &str); 4] = [
    ("cpu", cluster::CPU, "1000"),
    ("memory", cluster::MEMORY, "1 GB"),
    ("disk", cluster::DISK, "0"),
    ("gpu-memory", cluster::GPU_MEMORY, "0"),
];

/// What the form offers to choose from, and in which words.
const ARCHITECTURES: [(&str, &str); 2] = [("x86_64", "x86-64"), ("aarch64", "ARM64")];
const ROLES: [(HostRoleV1, &str); 11] = [
    (HostRoleV1::Container, "Containers"),
    (HostRoleV1::Vm, "A virtual machine"),
    (HostRoleV1::Volume, "A volume"),
    (HostRoleV1::Database, "A database"),
    (HostRoleV1::MobileDevice, "A mobile device"),
    (HostRoleV1::Browser, "A browser"),
    (HostRoleV1::Model, "A model"),
    (HostRoleV1::Bucket, "A bucket"),
    (HostRoleV1::Share, "A share"),
    (HostRoleV1::Ingress, "Ingress"),
    (HostRoleV1::Relay, "A relay"),
];
const BUCKETS: [(Bucket, &str); 2] = [
    (Bucket::Permanent, "Until it is stopped"),
    (Bucket::Ephemeral, "For a while"),
];

fn words<T>(options: &[(T, &str)]) -> Vec<String> {
    options.iter().map(|(_, words)| (*words).into()).collect()
}

/// What is chosen, as places in the lists above.
#[derive(Default)]
struct Chosen {
    architecture: usize,
    role: usize,
    bucket: usize,
    organisation: Option<Id>,
    node: Option<Id>,
    failover: bool,
}

struct Form {
    fields: Vec<Field>,
    _submit: Vec<Subscription>,
}

struct Lists {
    nodes: Entity<Live<Vec<Node>>>,
    organisations: Entity<Live<Vec<OrganisationListItem>>>,
    _observing: [Subscription; 2],
}

pub struct PlacementScreen {
    session: Entity<Session>,
    /// Whose choices and answer these are.
    account: Option<Id>,
    form: Option<Form>,
    chosen: Chosen,
    /// What the pickers offer, read once an operator opens the screen.
    lists: Option<Lists>,
    /// Why the form was not sent.
    problem: Option<Wording>,
    answer: Option<(Entity<Live<PlacementExplanation>>, Subscription)>,
    _session: Subscription,
}

impl PlacementScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        Self {
            _session: cx.observe(&session, |this, _, cx| this.session_changed(cx)),
            account: session.read(cx).state().me().map(|me| me.account.id),
            session,
            form: None,
            chosen: Chosen::default(),
            lists: None,
            problem: None,
            answer: None,
        }
    }

    /// Drops what belongs to another sign-in, which may be at another
    /// installation: its nodes and organisations mean nothing there, and the
    /// answer would be asked for again with them. While the API only does
    /// not answer, it is still the same person.
    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let account = session.state().me().map(|me| me.account.id);
        let away = account.is_none() && session.is_reconnecting();
        if account != self.account && !away {
            self.account = account;
            self.chosen.organisation = None;
            self.chosen.node = None;
            self.answer = None;
        }
        cx.notify();
    }

    /// The fields of the form, once it has been drawn.
    pub fn fields(&self) -> &[Field] {
        self.form.as_ref().map_or(&[], |form| &form.fields)
    }

    /// Why the form was not sent, if it was not.
    pub fn problem(&self) -> Option<&Wording> {
        self.problem.as_ref()
    }

    /// The last answer, once the form has been sent.
    pub fn answer(&self) -> Option<&Entity<Live<PlacementExplanation>>> {
        self.answer.as_ref().map(|(answer, _)| answer)
    }

    fn form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() {
            return;
        }
        let fields: Vec<_> = FIELDS
            .iter()
            .map(|(id, label, value)| {
                let field = Field::new(id, label, false, window, cx);
                field.set(value, window, cx);
                field
            })
            .collect();
        let submit = fields
            .iter()
            .map(|field| field.on_submit(window, cx, |this, window, cx| this.explain(window, cx)))
            .collect();
        self.form = Some(Form {
            fields,
            _submit: submit,
        });
    }

    /// Checks the form and, if it checks out, asks the installation. A newer
    /// question replaces the older one and its answer.
    pub fn explain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else {
            return;
        };
        let values: Vec<_> = form.fields.iter().map(|field| field.value(cx)).collect();
        let [cpu, memory, disk, gpu_memory] = values.as_slice() else {
            return;
        };
        match forms::placement_amounts([cpu, memory, disk, gpu_memory]) {
            Ok(amounts) => {
                self.problem = None;
                let query = PlacementQuery {
                    architecture: ARCHITECTURES[self.chosen.architecture].0.into(),
                    role: ROLES[self.chosen.role].0.clone(),
                    bucket: BUCKETS[self.chosen.bucket].0,
                    amounts,
                    organisation: self.chosen.organisation,
                    failover: self.chosen.failover,
                    required_node: self.chosen.node,
                };
                let answer = live::placement(query, cx);
                let observing = cx.observe(&answer, |_, _, cx| cx.notify());
                self.answer = Some((answer, observing));
            }
            Err(wording) => {
                self.problem = Some(wording);
                if let Some(first) = form.fields.first() {
                    first.focus(window, cx);
                }
            }
        }
        cx.notify();
    }

    fn lists(&mut self, cx: &mut Context<Self>) {
        if self.lists.is_some() {
            return;
        }
        let nodes = live::nodes(cx);
        let organisations = live::organisations(cx);
        self.lists = Some(Lists {
            _observing: [
                cx.observe(&nodes, |_, _, cx| cx.notify()),
                cx.observe(&organisations, |_, _, cx| cx.notify()),
            ],
            nodes,
            organisations,
        });
    }

    /// What is asked about, chosen from lists.
    fn choices(&self, cx: &mut Context<Self>) -> impl IntoElement {
        type Choose = fn(&mut Chosen, usize);
        let open = |label| Pick {
            label,
            refused: None,
        };
        let this = cx.entity();
        let fixed = |id, name, options: Vec<String>, selected, pick: Choose| {
            let this = this.clone();
            kit::pick_field(
                id,
                name,
                options.into_iter().map(open).collect(),
                Some(selected),
                move |index, _, cx| {
                    this.update(cx, |this, cx| {
                        pick(&mut this.chosen, index);
                        cx.notify();
                    })
                },
                cx,
            )
            .into_any_element()
        };
        // Any one of a list that is read, or none in particular.
        let read = |id,
                    name,
                    any: &str,
                    mut items: Vec<(Id, String)>,
                    chosen: Option<Id>,
                    pick: fn(&mut Chosen, Option<Id>)| {
            let this = this.clone();
            // A choice that the list lacks, such as after a failed read, is
            // still what is asked about, so it is shown by its ID.
            if let Some(missing) = chosen.filter(|id| items.iter().all(|(item, _)| item != id)) {
                items.push((missing, missing.to_string()));
            }
            let (ids, names): (Vec<_>, Vec<_>) = items.into_iter().unzip();
            let selected = chosen
                .and_then(|chosen| ids.iter().position(|id| *id == chosen))
                .map_or(0, |index| index + 1);
            kit::pick_field(
                id,
                name,
                std::iter::once(any.to_owned())
                    .chain(names)
                    .map(open)
                    .collect(),
                Some(selected),
                move |index, _, cx| {
                    let id = index
                        .checked_sub(1)
                        .and_then(|index| ids.get(index).copied());
                    this.update(cx, |this, cx| {
                        pick(&mut this.chosen, id);
                        cx.notify();
                    })
                },
                cx,
            )
            .into_any_element()
        };
        let (mut nodes, mut organisations) = (Vec::new(), Vec::new());
        if let Some(lists) = &self.lists {
            let read = lists.nodes.read(cx).state().loaded().into_iter().flatten();
            nodes = read.map(|node| (node.id, node.name.clone())).collect();
            nodes.sort_by_key(|(_, name)| name.to_lowercase());
            let read = lists.organisations.read(cx).state().loaded();
            organisations = read
                .into_iter()
                .flatten()
                .map(|item| (item.id, item.name.clone()))
                .collect();
        }
        let row = |children: Vec<AnyElement>| div().flex().flex_wrap().gap_4().children(children);
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(row(vec![
                fixed(
                    "role",
                    cluster::ROLE,
                    words(&ROLES),
                    self.chosen.role,
                    |chosen, index| chosen.role = index,
                ),
                fixed(
                    "architecture",
                    cluster::ARCHITECTURE,
                    words(&ARCHITECTURES),
                    self.chosen.architecture,
                    |chosen, index| chosen.architecture = index,
                ),
                fixed(
                    "bucket",
                    cluster::BUCKET,
                    words(&BUCKETS),
                    self.chosen.bucket,
                    |chosen, index| {
                        chosen.bucket = index;
                        chosen.failover &= BUCKETS[index].0 == Bucket::Permanent;
                    },
                ),
            ]))
            .child(row(vec![
                read(
                    "organisation",
                    cluster::ORGANISATION,
                    cluster::ANY_ORGANISATION,
                    organisations,
                    self.chosen.organisation,
                    |chosen, id| chosen.organisation = id,
                ),
                read(
                    "required-node",
                    cluster::REQUIRED_NODE,
                    cluster::ANY_NODE,
                    nodes,
                    self.chosen.node,
                    |chosen, id| chosen.node = id,
                ),
            ]))
    }
}

impl Render for PlacementScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(me) = self.session.read(cx).state().me() else {
            return super::signed_out(&self.session, cx);
        };
        if !me.account.operator {
            return kit::paragraphs("operator-only", nodes::operator_only(), cx).into_any_element();
        }
        self.form(window, cx);
        self.lists(cx);
        let choices = self.choices(cx).into_any_element();
        let names = self
            .lists
            .as_ref()
            .map(|lists| super::nodes::names(&lists.nodes, cx))
            .unwrap_or_default();
        let answer = self.answer.as_ref().map(|(answer, _)| {
            let reload = answer.clone();
            kit::live(
                "placement-data",
                answer.read(cx).state(),
                kit::LiveText {
                    loading: cluster::LOADING_PLACEMENT,
                    empty: Vec::new(),
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                |explanation| {
                    let rows: Vec<_> = explanation
                        .nodes
                        .iter()
                        .map(|item| {
                            let node = names.of(item.node.node_id);
                            let decision = cluster::decision(&item.decision);
                            ListRow {
                                name: format!("{node}, {decision}"),
                                main: node,
                                beside: decision,
                                current: false,
                                actions: Vec::new(),
                            }
                        })
                        .collect();
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(kit::paragraphs(
                            "selected",
                            vec![cluster::selected(explanation, &names)],
                            cx,
                        ))
                        .child(if rows.is_empty() {
                            kit::paragraphs("decisions", vec![cluster::NO_NODES.into()], cx)
                                .into_any_element()
                        } else {
                            kit::rows("decisions", cluster::DECISIONS, rows, cx).into_any_element()
                        })
                        .into_any_element()
                },
                cx,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(kit::paragraphs(
                "placement-intro",
                cluster::placement_intro(),
                cx,
            ))
            .child(choices)
            .children(self.fields().iter().map(|field| field.render(cx)))
            // Only work that stays until it is stopped may use the reserve.
            .when(BUCKETS[self.chosen.bucket].0 == Bucket::Permanent, |form| {
                let this = cx.entity();
                form.child(kit::check(
                    "failover",
                    cluster::FAILOVER,
                    self.chosen.failover,
                    move |checked, _, cx| {
                        this.update(cx, |this, cx| {
                            this.chosen.failover = checked;
                            cx.notify();
                        })
                    },
                ))
            })
            .when_some(self.problem.clone(), |this, wording| {
                this.child(kit::paragraphs(
                    "problem",
                    text::wording_paragraphs(&wording),
                    cx,
                ))
                .child(kit::announcement("problem-announcement", wording.what))
            })
            .child(kit::action(
                "explain",
                cluster::EXPLAIN,
                None,
                true,
                cx.listener(|this, _, window, cx| this.explain(window, cx)),
            ))
            .children(answer)
            .into_any_element()
    }
}
