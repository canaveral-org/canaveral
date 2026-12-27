//! Compares a stack file with what a project runs. The same input always
//! gives the same plan, in the same order and the same words.

use crate::{
    live::{resource_id, stack_id},
    model::{Setting, Settings},
    Bytes, File, Kind, Live, Manager, Resource, Route, Volume,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{self, Write as _},
    str::FromStr,
};
use uuid::Uuid;

/// How many earlier lives of a name are checked for a removal that stopped
/// halfway.
const EARLIER_ATTEMPTS: u32 = 64;
const HIDDEN: &str = "(hidden)";

/// What the cluster can do. A file that asks for more is refused, because a
/// setting without an effect is worse than an error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Support {
    pub environment: bool,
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
    CannotShrink,
    StillInFile,
    /// A choice names something that is not there.
    NothingToChoose,
}

/// Why the plan cannot be carried out as it is.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocker {
    pub reason: Reason,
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
/// released it to keep it. Delete it only with proof of the first.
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
    let stack = &file.stack;
    planner.compare(Kind::Volume, &stack.volumes, &live.volumes, shrinks);
    planner.compare(Kind::Service, &stack.services, &live.services, |_, _| None);
    planner.compare(Kind::Route, &stack.routes, &live.routes, |_, _| None);
    // Nothing is removed before what replaces it exists, and nothing while
    // something that is also going still uses it.
    planner.leftovers(Kind::Route, &stack.routes, &live.routes);
    planner.leftovers(Kind::Service, &stack.services, &live.services);
    planner.leftovers(Kind::Volume, &stack.volumes, &live.volumes);
    planner.choices(live);
    planner.finish()
}

fn shrinks(wanted: &Volume, live: &Volume) -> Option<String> {
    let (wanted, live): (Bytes, Bytes) = (wanted.size, live.size);
    (wanted < live).then(|| {
        format!("is {live} and cannot become smaller. Write size: {live}, or make a new volume")
    })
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
        self.plan.blockers.push(Blocker {
            reason,
            kind,
            name: name.into(),
            line,
            message: format!("{kind} {name:?} {why}"),
        });
    }

    fn unsupported(&mut self, support: Support) {
        let file = self.file;
        for (name, service) in &file.stack.services {
            let at = section(Kind::Service, name);
            let mut missing = Vec::new();
            if service.internet && !support.internet {
                missing.push((format!("{at}.internet"), "internet access"));
            }
            for (container, spec) in &service.containers {
                let at = format!("{at}.containers.{container}");
                if !spec.environment.is_empty() && !support.environment {
                    missing.push((format!("{at}.environment"), "environment variables"));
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
                "is still being removed. Run this again when it is gone".into(),
            )
        } else if rows.iter().any(|row| row.manager != Manager::Direct) {
            (
                Reason::OtherManager,
                "belongs to another stack. A stack that got a new name is a new stack and does \
                 not take over what the old one runs"
                    .into(),
            )
        } else if rows.len() > 1 {
            (
                Reason::Duplicate,
                "exists more than once in this project. Delete or rename the others first".into(),
            )
        } else if self.choices.take_over.contains(&choice(kind, name)) {
            return Name::TakeOver(rows[0]);
        } else {
            let why = format!(
                "already exists and no stack manages it. To let this stack manage it, add \
                 --adopt {}",
                choice(kind, name)
            );
            (Reason::NotManaged, why)
        };
        self.block(reason, kind, name, line, &why);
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
        let changes = match &row.spec {
            Ok(spec) => self.changes(kind, name, Some(spec), Some(wanted)),
            Err(why) => vec![Change {
                setting: String::new(),
                from: Some(why.clone()),
                to: Some("the settings in the file".into()),
                hidden: false,
                line,
            }],
        };
        let take_over = row.manager != Manager::Stack(self.stack) || row.drift.is_some();
        if changes.is_empty() && !take_over {
            self.plan.unchanged.push(Item {
                kind,
                name: name.into(),
            });
            return;
        }
        if row.drift.is_some() && !changes.is_empty() {
            self.by_hand(kind, name, line, "Applying undoes that");
        }
        if row.published && !changes.is_empty() {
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
            line,
        });
    }

    fn by_hand(&mut self, kind: Kind, name: &str, line: Option<usize>, effect: &str) {
        let choice = choice(kind, name);
        if !self.choices.overwrite.contains(&choice) {
            let why = format!("was changed by hand. {effect}. To do it, add --overwrite {choice}");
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
            if released {
                self.plan.released.push(Released {
                    kind,
                    name: name.into(),
                    id: row.id,
                    version: row.version,
                });
                continue;
            }
            if data && !self.choices.delete_volumes.contains(name) {
                self.plan.kept_volumes.push(name.into());
                continue;
            }
            // A name is all that was agreed to, so it has to mean one volume.
            if data && staying(live, name) > 1 {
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
                let why = "is not in this stack, so --delete-volume cannot delete it. Check the \
                           name, or leave it out when the volume is already gone";
                self.block(Reason::NothingToChoose, kind, name, None, why);
            } else if staying(&live.volumes, name) > 1 {
                let why = "exists more than once in this project, and --delete-volume can mean \
                           either. Delete the right one by its ID";
                self.block(Reason::Duplicate, kind, name, None, why);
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
                let why =
                    "is not in this stack, so --overwrite has nothing to undo. Check the name";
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
                let why = "is not both in the file and in the project, so --adopt has nothing to \
                           take over. Check the name";
                self.block(Reason::NothingToChoose, *kind, name, None, why);
            }
        }
    }

    fn mine<T>(&self, row: &Resource<T>) -> bool {
        row.manager == Manager::Stack(self.stack)
    }

    /// Whether this stack made it and nothing manages it now.
    fn released<T>(&self, kind: Kind, row: &Resource<T>) -> bool {
        row.manager == Manager::Direct
            && (0..EARLIER_ATTEMPTS)
                .any(|attempt| resource_id(self.stack, kind, &row.name, attempt) == row.id)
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

/// The form for people. `file` is the name to show in front of a line number.
pub struct Text<'a> {
    pub plan: &'a Plan,
    pub file: &'a str,
}

impl fmt::Display for Text<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { plan, file } = self;
        let count = |action| {
            plan.steps
                .iter()
                .filter(|step| step.action == action)
                .count()
        };
        if plan.matches() {
            writeln!(out, "Stack {} already matches the file.", plan.stack)?;
        } else {
            writeln!(
                out,
                "Stack {}: {} to create, {} to change, {} to remove, {} unchanged.",
                plan.stack,
                count(Action::Create),
                count(Action::Update),
                count(Action::Remove),
                plan.unchanged.len()
            )?;
        }
        for step in &plan.steps {
            let (sign, note) = match step.action {
                Action::Create => ('+', ""),
                Action::Update if step.take_over => ('~', " (this stack takes it over)"),
                Action::Update => ('~', ""),
                Action::Remove if step.kind == Kind::Volume => ('-', " (deletes its data)"),
                Action::Remove => ('-', ""),
            };
            writeln!(out, "\n{sign} {} {}{note}", step.kind, safe(&step.name))?;
            for change in &step.changes {
                let value = |value: &Option<String>| match value {
                    Some(value) => safe(value),
                    None => "(none)".into(),
                };
                let mut row = String::from("    ");
                if !change.setting.is_empty() {
                    write!(row, "{}: ", change.setting)?;
                }
                if step.action == Action::Create {
                    row += &value(&change.to);
                } else {
                    write!(row, "{} -> {}", value(&change.from), value(&change.to))?;
                }
                writeln!(out, "{row}")?;
            }
        }
        if !plan.kept_volumes.is_empty() {
            writeln!(out, "\nKept, although the file does not have them:")?;
            for name in &plan.kept_volumes {
                let name = safe(name);
                writeln!(
                    out,
                    "    volume {name}. To delete it and its data, add --delete-volume {name}"
                )?;
            }
        }
        if !plan.being_removed.is_empty() {
            writeln!(out, "\nStill being removed since an earlier run:")?;
            for item in &plan.being_removed {
                writeln!(out, "    {} {}", item.kind, safe(&item.name))?;
            }
        }
        if !plan.released.is_empty() {
            writeln!(
                out,
                "\nNot managed by this stack anymore. Applying deletes only what an earlier run was \
                 deleting:"
            )?;
            for item in &plan.released {
                writeln!(out, "    {} {}", item.kind, safe(&item.name))?;
            }
        }
        if !plan.blockers.is_empty() {
            writeln!(out, "\nThis cannot be applied yet:")?;
            for blocker in &plan.blockers {
                match blocker.line {
                    Some(line) => writeln!(out, "    {file}:{line}: {}", blocker.message)?,
                    None => writeln!(out, "    {}", blocker.message)?,
                }
            }
        }
        Ok(())
    }
}

/// Text from the cluster cannot move the cursor or colour the terminal.
fn safe(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.into()
            }
        })
        .collect()
}

impl Route {
    /// The value of `to` in a file.
    pub fn target(&self) -> String {
        format!("{}/{}", self.service, self.port)
    }
}
