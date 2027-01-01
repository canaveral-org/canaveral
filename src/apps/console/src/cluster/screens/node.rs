//! One node, in the panel beside the map of the cluster: how full it is, what
//! runs there, a few facts, and the changes an operator can make to it. What
//! is technical stays closed until it is asked for.

use crate::kit::{ButtonKind, ButtonState};
use std::{collections::HashMap, rc::Rc};

use canaveral_sdk::{
    Error, ErrorCode,
    types::{Id, Node, NodeState, NodeUsage},
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, IntoElement, ParentElement as _,
    Render, SharedString, Subscription, WeakEntity, Window, div, prelude::FluentBuilder as _,
};

use crate::{
    api::{self, Live, Session, live},
    kit::{
        self, hue, machine_map, machine_panel,
        timeline::{Line, timeline},
    },
    model::{
        errors::Wording,
        fills::{self, Fills, Takes, Uses},
        forms::{self, BudgetForm},
        live::LiveState,
        look::ALMOST_FULL,
        map::{Condition, Kind, Leaving, Machine, Tile},
        route::Route,
        settings::SettingsPlace,
        text::{map, nodes as words},
        usage::{MachineHour, Measure},
    },
};

use super::{
    Navigate,
    change_dialog::{self, Change, ChangeDialog, Content, FieldSpec, Form},
    runtimes::RuntimesScreen,
    settings::SettingsScreen,
};

/// The reads, made once an operator is signed in.
struct Reads {
    node: Entity<Live<Node>>,
    usage: Entity<Live<NodeUsage>>,
    settings: Entity<SettingsScreen>,
    runtimes: Entity<RuntimesScreen>,
    /// What it used during the last hour.
    hour: Entity<Live<MachineHour>>,
    _observing: [Subscription; 3],
}

/// The read of what each app on the machine uses now.
struct Apps {
    of: Vec<(Id, Id, Id)>,
    live: Entity<Live<Uses>>,
    /// Whether it has not answered yet.
    first: bool,
    _observing: Subscription,
}

/// Says that an app is pointed at, or no longer.
pub(super) type Point = Rc<dyn Fn(Id, bool, &mut App)>;

pub struct NodeScreen {
    session: Entity<Session>,
    id: Id,
    reads: Option<Reads>,
    navigate: Navigate,
    /// What the map has of it. See [`Self::show`].
    machine: Option<Machine>,
    apps: Option<Apps>,
    /// What the apps on it use, as it was read last.
    uses: Uses,
    /// Hears which app is under the pointer or the keyboard.
    pub(super) point: Option<Point>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _session: Subscription,
}

fn field(id: &'static str, label: &'static str, value: String) -> FieldSpec {
    FieldSpec {
        id,
        label,
        kind: Default::default(),
        secret: false,
        value,
    }
}

impl NodeScreen {
    pub fn new(id: Id, navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |this, _, cx| {
            this.start(cx);
            cx.notify();
        });
        let mut this = Self {
            session,
            id,
            reads: None,
            navigate,
            machine: None,
            apps: None,
            uses: Uses::new(),
            point: None,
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
        let hour = api::machine_hour(self.id, cx);
        self.reads = Some(Reads {
            _observing: [
                cx.observe(&node, |_, _, cx| cx.notify()),
                cx.observe(&usage, |_, _, cx| cx.notify()),
                cx.observe(&hour, |_, _, cx| cx.notify()),
            ],
            node,
            usage,
            settings: cx.new(|cx| SettingsScreen::new(SettingsPlace::Machine(self.id), cx)),
            runtimes: cx.new(|cx| RuntimesScreen::new(self.id, cx)),
            hour,
        });
    }

    /// What the map has of it now. The Nodes screen says so before each time
    /// that this is drawn.
    pub(super) fn show(&mut self, machine: Option<Machine>, cx: &mut Context<Self>) {
        if let Some(reads) = &self.reads {
            reads.hour.update(cx, |live, cx| live.seen(cx));
        }
        // Where the machine is not measured, its apps are not either.
        let measured = machine
            .as_ref()
            .filter(|machine| super::map::measured(machine) && !machine.condition.is_gone());
        let tiles = measured.map(|machine| machine.tiles.as_slice());
        let mut of: Vec<_> = tiles
            .unwrap_or_default()
            .iter()
            .filter_map(|tile| match tile.opens {
                Some(Route::Service(organisation, project, id)) => {
                    Some((organisation, project, id))
                }
                _ => None,
            })
            .collect();
        of.sort_unstable();
        self.machine = machine;
        if of.is_empty() {
            self.apps = None;
            self.uses.clear();
        } else if self.apps.as_ref().is_none_or(|apps| apps.of != of) {
            let live = api::service_uses(of.clone(), cx);
            let observing = cx.observe(&live, |this, _, cx| {
                this.take_uses(cx);
                cx.notify();
            });
            self.apps = Some(Apps {
                of,
                live,
                first: true,
                _observing: observing,
            });
        }
        let Some(apps) = &self.apps else {
            return;
        };
        let live = apps.live.clone();
        live.update(cx, |live, cx| live.seen(cx));
        // A read that rested starts now, and what it said may be hours old.
        if live.read(cx).state().is_loading() {
            self.take_uses(cx);
        }
    }

    /// Takes over what the apps use from their read.
    fn take_uses(&mut self, cx: &App) {
        let Some(apps) = &mut self.apps else {
            return;
        };
        let state = apps.live.read(cx).state();
        // The numbers of the apps that stay are kept until the first answer
        // about the new list.
        if state.is_loading() && apps.first {
            return;
        }
        apps.first = false;
        self.uses = state.loaded().cloned().unwrap_or_default();
    }

    pub fn node(&self) -> Option<&Entity<Live<Node>>> {
        self.reads.as_ref().map(|reads| &reads.node)
    }

    /// What can differ on this machine.
    pub fn settings(&self) -> Option<&Entity<SettingsScreen>> {
        self.reads.as_ref().map(|reads| &reads.settings)
    }

    /// What it can have besides its system.
    pub fn runtimes(&self) -> Option<&Entity<RuntimesScreen>> {
        self.reads.as_ref().map(|reads| &reads.runtimes)
    }

    pub fn usage(&self) -> Option<&Entity<Live<NodeUsage>>> {
        self.reads.as_ref().map(|reads| &reads.usage)
    }

    /// The change dialog, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// `about` says which machine it is, because the panel may be scrolled
    /// past its name.
    fn open(&mut self, change: Change, about: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open_with(change, about, None, window, cx);
    }

    fn open_with(
        &mut self,
        change: Change,
        about: String,
        content: Option<Content>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form {
            note: vec![about],
            content,
            ..Form::default()
        };
        self.dialog = Some(change_dialog::open_versioned(change, form, window, cx).downgrade());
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
        let about = words::about(&node);
        let entry = |pick: fn(&Node) -> String| pick(&node);
        let change = Change {
            title: words::EDIT_TITLE,
            intro: words::EDIT_INTRO,
            fields: [
                field("node-name", words::NAME, entry(|node| node.name.clone())),
                field(
                    "node-roles",
                    words::ROLES,
                    entry(|node| forms::roles_entry(&node.cluster.roles)),
                ),
            ]
            .into_iter()
            .chain(change_dialog::budget_fields(&node.cluster.budgets))
            .collect(),
            submit: words::SAVE,
            send: Box::new(move |values, cx| {
                let budgets = BudgetForm::from_fields(&values[2..])?;
                api::edit_node(&live, &usage, &node, &values[0], &values[1], &budgets, cx)
            }),
            describe: change_dialog::describe,
            clear_on_refusal: false,
            outcome: None,
        };
        self.open(change, about, window, cx);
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
        let (id, version, about) = (node.id, node.version, words::about(node));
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
            outcome: None,
        };
        self.open(change, about, window, cx);
    }

    /// Opens the dialog that empties the machine, or that lets work come to it
    /// again.
    pub fn drain(&mut self, draining: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.node().cloned() else {
            return;
        };
        let Some(node) = live.read(cx).state().loaded() else {
            return;
        };
        let (id, version, about) = (node.id, node.version, words::about(node));
        let (title, intro) = if draining {
            (words::EMPTY, words::EMPTY_INTRO)
        } else {
            (words::USE_AGAIN, words::USE_AGAIN_INTRO)
        };
        let change = Change {
            title,
            intro,
            fields: Vec::new(),
            submit: title,
            send: Box::new(move |_, cx| api::set_draining(&live, id, version, draining, cx)),
            describe: if draining {
                describe_emptying
            } else {
                change_dialog::describe
            },
            clear_on_refusal: false,
            outcome: None,
        };
        let content = self.machine.clone().filter(|_| draining);
        let content = content.map(|machine| Content {
            fields: Vec::new(),
            draw: Rc::new(move |_, cx| leaving(&machine, cx)),
        });
        self.open_with(change, about, content, window, cx);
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
        let (id, version, about) = (node.id, node.version, words::about(node));
        let (title, intro, submit, lost, kept) = if force {
            (
                words::FORCE_REMOVE_TITLE,
                words::FORCE_REMOVE_INTRO,
                words::FORCE_REMOVE,
                words::FORCE_REMOVE_LOST,
                words::FORCE_REMOVE_KEPT,
            )
        } else {
            (
                words::REMOVE_TITLE,
                words::REMOVE_INTRO,
                words::REMOVE,
                words::REMOVE_LOST,
                words::REMOVE_KEPT,
            )
        };
        let change = Change {
            title,
            intro,
            fields: Vec::new(),
            submit,
            send: Box::new(move |_, cx| api::remove_node(&live, id, version, force, cx)),
            describe: change_dialog::describe,
            clear_on_refusal: false,
            outcome: None,
        };
        let form = Form {
            note: vec![about],
            ..Form::default()
        }
        .with_consequences(lost, kept);
        self.dialog = Some(change_dialog::open_versioned(change, form, window, cx).downgrade());
        change_dialog::destructive(&self.dialog, cx);
    }
}

/// The words for an installation that did not empty a machine.
fn describe_emptying(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::Unavailable) => words::EMPTY_UNAVAILABLE,
        // The button is there only for a machine with a role for work.
        Some(ErrorCode::NoRole) => words::EMPTY_NEEDS_UPDATE,
        _ => change_dialog::describe(error),
    }
}

/// Whether the installation would empty `node`.
fn can_empty(node: &Node) -> bool {
    let cluster = &node.cluster;
    cluster.state == NodeState::Active
        && !cluster.placement.fenced
        && !cluster.roles.host.is_empty()
}

/// What becomes of all that runs on `machine` when it is emptied.
fn leaving(machine: &Machine, cx: &App) -> AnyElement {
    let Leaving {
        moves,
        unwell,
        stops,
        restarts,
    } = machine.leaving();
    let group = |id: &'static str, name: &'static str, tiles: Vec<&Tile>| {
        let items = super::map::placed(id, tiles)
            .into_iter()
            .map(|(place, tile)| {
                machine_panel::work_item(ElementId::Name(place), map::tile_name(tile))
                    .child(super::map::tile_of(tile, cx))
                    .into_any_element()
            })
            .collect();
        machine_panel::work_group(id, name, items)
    };
    kit::column("changes-to-running-work", kit::Gap::Group)
        .children(group("moves", words::MOVES, moves))
        .children(group("moves-unwell", words::MOVES_UNWELL, unwell))
        .children(group("stops", words::STOPS, stops))
        .children(group("restarts", words::RESTARTS, restarts))
        .when(machine.vms, |this| {
            let text = match machine.vm_disks {
                true => words::VMS_WITH_DISKS_STOP,
                false => words::VMS_STOP,
            };
            this.child(quiet(text, cx))
        })
        .when(machine.public, |this| {
            this.child(quiet(words::ADDRESSES_STAY, cx))
        })
        .when(machine.unseen, |this| {
            this.child(quiet(map::NOT_KNOWN_HERE, cx))
        })
        .into_any_element()
}

/// A line that supports what is near it.
fn quiet(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    let text = text.into();
    machine_map::note(ElementId::Name(text.clone()), text.to_string(), cx)
}

impl NodeScreen {
    /// The name of the node, once it is read.
    pub(super) fn name(&self, cx: &App) -> Option<String> {
        let node = self.reads.as_ref()?.node.read(cx).state().loaded()?;
        Some(node.name.clone())
    }

    /// How the machine is and how full, and what runs there, as the map has it.
    fn overview(&self, machine: &Machine, cx: &Context<Self>) -> AnyElement {
        let gone = machine.condition.is_gone();
        let head = machine_panel::condition(machine, cx);
        let gauges = machine_panel::gauges(machine, self.hour(machine, cx), cx);
        // One that is away says so already.
        let why = machine.unmeasured.as_ref().filter(|_| !gone).map(|why| {
            let message = why.message.clone();
            let text = message.unwrap_or_else(|| map::unmeasured(why).into());
            quiet(text, cx)
        });
        let runs = match (machine.tiles.is_empty(), machine.empty) {
            (false, _) => self.runs(machine, cx),
            (true, true) => quiet(map::NOTHING_HERE, cx).into_any_element(),
            (true, false) => quiet(map::NOT_KNOWN_HERE, cx).into_any_element(),
        };
        kit::column("machine-overview", kit::Gap::Sections)
            .child(head)
            .map(|this| {
                if machine.only_control {
                    return this
                        .when(super::map::measured(machine), |this| this.child(gauges))
                        .children(why)
                        .child(quiet(map::NO_APPS, cx));
                }
                this.children(
                    matches!(machine.condition, Condition::Away(_))
                        .then(|| quiet(map::last_known(machine), cx)),
                )
                .child(gauges)
                .children(why)
                .child(kit::section("runs", map::RUNS_HERE, runs, cx))
            })
            .into_any_element()
    }

    /// How it was used during the last hour, each chart under its ring. The
    /// lines of a machine that went silent end where it did.
    fn hour(&self, machine: &Machine, cx: &Context<Self>) -> Option<AnyElement> {
        let live = &self.reads.as_ref()?.hour;
        let nothing = MachineHour::default();
        let hour = match live.read(cx).state() {
            LiveState::Loaded(hour) if !hour.is_empty() => hour,
            // The place of the charts, so that nothing moves once they come.
            LiveState::Loading if machine.unmeasured.is_none() => &nothing,
            LiveState::Failed(why) => {
                let (retry, what) = ("retry-hour", map::HOUR_FAILED);
                return Some(super::map::failed(retry, what, why, live, cx));
            }
            _ => return None,
        };
        // The top of a chart is all that the machine has.
        let limit = Some(1.);
        let chart = |id: &'static str, name, measure, color| {
            // Half of the machine can be measured without the other half.
            if !hour.is_empty() && hour.peak(measure).is_none() {
                return None;
            }
            let parts = hour.lines(measure);
            let last = parts.last().and_then(|part| part.last());
            // As its ring, where it ends nearly full.
            let full = last.is_some_and(|(_, used)| *used >= ALMOST_FULL);
            let color = if full { hue::full(cx) } else { color };
            let line = Line { parts, first: true };
            let name = map::hour(name, hour, measure);
            Some(timeline(id, name, vec![line], limit, color, cx).into_any_element())
        };
        let processor = chart(
            "hour-processor",
            map::PROCESSOR,
            Measure::Processor,
            hue::processor(cx),
        );
        let memory = chart("hour-memory", map::MEMORY, Measure::Memory, hue::memory(cx));
        Some(machine_panel::chart_pair(processor, memory, cx).into_any_element())
    }

    /// What runs here: how much of the machine each app takes, and the rest.
    fn runs(&self, machine: &Machine, cx: &Context<Self>) -> AnyElement {
        let Fills { apps, rest } = fills::fills(machine, &self.uses);
        let takes: HashMap<Id, Takes> = apps
            .iter()
            .map(|(tile, takes)| (tile.app, *takes))
            .collect();
        let tiles = apps.iter().map(|(tile, _)| *tile).collect();
        let rows: Vec<_> = super::map::placed("panel", tiles)
            .into_iter()
            .map(|(place, tile)| {
                let takes = &takes[&tile.app];
                let name = map::takes(map::tile_name(tile), takes);
                let shown = self.tile(&place, tile, cx);
                machine_panel::running_app(ElementId::Name(place), name, shown, takes, cx)
            })
            .collect();
        let rest = (!rows.is_empty() && rest != Takes::default()).then(|| {
            machine_panel::running_app(
                "runs-rest",
                map::takes(map::REST.into(), &rest),
                kit::quiet(map::REST, cx).into_any_element(),
                &rest,
                cx,
            )
        });
        let others = machine.tiles.iter().filter(|tile| tile.kind != Kind::App);
        let others = super::map::placed("panel", others.collect())
            .into_iter()
            .map(|(place, tile)| {
                let shown = self.tile(&place, tile, cx);
                machine_panel::work_item(ElementId::Name(place), map::tile_name(tile))
                    .child(shown)
                    .into_any_element()
            })
            .collect();
        let failed = self.apps.as_ref().and_then(|apps| {
            let LiveState::Failed(why) = apps.live.read(cx).state() else {
                return None;
            };
            let live = &apps.live;
            Some(super::map::failed(
                "retry-uses",
                map::USES_FAILED,
                why,
                live,
                cx,
            ))
        });
        kit::column("machine-work", kit::Gap::Small)
            .child(machine_panel::running_apps(
                machine.condition.is_gone(),
                rows,
                rest,
                others,
                cx,
            ))
            .children(failed)
            .into_any_element()
    }

    /// One thing that runs here, which opens its own screen if it has one.
    fn tile(&self, place: &str, item: &Tile, cx: &Context<Self>) -> AnyElement {
        let tile = super::map::tile_of(item, cx);
        let surface = machine_panel::tile_surface(tile, item.opens.is_some(), cx);
        let Some(route) = item.opens else {
            return surface.into_any_element();
        };
        let navigate = self.navigate.clone();
        let (point, app) = (self.point.clone(), item.app);
        let id = ElementId::Name(format!("open-{place}").into());
        kit::pressable(id, map::open_tile(item), surface, move |_, window, cx| {
            navigate(route, window, cx);
        })
        .on_point(move |on, _, cx| {
            if let Some(point) = &point {
                point(app, on, cx);
            }
        })
        .into_any_element()
    }

    /// The changes that an operator makes most.
    fn actions(&self, node: &Node, cx: &Context<Self>) -> Vec<AnyElement> {
        let button = |id, label, on_click: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let on_click = cx.listener(move |this, _, window, cx| on_click(this, window, cx));
            kit::button_of(id, label, ButtonKind::Usual, ButtonState::Ready, on_click)
                .into_any_element()
        };
        let mut actions = vec![button("edit", words::EDIT, Self::edit)];
        if node.cluster.placement.draining {
            actions.push(button("use-again", words::USE_AGAIN, |this, window, cx| {
                this.drain(false, window, cx);
            }));
        } else if can_empty(node) {
            actions.push(button("empty", words::EMPTY, |this, window, cx| {
                this.drain(true, window, cx);
            }));
        }
        actions
    }

    /// Every other field, and the changes that need to know them.
    fn technical(&self, reads: &Reads, cx: &mut Context<Self>) -> AnyElement {
        let button =
            |id, label, enabled, on_click: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                kit::button_of(
                    id,
                    label,
                    ButtonKind::Usual,
                    ButtonState::available(enabled, "Machine details are unavailable."),
                    cx.listener(move |this, _, window, cx| on_click(this, window, cx)),
                )
                .into_any_element()
            };
        let node = reads.node.read(cx).state().loaded();
        let actions = kit::row(
            "technical-actions",
            vec![
                button("rotate", words::ROTATE, node.is_some(), Self::rotate),
                button(
                    "force-remove",
                    words::FORCE_REMOVE,
                    node.is_some(),
                    |this, window, cx| this.remove(true, window, cx),
                ),
            ],
        );
        let settings = reads.settings.clone();
        let runtimes = reads.runtimes.clone();
        let fields = node.map(|node| kit::fields("node-fields", words::fields(node), cx));
        let usage = reads.usage.clone();
        let capacity = kit::live(
            "usage-data",
            reads.usage.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING_USAGE,
                empty: Vec::new(),
            },
            move |_, _, cx| usage.update(cx, |live, cx| live.try_again(cx)),
            |usage| kit::fields("usage-fields", words::usage(usage), cx).into_any_element(),
            cx,
        );
        kit::page("technical-machine")
            .child(actions)
            .children(fields)
            .child(kit::section(
                "capacity",
                words::CAPACITY_SECTION,
                kit::column("machine-capacity", kit::Gap::Group)
                    .child(kit::paragraphs(
                        "capacity-intro",
                        vec![words::CAPACITY_INTRO.into()],
                        cx,
                    ))
                    .child(capacity),
                cx,
            ))
            .child(runtimes)
            .child(settings)
            .into_any_element()
    }
}

impl Render for NodeScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The map beside it says why there is nothing for anyone else.
        let Some(reads) = self.reads.as_ref() else {
            return div().into_any_element();
        };
        let overview = self
            .machine
            .as_ref()
            .map(|machine| self.overview(machine, cx));
        let node = reads.node.clone();
        let facts = kit::live(
            "node-data",
            reads.node.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING_NODE,
                empty: Vec::new(),
            },
            move |_, _, cx| node.update(cx, |live, cx| live.try_again(cx)),
            |node| {
                kit::column("machine-facts", kit::Gap::Sections)
                    .child(kit::setting_rows(
                        "node-facts",
                        "Machine settings",
                        words::facts(node)
                            .into_iter()
                            .map(|(name, value)| kit::SettingRow::new(name, name, value))
                            .collect(),
                        cx,
                    ))
                    .child(kit::row("node-actions", self.actions(node, cx)))
                    .into_any_element()
            },
            cx,
        )
        .into_any_element();
        let technical = self.technical(reads, cx);
        // Far from Edit, because it is not as harmless.
        let away = self.machine.as_ref().is_some_and(|machine| {
            matches!(machine.condition, Condition::Away(_)) && !machine.empty
        });
        let remove = kit::column("remove-machine", kit::Gap::Small)
            .when(away, |this| this.child(quiet(map::REMOVE_AWAY, cx)))
            .child(kit::button_of(
                "remove",
                words::REMOVE,
                ButtonKind::Quiet,
                ButtonState::available(
                    reads.node.read(cx).state().loaded().is_some(),
                    "Machine details are unavailable.",
                ),
                cx.listener(|this, _, window, cx| this.remove(false, window, cx)),
            ));
        kit::page("machine")
            // Without the map nothing else says that its state is missing.
            .when(overview.is_none(), |this| {
                this.child(quiet(map::STATE_UNKNOWN, cx))
            })
            .children(overview)
            .child(facts)
            .child(kit::technical("technical", technical, window, cx))
            .child(remove)
            .into_any_element()
    }
}
