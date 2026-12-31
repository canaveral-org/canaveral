//! What is in a project, as blocks and lines. A line is here only when both
//! of its ends exist, so the canvas cannot show one that is not real. When
//! the other end is gone, the block says what is missing instead.

use std::collections::{BTreeMap, BTreeSet};

use canaveral_sdk::types::{
    DatabaseResource, HostnameStatus, Id, IngressStatus, Node, PermanentManager,
    PermanentRouteConfigBackend, PermanentRouteConfigListener, PermanentState, Plugin,
    RouteResource, SecretResource, ServiceResource, ServiceVolumeRef, VmResource, VolumePlacement,
    VolumeResource, VolumeState,
};

use super::text;
use crate::{
    canvas::{BlockChange, BlockRow, BlockState, BlockVisual, Tone},
    model::{
        secrets,
        services::{self, Rest},
        text::{databases, secrets as words, volumes::SPACE},
        volumes,
    },
};

/// One thing of a project, by what it is and its ID.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Thing {
    Route(Id),
    Service(Id),
    Vm(Id),
    Volume(Id),
    Database(Id),
    Secret(Id),
}

/// A line that exists: what is at its start uses what is at its end.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Line {
    pub from: Thing,
    pub to: Thing,
}

/// What the API answered about a project. The services and virtual machines are
/// read after the routes and before the volumes, so whatever a block names was
/// there to be read.
#[derive(Clone, Copy, Debug, Default)]
pub struct Answers<'a> {
    /// Each as a read of that service alone gives it: the list leaves out
    /// where the copies are and which addresses are published.
    pub services: &'a [ServiceResource],
    pub vms: &'a [VmResource],
    pub volumes: &'a [VolumeResource],
    pub databases: &'a [DatabaseResource],
    pub databases_unknown: bool,
    /// What can be plugged in, for what people call it.
    pub plugins: &'a [Plugin],
    pub routes: &'a [RouteResource],
    /// Their names. The API never gives a value.
    pub secrets: &'a [SecretResource],
    /// The claims of the hostnames that the routes listen on, once they are
    /// read. A route whose claim is not here has none.
    pub hostnames: Option<&'a [HostnameStatus]>,
    /// The nodes, for their names. Only an operator may list them.
    pub nodes: &'a [Node],
}

/// An address as it is read, and as it is used elsewhere.
#[derive(Clone, Debug, PartialEq)]
pub struct Address {
    pub shown: String,
    pub copied: String,
}

impl Address {
    fn of(route: &RouteResource) -> Self {
        match &route.spec.workload.config.listener {
            PermanentRouteConfigListener::Https(https) => {
                let shown = format!("https://{}", https.hostname);
                let copied = shown.clone();
                Self { shown, copied }
            }
            PermanentRouteConfigListener::Tcp(tcp) => Self {
                shown: text::tcp_port(tcp.port),
                copied: tcp.port.to_string(),
            },
        }
    }
}

/// Something known of a thing: its name and its value.
pub type Fact = (&'static str, String);

/// The blocks of a project and the lines between them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Map {
    pub blocks: BTreeMap<Thing, BlockVisual>,
    /// What else is known of a thing, by name. A block has no room for it. A
    /// service has none: its panel reads it by itself.
    pub facts: BTreeMap<Thing, Vec<Fact>>,
    pub lines: BTreeSet<Line>,
    /// What there is to copy of each public address.
    pub addresses: BTreeMap<Thing, Address>,
    /// An address still belongs to its destination if that port is missing.
    pub addresses_without_ports: BTreeMap<Thing, Thing>,
    /// Whether a new line between a service and a volume may come to each of
    /// them, or why not.
    pub joins: BTreeMap<Thing, Result<(), String>>,
    /// Why the lines of a service to its volumes stay as they are.
    pub fixed: BTreeMap<Thing, String>,
    /// What manages a block when it cannot be changed here.
    pub managed: BTreeMap<Thing, &'static str>,
    /// What is only planned here, and not in the project yet.
    pub planned: BTreeSet<Thing>,
}

/// The block of a service that is not made yet: what it will be called, the
/// image once one is known, and how many copies it will have.
pub fn service_draft(name: &str, image: Option<String>, copies: usize) -> BlockVisual {
    let mut block = BlockVisual {
        label: name.into(),
        detail: Some(image.unwrap_or_else(|| text::SERVICE.into())),
        state: Some(text::not_made(copies)),
        // None of them runs.
        indicators: vec![Tone::Idle; copies],
        draft: true,
        ..Default::default()
    };
    block.decorate().change = Some(BlockChange {
        label: text::DRAFT_NEW.into(),
        icon: "icons/plus.svg",
    });
    block
}

impl Map {
    pub fn mark_new(&mut self, saved: impl IntoIterator<Item = Thing>) {
        let saved: BTreeSet<_> = saved.into_iter().collect();
        if !self.blocks.keys().any(|thing| saved.contains(thing)) {
            return;
        }
        let parts = super::presentation::parents(self);
        for (thing, block) in &mut self.blocks {
            if !saved.contains(thing) && !self.planned.contains(thing) && !parts.contains_key(thing)
            {
                block.rows.push(row(text::NEW_BLOCK, text::NO_PLACE.into()));
            }
        }
    }

    pub fn new(answers: Answers) -> Self {
        let mut map = Self::default();
        for service in answers.services {
            map.service(service, &answers);
        }
        for vm in answers.vms {
            map.vm(vm, &answers);
        }
        for volume in answers.volumes {
            map.volume(volume, &answers);
        }
        for secret in answers.secrets {
            map.secret(secret, &answers);
        }
        for database in answers.databases {
            map.database(database, answers.plugins);
        }
        for route in answers.routes {
            let address = Address::of(route);
            map.addresses.insert(Thing::Route(route.id), address);
            map.route(route, &answers);
        }
        map
    }

    /// Marks a service that a member said does not work. It can do so while its
    /// copies run, so what they do stays beside it.
    pub fn report(&mut self, service: Id) {
        let Some(block) = self.blocks.get_mut(&Thing::Service(service)) else {
            return;
        };
        block
            .rows
            .push(row(text::REPORTED, text::NOT_WORKING.into()));
        if block
            .state
            .as_ref()
            .is_none_or(|state| state.tone < Tone::Danger)
        {
            block.state = Some(BlockState {
                tone: Tone::Warning,
                text: text::NOT_WORKING.into(),
            });
        }
    }

    fn service(&mut self, service: &ServiceResource, answers: &Answers) {
        let thing = Thing::Service(service.id);
        self.lines
            .extend(super::service_links::saved_lines(service, answers.services));
        let copies = services::copies(service);
        let containers = &service.spec.workload.config.containers;
        let image = containers
            .first()
            .map(|first| text::image(&first.image, containers.len() - 1));
        let detail = image.unwrap_or_else(|| text::what(thing).into());
        for container in containers {
            for used in &container.secrets {
                // One that is not here is not known, which says nothing of it.
                if answers.secrets.iter().any(|known| known.id == used.id) {
                    self.lines.insert(Line {
                        from: thing,
                        to: Thing::Secret(used.id),
                    });
                }
            }
        }
        let (state, copies) = text::service_state(service, copies);
        let state = self.keeps(
            thing,
            used_by(service).map(|used| used.id),
            &service.state,
            state,
            answers,
        );
        let fixed = if service.state == PermanentState::Deleting {
            Some(text::BEING_REMOVED.into())
        } else {
            text::manager(&service.managed_by).map(text::changed_there)
        };
        let wanted = service.spec.workload.config.replicas;
        let many = (wanted > 1).then(|| text::too_many_copies(wanted));
        let join = fixed.clone().or(many).map_or(Ok(()), Err);
        self.joins.insert(thing, join);
        self.fixed.extend(fixed.map(|why| (thing, why)));
        self.blocks.insert(
            thing,
            BlockVisual {
                label: service.spec.name.clone(),
                detail: Some(detail),
                state: Some(state),
                indicators: copies,
                ..Default::default()
            },
        );
        self.managed(thing, &service.managed_by);
    }

    fn vm(&mut self, vm: &VmResource, answers: &Answers) {
        let thing = Thing::Vm(vm.id);
        let config = &vm.spec.workload.config;
        let state = text::vm_state(vm);
        let state = self.keeps(
            thing,
            config.volumes.iter().map(|used| used.id),
            &vm.state,
            state,
            answers,
        );
        self.blocks.insert(
            thing,
            BlockVisual {
                label: vm.spec.name.clone(),
                detail: Some(text::vm_of(vm)),
                state: Some(state),
                ..Default::default()
            },
        );
        self.facts.insert(thing, text::vm_facts(vm));
        self.managed(thing, &vm.managed_by);
    }

    /// Draws a line to each volume that a thing keeps its data in, and gives
    /// its state: that one of them is gone counts for more than `state`.
    fn keeps(
        &mut self,
        thing: Thing,
        volumes: impl Iterator<Item = Id>,
        wanted: &PermanentState,
        state: BlockState,
        answers: &Answers,
    ) -> BlockState {
        let mut missing = false;
        for volume in volumes {
            if answers.volumes.iter().any(|known| known.id == volume) {
                self.lines.insert(Line {
                    from: thing,
                    to: Thing::Volume(volume),
                });
            } else {
                missing = true;
            }
        }
        if missing && state.tone != Tone::Danger && *wanted == PermanentState::Desired {
            return BlockState {
                tone: Tone::Danger,
                text: text::VOLUME_GONE.into(),
            };
        }
        state
    }

    fn volume(&mut self, volume: &VolumeResource, answers: &Answers) {
        let thing = Thing::Volume(volume.id);
        let mut facts = Vec::new();
        let services = answers.services.iter().flat_map(used_by);
        let uses: Vec<_> = services.filter(|used| used.id == volume.id).collect();
        let mut machines = answers.vms.iter();
        let machine = machines.find(|vm| {
            let mut volumes = vm.spec.workload.config.volumes.iter();
            volumes.any(|used| used.id == volume.id)
        });
        let mut services = answers.services.iter();
        let user = services
            .find(|service| used_by(service).any(|used| used.id == volume.id))
            .map(|service| &service.spec.name)
            .or(machine.map(|vm| &vm.spec.name));
        let database = answers
            .databases
            .iter()
            .find(|database| database.id == volume.id && database.runtime.is_some());
        let join = match (user, text::manager(&volume.managed_by)) {
            _ if volume.state == VolumeState::Deleting => Err(text::BEING_REMOVED.into()),
            _ if database.is_some() => Err(text::DATABASE_DATA.into()),
            (_, Some(manager)) => Err(text::changed_there(manager)),
            (Some(user), None) => Err(text::already_used(user)),
            (None, None) if answers.databases_unknown => Err(text::VOLUME_DATABASE_UNKNOWN.into()),
            (None, None) => Ok(()),
        };
        self.joins.insert(thing, join);
        let folders: BTreeSet<_> = uses
            .iter()
            .filter_map(|used| used.destination.as_deref())
            .collect();
        let folders: Vec<_> = folders.into_iter().collect();
        let label = volumes::name(volume, &folders);
        let folders = folders.join(", ");
        if !folders.is_empty() && folders != label {
            facts.push((text::FOLDER, folders));
        }
        if let VolumePlacement::Local(local) = &volume.spec.placement {
            let node = BTreeSet::from([local.node_id]);
            facts.extend(text::nodes(&node, answers.nodes).map(|node| (text::NODE, node)));
        }
        let mut state = text::volume_state(volume, user.is_some() || database.is_some());
        if answers.databases_unknown
            && user.is_none()
            && database.is_none()
            && state.text == crate::model::text::volumes::UNUSED
        {
            state.text = text::VOLUME_DATABASE_UNKNOWN.into();
        }
        let share = volumes::Space::of(volume).and_then(|space| space.share);
        let mut rows: Vec<_> = share
            .into_iter()
            .map(|share| BlockRow::Meter {
                name: SPACE.into(),
                value: text::volume_used(share),
                share,
            })
            .collect();
        if let Some(database) = database {
            rows.push(row(text::DATA_FOR, database.spec.name.clone()));
            self.fixed.insert(thing, text::DATABASE_DATA.into());
        } else if answers.databases_unknown {
            self.fixed
                .insert(thing, text::VOLUME_DATABASE_UNKNOWN.into());
        }
        self.blocks.insert(
            thing,
            BlockVisual {
                label,
                detail: Some(text::volume_of(volume.spec.size_bytes)),
                state: Some(state),
                rows,
                ..Default::default()
            },
        );
        self.facts.insert(thing, facts);
        self.managed(thing, &volume.managed_by);
    }

    fn database(&mut self, database: &DatabaseResource, plugins: &[Plugin]) {
        let thing = Thing::Database(database.id);
        let state = databases::server_phase(database).map_or_else(
            || BlockState {
                tone: Tone::Idle,
                text: match database.status.as_ref().map(|status| &status.phase) {
                    Some(canaveral_sdk::types::DatabaseStatusPhase::Declared) => {
                        text::DATABASE_DECLARED
                    }
                    _ => text::DATABASE_UNKNOWN,
                }
                .into(),
            },
            |(tone, text)| BlockState { tone, text },
        );
        let mut rows = Vec::new();
        match database.service_id {
            Some(id) if self.blocks.contains_key(&Thing::Service(id)) => {
                self.lines.insert(Line {
                    from: Thing::Service(id),
                    to: thing,
                });
            }
            Some(_) => rows.push(row(text::SERVICE, text::DATABASE_SERVICE_UNKNOWN.into())),
            None => rows.push(row(text::SERVICE, databases::NOT_CONNECTED.into())),
        }
        // The control plane gives a provisioned database's data volume the same ID.
        if database.runtime.is_some() && self.blocks.contains_key(&Thing::Volume(database.id)) {
            let volume = Thing::Volume(database.id);
            rows.push(row(
                text::DATABASE_VOLUME,
                self.blocks[&volume].label.clone(),
            ));
            self.lines.insert(Line {
                from: thing,
                to: volume,
            });
        }
        self.blocks.insert(
            thing,
            BlockVisual {
                label: database.spec.name.clone(),
                detail: Some(databases::engine(&database.spec.engine, plugins).into()),
                state: Some(state),
                rows,
                ..Default::default()
            },
        );
    }

    fn managed(&mut self, thing: Thing, manager: &PermanentManager) {
        if let Some(manager) = text::manager(manager) {
            self.managed.insert(thing, manager);
            self.fixed
                .entry(thing)
                .or_insert_with(|| text::changed_there(manager));
            self.blocks
                .get_mut(&thing)
                .expect("a block")
                .rows
                .push(row(text::MANAGED_BY, manager.into()));
        }
    }

    fn secret(&mut self, secret: &SecretResource, answers: &Answers) {
        let thing = Thing::Secret(secret.id);
        let used = !secrets::readers_of(secret.id, answers.services).is_empty();
        self.blocks.insert(
            thing,
            BlockVisual {
                label: secret.name.clone(),
                detail: Some(text::what(thing).into()),
                state: Some(text::secret_state(used)),
                ..Default::default()
            },
        );
        let file = words::file(&secret.name);
        self.facts.insert(thing, vec![(text::FILE, file)]);
    }

    fn route(&mut self, route: &RouteResource, answers: &Answers) {
        let thing = Thing::Route(route.id);
        let config = &route.spec.workload.config;
        let (label, detail) = match &config.listener {
            PermanentRouteConfigListener::Https(https) => {
                (https.hostname.clone(), text::what(thing).into())
            }
            PermanentRouteConfigListener::Tcp(tcp) => {
                (route.spec.name.clone(), text::tcp_port(tcp.port))
            }
        };
        let mut rows = Vec::new();
        let mut facts = vec![(text::AUDIENCE, text::audience(&config.audience))];
        let mut gone = None;
        let mut stopped = false;
        let mut published: Option<&[IngressStatus]> = None;
        match &config.backend {
            PermanentRouteConfigBackend::Service(backend) => {
                let mut services = answers.services.iter();
                let service = services.find(|known| known.id == backend.service_id);
                match service {
                    Some(service) if has_port(service, &backend.port) => {
                        self.lines.insert(Line {
                            from: thing,
                            to: Thing::Service(service.id),
                        });
                        facts.push((text::PORT, backend.port.clone()));
                        stopped = matches!(services::rest(service), Some(Rest::Stopped(_)));
                        // A service without published ports answers without a list.
                        published = Some(service.ingress_routes.as_deref().unwrap_or_default());
                    }
                    Some(service) => {
                        self.addresses_without_ports
                            .insert(thing, Thing::Service(service.id));
                        gone = Some(text::port_gone(&service.spec.name, &backend.port));
                    }
                    None => gone = Some(text::SERVICE_GONE.into()),
                }
            }
            // What was borrowed is not a block, so it is named and not joined.
            PermanentRouteConfigBackend::Environment(environment) => {
                rows.push(row(text::SENDS_TO, text::environment(environment.port)));
            }
        }
        let state = match (&route.state, gone) {
            (PermanentState::Deleting, _) => Some(text::removing()),
            (_, Some(text)) => Some(BlockState {
                tone: Tone::Danger,
                text,
            }),
            // Only a TCP port is published. How a hostname does is in its claim.
            _ => match &config.listener {
                PermanentRouteConfigListener::Tcp(_) => published.map(|published| {
                    let status = published.iter().find(|status| status.route_id == route.id);
                    text::port_state(status, stopped)
                }),
                PermanentRouteConfigListener::Https(_) => answers.hostnames.map(|claims| {
                    let claim = claims.iter().find(|claim| claim.route_id == route.id);
                    text::hostname_state(claim, stopped)
                }),
            },
        };
        self.blocks.insert(
            thing,
            BlockVisual {
                label,
                detail: Some(detail),
                rows,
                state,
                ..Default::default()
            },
        );
        self.facts.insert(thing, facts);
        self.managed(thing, &route.managed_by);
    }
}

fn row(name: &str, value: String) -> BlockRow {
    BlockRow::Text {
        name: name.into(),
        value,
    }
}

/// The volumes that a service keeps its data in, and where.
fn used_by(service: &ServiceResource) -> impl Iterator<Item = &ServiceVolumeRef> {
    let containers = &service.spec.workload.config.containers;
    containers.iter().flat_map(|container| &container.volumes)
}

/// Whether a service or a virtual machine names a volume, running or not.
pub fn uses_volume(volume: Id, services: &[ServiceResource], vms: &[VmResource]) -> bool {
    let mut services = services.iter().flat_map(used_by);
    let machines = vms.iter().map(|vm| &vm.spec.workload.config.volumes);
    services.any(|used| used.id == volume) || machines.flatten().any(|used| used.id == volume)
}

fn has_port(service: &ServiceResource, name: &str) -> bool {
    let containers = &service.spec.workload.config.containers;
    containers
        .iter()
        .flat_map(|container| &container.ports)
        .any(|port| port.name == name)
}
