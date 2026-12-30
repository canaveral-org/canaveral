//! Compares a stack file with what a project runs. The same input always
//! gives the same plan, in the same order and the same words.

use crate::{
    live::{made_as, stack_id},
    model::{Setting, Settings},
    Bytes, Container, File, Kind, Live, Manager, Resource, Route, Service, Volume,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    str::FromStr,
};
use uuid::Uuid;

const HIDDEN: &str = "(hidden)";

/// What the cluster can do. A file that asks for more is refused, because a
/// setting without an effect is worse than an error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Support {
    /// Images from a registry, named by their digest.
    pub images: bool,
    /// Volumes with a name and a manager.
    pub volumes: bool,
    pub environment: bool,
    /// Ports that are open to people's own devices.
    pub clients: bool,
    pub internet: bool,
    pub secrets: bool,
}

/// What a person agreed to. A name that fits nothing blocks the plan, because
/// a typing mistake would otherwise look like consent that had no effect.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Choices {
    /// Undo what was changed by hand.
    pub overwrite: BTreeSet<Item>,
    /// Manage something that exists and that no stack manages.
    pub take_over: BTreeSet<Item>,
    /// Volumes whose data may be deleted, by name.
    pub delete_volumes: BTreeSet<String>,
    /// Services and routes in [`Plan::released`] to delete.
    pub remove: BTreeSet<Item>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Create,
    Update,
    Remove,
}

/// One thing to do. The steps are in the order to do them in.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub action: Action,
    pub kind: Kind,
    pub name: String,
    /// The existing resource and the version that was compared.
    pub id: Option<Uuid>,
    pub version: Option<u64>,
    /// Make this stack the manager first.
    pub take_over: bool,
    pub changes: Vec<Change>,
    /// Set when a file cannot hold what the resource has now, with the reason.
    /// The file then replaces all of it.
    pub replaces: Option<String>,
    /// The service is stopped while it changes, because all of its replicas
    /// have to be gone before it can have another size or architecture.
    pub stops: bool,
    /// New volumes that a service gets while it had others, so it starts
    /// without the data that it has now.
    pub empty_volumes: Vec<String>,
    /// Volumes that a service has now and no longer has after this.
    pub lost_volumes: Vec<String>,
    /// Where the resource is in the file.
    pub line: Option<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    /// Its place below the resource, such as `containers.web.memory`.
    pub setting: String,
    pub from: Option<String>,
    pub to: Option<String>,
    /// The values are left out, because they can be secret.
    pub hidden: bool,
    pub line: Option<usize>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Unsupported,
    ChangedByHand,
    NotManaged,
    OtherManager,
    Duplicate,
    BeingRemoved,
    Published,
    /// The project does not have a secret that the file names.
    NoSecret,
    /// The caller may not see which secrets there are.
    SecretsHidden,
    CannotShrink,
    StillInFile,
    /// A volume has another name than the file, which would make a new one.
    Renamed,
    /// A choice names something that is not there.
    NothingToChoose,
}

/// The list in [`Choices`] that a person can add a resource to.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Consent {
    Overwrite,
    TakeOver,
}

/// Why the plan cannot be carried out as it is.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocker {
    pub reason: Reason,
    /// The choice that takes this blocker away, if one does.
    pub consent: Option<Consent>,
    pub kind: Kind,
    pub name: String,
    pub line: Option<usize>,
    pub message: String,
}

/// Written as `service/web`.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
}

impl fmt::Display for Item {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}/{}", self.kind, self.name)
    }
}

impl FromStr for Item {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        text.split_once('/')
            .filter(|(_, name)| !name.is_empty())
            .and_then(|(word, name)| {
                let kinds = [Kind::Volume, Kind::Service, Kind::Route];
                let kind = kinds.into_iter().find(|kind| kind.word() == word)?;
                Some(Self {
                    kind,
                    name: name.into(),
                })
            })
            .ok_or_else(|| {
                format!(
                    "{text:?} must be volume, service or route with a name, such as service/web"
                )
            })
    }
}

/// Whether a plan may be applied, in one word.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Nothing may be applied until every blocker is gone.
    Blocked,
    Ready,
    /// The project already matches the file.
    Matches,
}

/// Something that has an ID of this stack and that nothing manages. Either an
/// earlier run released it and stopped before deleting it, or a person
/// released it to keep it. The API cannot tell which was last, so it is only
/// deleted when somebody names it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Released {
    pub kind: Kind,
    pub name: String,
    pub id: Uuid,
    pub version: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub schema_version: u16,
    pub stack: String,
    pub stack_id: Uuid,
    /// Look at this before the steps: a blocked plan lists them too.
    pub state: State,
    pub steps: Vec<Step>,
    pub unchanged: Vec<Item>,
    /// Volumes of the stack that the file no longer has. They stay.
    pub kept_volumes: Vec<String>,
    /// What an earlier run removed and hosts are still cleaning up.
    pub being_removed: Vec<Item>,
    pub released: Vec<Released>,
    /// While there are any, nothing may be applied.
    pub blockers: Vec<Blocker>,
}

/// What it takes to make `project` match `file`.
pub fn plan(file: &File, project: Uuid, live: &Live, support: Support, choices: &Choices) -> Plan {
    let mut planner = Planner {
        file,
        choices,
        stack: stack_id(project, &file.stack.name),
        steps: Vec::new(),
        removals: Vec::new(),
        plan: Plan {
            schema_version: 1,
            stack: file.stack.name.clone(),
            stack_id: stack_id(project, &file.stack.name),
            state: State::Matches,
            steps: Vec::new(),
            unchanged: Vec::new(),
            kept_volumes: Vec::new(),
            being_removed: Vec::new(),
            released: Vec::new(),
            blockers: Vec::new(),
        },
    };
    planner.unsupported(support);
    if support.secrets {
        planner.secrets(live);
    }
    let stack = &file.stack;
    planner.compare(Kind::Volume, &stack.volumes, &live.volumes, shrinks);
    planner.compare(Kind::Service, &stack.services, &live.services, |_, _| None);
    planner.stops(&live.services);
    planner.empty_volumes(live);
    planner.compare(Kind::Route, &stack.routes, &live.routes, |_, _| None);
    // Nothing is removed before what replaces it exists, and nothing while
    // something that is also going still uses it.
    planner.leftovers(Kind::Route, &stack.routes, &live.routes);
    planner.leftovers(Kind::Service, &stack.services, &live.services);
    planner.leftovers(Kind::Volume, &stack.volumes, &live.volumes);
    planner.moved_volumes(&live.services);
    planner.choices(live);
    planner.finish()
}

fn shrinks(wanted: &Volume, live: &Volume) -> Option<String> {
    let (wanted, live): (Bytes, Bytes) = (wanted.size, live.size);
    (wanted < live).then(|| {
        format!("is {live} and cannot become smaller. Write size: {live}, or make a new volume")
    })
}

/// What the API places a replica by. While a service runs, its replicas keep
/// their places, so these cannot change.
fn shape(service: &Service) -> impl PartialEq {
    let sum = |amount: fn(&Container) -> u64| service.containers.values().map(amount).sum::<u64>();
    (
        service.architecture,
        sum(|container| container.cpu.0),
        sum(|container| container.memory.0),
        sum(|container| container.disk.0),
        sum(|container| container.gpu_memory.0),
    )
}

fn service_ports(service: &Service) -> Vec<(&str, u16)> {
    service
        .containers
        .values()
        .flat_map(|container| {
            container
                .ports
                .iter()
                .map(|(name, port)| (name.as_str(), *port))
        })
        .collect()
}

/// The volumes of a service with their directories.
fn mounts(service: &Service) -> impl Iterator<Item = (&String, &String)> {
    service
        .containers
        .values()
        .flat_map(|container| &container.volumes)
}

struct Planner<'a> {
    file: &'a File,
    choices: &'a Choices,
    stack: Uuid,
    steps: Vec<Step>,
    removals: Vec<Step>,
    plan: Plan,
}

fn section(kind: Kind, name: &str) -> String {
    format!("{kind}s.{name}")
}

fn choice(kind: Kind, name: &str) -> Item {
    Item {
        kind,
        name: name.into(),
    }
}

impl Planner<'_> {
    fn block(&mut self, reason: Reason, kind: Kind, name: &str, line: Option<usize>, why: &str) {
        let consent = match reason {
            Reason::ChangedByHand => Some(Consent::Overwrite),
            Reason::NotManaged => Some(Consent::TakeOver),
            _ => None,
        };
        self.plan.blockers.push(Blocker {
            reason,
            consent,
            kind,
            name: name.into(),
            line,
            message: format!("{kind} {name:?} {why}"),
        });
    }

    fn unsupported(&mut self, support: Support) {
        let file = self.file;
        for name in file.stack.volumes.keys().filter(|_| !support.volumes) {
            let line = Some(file.line(&section(Kind::Volume, name)));
            let why = "needs a name, which volumes in this cluster cannot have yet";
            self.block(Reason::Unsupported, Kind::Volume, name, line, why);
        }
        for (name, service) in &file.stack.services {
            let at = section(Kind::Service, name);
            let mut missing = Vec::new();
            if service.internet && !support.internet {
                missing.push((format!("{at}.internet"), "internet access"));
            }
            for (container, spec) in &service.containers {
                let at = format!("{at}.containers.{container}");
                if !support.images {
                    missing.push((format!("{at}.image"), "an image from a registry"));
                }
                if !spec.environment.is_empty() && !support.environment {
                    missing.push((format!("{at}.environment"), "environment variables"));
                }
                if !spec.clients.is_empty() && !support.clients {
                    missing.push((format!("{at}.clients"), "ports that are open to clients"));
                }
                if !spec.secrets.is_empty() && !support.secrets {
                    missing.push((format!("{at}.secrets"), "secrets"));
                }
            }
            for (path, what) in missing {
                let line = Some(file.line(&path));
                let why = format!("asks for {what}, which this cluster cannot give yet");
                self.block(Reason::Unsupported, Kind::Service, name, line, &why);
            }
        }
    }

    /// A file has only the names of secrets, so it cannot make one.
    fn secrets(&mut self, live: &Live) {
        let file = self.file;
        for (name, service) in &file.stack.services {
            let at = section(Kind::Service, name);
            let mut named = service.containers.iter().flat_map(|(container, spec)| {
                let at = format!("{at}.containers.{container}.secrets");
                let secrets = spec.secrets.iter();
                secrets.map(move |secret| (secret, format!("{at}.{secret}")))
            });
            let Some(known) = &live.secrets else {
                if let Some((_, path)) = named.next() {
                    let line = Some(file.line(&path));
                    let why =
                        "names a secret, and you may not see which secrets this project has. \
                               A project admin may";
                    self.block(Reason::SecretsHidden, Kind::Service, name, line, why);
                }
                continue;
            };
            for (secret, path) in named {
                if !known.iter().any(|row| row.name == *secret) {
                    let line = Some(file.line(&path));
                    let why = format!(
                        "names the secret {secret:?}, which this project does not have. Store its \
                         value first"
                    );
                    self.block(Reason::NoSecret, Kind::Service, name, line, &why);
                }
            }
        }
    }

    fn compare<T: Settings>(
        &mut self,
        kind: Kind,
        wanted: &BTreeMap<String, T>,
        live: &[Resource<T>],
        refused: impl Fn(&T, &T) -> Option<String>,
    ) {
        for (name, wanted) in wanted {
            let line = Some(self.file.line(&section(kind, name)));
            let same_name = || live.iter().filter(|row| row.name == *name);
            let mine: Vec<_> = same_name()
                .filter(|row| row.manager == Manager::Stack(self.stack))
                .collect();
            let staying: Vec<_> = mine.iter().filter(|row| !row.deleting).collect();
            let row = match staying.as_slice() {
                [row] => **row,
                [] => match self.free_name(kind, name, line, same_name()) {
                    Name::Free => {
                        let changes = self.changes(kind, name, None, Some(wanted));
                        self.steps.push(Step {
                            action: Action::Create,
                            kind,
                            name: name.clone(),
                            id: None,
                            version: None,
                            take_over: false,
                            changes,
                            replaces: None,
                            stops: false,
                            empty_volumes: Vec::new(),
                            lost_volumes: Vec::new(),
                            line,
                        });
                        continue;
                    }
                    Name::TakeOver(row) => row,
                    Name::Taken => continue,
                },
                _ => {
                    let why = "exists more than once in this stack. Delete the wrong one by its ID";
                    self.block(Reason::Duplicate, kind, name, line, why);
                    continue;
                }
            };
            self.update(kind, name, line, wanted, row, &refused);
        }
    }

    /// Whether a name that this stack does not have yet can be used.
    fn free_name<'l, T: 'l>(
        &mut self,
        kind: Kind,
        name: &str,
        line: Option<usize>,
        same_name: impl Iterator<Item = &'l Resource<T>>,
    ) -> Name<'l, T> {
        let mut rows: Vec<_> = same_name.collect();
        rows.sort_by_key(|row| row.id);
        if rows.is_empty() {
            return Name::Free;
        }
        let (reason, why) = if rows.iter().any(|row| row.deleting) {
            (
                Reason::BeingRemoved,
                "is still being removed. Try again when it is gone",
            )
        } else if rows.iter().any(|row| row.manager != Manager::Direct) {
            (
                Reason::OtherManager,
                "belongs to another stack. A stack that got a new name is a new stack and does \
                 not take over what the old one runs",
            )
        } else if rows.len() > 1 {
            (
                Reason::Duplicate,
                "exists more than once in this project. Delete or rename the others first",
            )
        } else if self.choices.take_over.contains(&choice(kind, name)) {
            return Name::TakeOver(rows[0]);
        } else {
            (Reason::NotManaged, "already exists and no stack manages it")
        };
        self.block(reason, kind, name, line, why);
        Name::Taken
    }

    fn update<T: Settings>(
        &mut self,
        kind: Kind,
        name: &str,
        line: Option<usize>,
        wanted: &T,
        row: &Resource<T>,
        refused: impl Fn(&T, &T) -> Option<String>,
    ) {
        if let Some(why) = row
            .spec
            .as_ref()
            .ok()
            .and_then(|spec| refused(wanted, spec))
        {
            self.block(Reason::CannotShrink, kind, name, line, &why);
            return;
        }
        let (changes, replaces) = match &row.spec {
            Ok(spec) => (self.changes(kind, name, Some(spec), Some(wanted)), None),
            Err(why) => (Vec::new(), Some(why.clone())),
        };
        let same = changes.is_empty() && replaces.is_none();
        let take_over = row.manager != Manager::Stack(self.stack) || row.drift.is_some();
        if same && !take_over {
            self.plan.unchanged.push(Item {
                kind,
                name: name.into(),
            });
            return;
        }
        if row.drift.is_some() && !same {
            self.by_hand(kind, name, line, "The file undoes that");
        }
        if row.published && !same {
            self.published(kind, name, line);
        }
        self.steps.push(Step {
            action: Action::Update,
            kind,
            name: name.into(),
            id: Some(row.id),
            version: Some(row.version),
            take_over,
            changes,
            replaces,
            stops: false,
            empty_volumes: Vec::new(),
            lost_volumes: Vec::new(),
            line,
        });
    }

    fn stops(&mut self, live: &[Resource<Service>]) {
        for step in &mut self.steps {
            let row = live.iter().find(|row| Some(row.id) == step.id);
            let (Some(row), Some(wanted)) = (row, self.file.stack.services.get(&step.name)) else {
                continue;
            };
            step.stops = match &row.spec {
                Ok(now) => {
                    !now.stopped
                        && (shape(now) != shape(wanted)
                            || service_ports(now) != service_ports(wanted))
                }
                // Its size is not known, so this can be more than it needs.
                Err(_) => !row.stopped,
            };
        }
    }

    fn moved_volumes(&mut self, live: &[Resource<Service>]) {
        let desired = &self.file.stack.services;
        for step in self
            .steps
            .iter_mut()
            .chain(&mut self.removals)
            .filter(|step| step.kind == Kind::Service)
        {
            let Some(Ok(prior)) = live
                .iter()
                .find(|row| row.id == step.id.unwrap_or_default())
                .map(|row| &row.spec)
            else {
                continue;
            };
            let transfers = mounts(prior).any(|(volume, _)| {
                desired.iter().any(|(receiver, spec)| {
                    *receiver != step.name && mounts(spec).any(|(target, _)| target == volume)
                })
            });
            step.stops |= !prior.stopped && transfers;
        }
    }

    /// A volume is found by its name. With another name it would stay behind,
    /// and its service would start with a new and empty one.
    fn empty_volumes(&mut self, live: &Live) {
        let wanted = &self.file.stack;
        let new: BTreeSet<String> = self
            .steps
            .iter()
            .filter(|step| step.kind == Kind::Volume && step.action == Action::Create)
            .map(|step| step.name.clone())
            .collect();
        // Volumes of this stack that the file does not have.
        let left: Vec<_> = live
            .volumes
            .iter()
            .filter(|row| {
                self.mine(row) && !row.deleting && !wanted.volumes.contains_key(&row.name)
            })
            .collect();
        // Each new name, with the name of the volume that was made for it.
        let mut renamed: BTreeMap<String, String> = BTreeMap::new();
        for name in &new {
            let made = |row: &&&Resource<Volume>| made_as(self.stack, Kind::Volume, name, row.id);
            if let Some(row) = left.iter().find(made) {
                renamed.insert(name.clone(), row.name.clone());
            }
        }
        for step in &mut self.steps {
            let row = live.services.iter().find(|row| Some(row.id) == step.id);
            let (Some(row), Some(service)) = (row, wanted.services.get(&step.name)) else {
                continue;
            };
            let gets: Vec<_> = mounts(service)
                .filter(|(name, _)| new.contains(*name))
                .collect();
            let Ok(now) = &row.spec else {
                // What it has is not known, so it may have data.
                step.empty_volumes = gets.iter().map(|(name, _)| (*name).clone()).collect();
                continue;
            };
            // The ID of an adopted volume does not tell its first name. That a
            // person changed it, and its directory, do.
            for (name, directory) in &gets {
                let before = mounts(now).find(|(before, place)| {
                    let changed =
                        |row: &&Resource<Volume>| row.name == **before && row.drift.is_some();
                    place == directory && left.iter().any(changed)
                });
                if let Some((before, _)) = before {
                    renamed
                        .entry((*name).clone())
                        .or_insert_with(|| before.clone());
                }
            }
            let stays = |name: &String| mounts(service).any(|(kept, _)| kept == name);
            let lost: BTreeSet<_> = mounts(now)
                .map(|(name, _)| name.clone())
                .filter(|name| !stays(name))
                .collect();
            step.lost_volumes = lost.into_iter().collect();
            if !step.lost_volumes.is_empty() {
                step.empty_volumes = gets.iter().map(|(name, _)| (*name).clone()).collect();
            }
        }
        for (name, now) in renamed {
            let line = Some(self.file.line(&section(Kind::Volume, &name)));
            let why = format!(
                "would be new and empty, because the volume with the data is called {now:?} now. \
                 Write that name in the file, or rename the volume back"
            );
            self.block(Reason::Renamed, Kind::Volume, &name, line, &why);
        }
    }

    fn by_hand(&mut self, kind: Kind, name: &str, line: Option<usize>, effect: &str) {
        if !self.choices.overwrite.contains(&choice(kind, name)) {
            let why = format!("was changed by hand. {effect}");
            self.block(Reason::ChangedByHand, kind, name, line, &why);
        }
    }

    fn published(&mut self, kind: Kind, name: &str, line: Option<usize>) {
        let why = "is published, and a published route cannot change. Withdraw it first";
        self.block(Reason::Published, kind, name, line, why);
    }

    /// What this stack manages and the file does not have.
    fn leftovers<T: Settings>(
        &mut self,
        kind: Kind,
        wanted: &BTreeMap<String, T>,
        live: &[Resource<T>],
    ) {
        let mut rows: Vec<_> = live.iter().collect();
        rows.sort_by_key(|row| (&row.name, row.id));
        let data = kind == Kind::Volume;
        for row in rows {
            let name = row.name.as_str();
            let released = self.released(kind, row);
            if !self.mine(row) && !released || wanted.contains_key(name) {
                continue;
            }
            if row.deleting {
                self.plan.being_removed.push(Item {
                    kind,
                    name: name.into(),
                });
                continue;
            }
            let chosen = if data {
                self.choices.delete_volumes.contains(name)
            } else {
                self.choices.remove.contains(&choice(kind, name))
            };
            if released && !chosen {
                self.plan.released.push(Released {
                    kind,
                    name: name.into(),
                    id: row.id,
                    version: row.version,
                });
                continue;
            }
            if data && !chosen {
                self.plan.kept_volumes.push(name.into());
                continue;
            }
            // A name is all that was agreed to, so it has to mean one volume.
            if (data || released) && staying(live, name) > 1 {
                continue;
            }
            if row.drift.is_some() && !data {
                self.by_hand(
                    kind,
                    name,
                    None,
                    "The file does not have it, so it is removed",
                );
            }
            if row.published {
                self.published(kind, name, None);
            }
            self.removals.push(Step {
                action: Action::Remove,
                kind,
                name: name.into(),
                id: Some(row.id),
                version: Some(row.version),
                take_over: false,
                changes: Vec::new(),
                replaces: None,
                stops: false,
                empty_volumes: Vec::new(),
                lost_volumes: Vec::new(),
                line: None,
            });
        }
    }

    /// Reports every choice that has no effect or no single meaning.
    fn choices(&mut self, live: &Live) {
        let (file, choices) = (self.file, self.choices);
        let stack = &file.stack;
        for name in &choices.delete_volumes {
            let kind = Kind::Volume;
            if stack.volumes.contains_key(name) {
                let line = Some(file.line(&section(kind, name)));
                let why = "is still in the file. Take it out before deleting its data";
                self.block(Reason::StillInFile, kind, name, line, why);
            } else if !self.has(kind, &live.volumes, name) {
                let why = "is not in this stack, so it cannot be deleted. Check the name, or \
                           leave it out when the volume is already gone";
                self.block(Reason::NothingToChoose, kind, name, None, why);
            } else if staying(&live.volumes, name) > 1 {
                let why = "exists more than once in this project, and its name can mean either. \
                           Delete the right one by its ID";
                self.block(Reason::Duplicate, kind, name, None, why);
            }
        }
        for Item { kind, name } in &choices.remove {
            let (known, same) = match kind {
                Kind::Volume => (false, 0),
                Kind::Service => {
                    let known = self.has(*kind, &live.services, name);
                    (known, staying(&live.services, name))
                }
                Kind::Route => {
                    let known = self.has(*kind, &live.routes, name);
                    (known, staying(&live.routes, name))
                }
            };
            let in_file = stack.services.contains_key(name) && *kind == Kind::Service
                || stack.routes.contains_key(name) && *kind == Kind::Route;
            if *kind == Kind::Volume {
                let why = "has data, so deleting it is a choice of its own";
                self.block(Reason::NothingToChoose, *kind, name, None, why);
            } else if in_file {
                let line = Some(file.line(&section(*kind, name)));
                let why = "is still in the file. Take it out before removing it";
                self.block(Reason::StillInFile, *kind, name, line, why);
            } else if !known {
                let why = "was not made by this stack, so it cannot be removed. Check the name, \
                           or leave it out when it is already gone";
                self.block(Reason::NothingToChoose, *kind, name, None, why);
            } else if same > 1 {
                let why = "exists more than once in this project, and its name can mean either. \
                           Delete the right one by its ID";
                self.block(Reason::Duplicate, *kind, name, None, why);
            }
        }
        for item in &choices.overwrite {
            let Item { kind, name } = item;
            let known = match kind {
                Kind::Volume => self.has(*kind, &live.volumes, name),
                Kind::Service => self.has(*kind, &live.services, name),
                Kind::Route => self.has(*kind, &live.routes, name),
            };
            // What is taken over can have been changed by hand as well. A
            // wrong name is reported as one to take over.
            if !known && !choices.take_over.contains(item) {
                let why = "is not in this stack, so there is nothing to overwrite. Check the name";
                self.block(Reason::NothingToChoose, *kind, name, None, why);
            }
        }
        for Item { kind, name } in &choices.take_over {
            let known = match kind {
                Kind::Volume => stack.volumes.contains_key(name) && exists(&live.volumes, name),
                Kind::Service => stack.services.contains_key(name) && exists(&live.services, name),
                Kind::Route => stack.routes.contains_key(name) && exists(&live.routes, name),
            };
            if !known {
                let why =
                    "is not both in the file and in the project, so there is nothing to take \
                           over. Check the name";
                self.block(Reason::NothingToChoose, *kind, name, None, why);
            }
        }
    }

    fn mine<T>(&self, row: &Resource<T>) -> bool {
        row.manager == Manager::Stack(self.stack)
    }

    /// Whether this stack made it and nothing manages it now.
    fn released<T>(&self, kind: Kind, row: &Resource<T>) -> bool {
        row.manager == Manager::Direct && made_as(self.stack, kind, &row.name, row.id)
    }

    fn has<T>(&self, kind: Kind, live: &[Resource<T>], name: &str) -> bool {
        live.iter()
            .any(|row| row.name == name && (self.mine(row) || self.released(kind, row)))
    }

    fn changes<T: Settings>(
        &self,
        kind: Kind,
        name: &str,
        from: Option<&T>,
        to: Option<&T>,
    ) -> Vec<Change> {
        let rows = |spec: Option<&T>| -> BTreeMap<String, Setting> {
            spec.map(Settings::settings)
                .unwrap_or_default()
                .into_iter()
                .map(|setting| (setting.path.clone(), setting))
                .collect()
        };
        let new = from.is_none();
        let (from, to) = (rows(from), rows(to));
        let paths: BTreeSet<_> = from.keys().chain(to.keys()).collect();
        let shown = |setting: &Setting| {
            if setting.hidden {
                HIDDEN.into()
            } else {
                setting.value.clone()
            }
        };
        paths
            .into_iter()
            .filter_map(|path| {
                let (before, after) = (from.get(path), to.get(path));
                let same = before.map(|row| &row.value) == after.map(|row| &row.value);
                if same || new && after.is_some_and(|row| row.implied) {
                    return None;
                }
                Some(Change {
                    setting: path.clone(),
                    from: before.map(shown),
                    to: after.map(shown),
                    hidden: before.or(after).is_some_and(|row| row.hidden),
                    line: Some(self.file.line(&format!("{}.{path}", section(kind, name)))),
                })
            })
            .collect()
    }

    fn finish(mut self) -> Plan {
        self.steps.append(&mut self.removals);
        self.plan.steps = self.steps;
        self.plan.state = if !self.plan.blockers.is_empty() {
            State::Blocked
        } else if !self.plan.steps.is_empty() {
            State::Ready
        } else {
            State::Matches
        };
        self.plan.blockers.sort_by(|a, b| {
            let key = |row: &Blocker| (row.line.unwrap_or(usize::MAX), row.kind, row.reason);
            (key(a), &a.name, &a.message).cmp(&(key(b), &b.name, &b.message))
        });
        self.plan
    }
}

fn exists<T>(live: &[Resource<T>], name: &str) -> bool {
    live.iter().any(|row| row.name == name)
}

/// How many resources have this name and are not on their way out.
fn staying<T>(live: &[Resource<T>], name: &str) -> usize {
    live.iter()
        .filter(|row| row.name == name && !row.deleting)
        .count()
}

enum Name<'l, T> {
    Free,
    TakeOver(&'l Resource<T>),
    Taken,
}

impl Plan {
    /// Whether it may be applied.
    pub fn ready(&self) -> bool {
        self.state != State::Blocked
    }

    /// Whether something that runs is removed, stops while it changes, or
    /// loses the data that it has now. Ask before applying such a plan.
    pub fn interrupts(&self) -> bool {
        self.steps.iter().any(|step| {
            step.stops
                || !step.empty_volumes.is_empty()
                || !step.lost_volumes.is_empty()
                || step.action == Action::Remove
        })
    }

    /// Whether the project already matches the file.
    pub fn matches(&self) -> bool {
        self.state == State::Matches
    }

    /// The form for programs. It carries IDs and versions, which the text
    /// leaves out.
    pub fn json(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("a plan is plain data")
    }
}

impl Route {
    /// The value of `to` in a file.
    pub fn target(&self) -> String {
        format!("{}/{}", self.service, self.port)
    }
}
