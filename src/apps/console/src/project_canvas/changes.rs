//! The lines between services and volumes that someone drew or took away here
//! and that are not applied yet. Nothing in the project changes before they
//! are, and all of those of one service go into one edit, so it restarts once.

use std::collections::{BTreeMap, BTreeSet};

use canaveral_sdk::types::{Id, ServiceResource};

use super::progress::BlockProgress;
use crate::model::volume_use::PER_CONTAINER;

/// Where a service finds a volume: the container by its name, because others
/// may come before it meanwhile, and a folder in it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Folder {
    pub container: String,
    pub path: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Change {
    Attach(Folder),
    Detach,
}

/// A line by its ends: the service and the volume.
pub(super) type Ends = (Id, Id);

#[derive(Clone, Debug, PartialEq)]
enum Stage {
    Draft,
    Sending,
    Conflict(String),
    /// It is a draft again, and this is why.
    Failed(String),
}

/// Every change that waits, by its line.
#[derive(Default)]
pub(super) struct Changes(
    BTreeMap<Ends, (Change, Stage)>,
    Hidden,
    BTreeMap<Ends, Folder>,
);

/// The lines that the canvas could not draw for now, such as while nothing
/// answers.
type Hidden = BTreeSet<Ends>;

impl Changes {
    pub(super) fn add(&mut self, line: Ends, change: Change) {
        self.0.insert(line, (change, Stage::Draft));
        self.1.remove(&line);
    }

    /// The changes as text, to keep them until they are applied: each on a line
    /// of its own, with what it does, the service, the volume, the folder and the
    /// container.
    /// `None` when nothing waits.
    pub(super) fn written(&self) -> Option<String> {
        let lines = self
            .0
            .iter()
            .map(|((service, volume), (change, _))| match change {
                Change::Attach(Folder { container, path }) => {
                    format!("attach {service} {volume} {path} {container}\n")
                }
                Change::Detach => format!("detach {service} {volume}\n"),
            });
        let sources = self.2.iter().map(|((service, volume), folder)| {
            let path = if folder.path.is_empty() {
                "-"
            } else {
                &folder.path
            };
            format!(
                "volume-source {service} {volume} {path} {}\n",
                folder.container
            )
        });
        (!self.0.is_empty()).then(|| lines.chain(sources).collect())
    }

    /// Adds the changes of [`Self::written`] that are not here. What cannot be
    /// read is left out.
    pub(super) fn read(&mut self, written: &str) {
        for (line, change) in written.lines().filter_map(read_line) {
            if !self.has(line) {
                self.add(line, change);
            }
        }
        for source in written
            .lines()
            .filter_map(|line| line.strip_prefix("volume-source "))
        {
            let mut fields = source.splitn(4, ' ');
            let received = fields
                .next()
                .and_then(|service| service.parse().ok())
                .zip(fields.next().and_then(|volume| volume.parse().ok()));
            let Some(line) = received.filter(|line| self.has(*line)) else {
                continue;
            };
            match (fields.next(), fields.next()) {
                (Some(path), Some(container)) if !container.is_empty() => {
                    let path = if path == "-" {
                        String::new()
                    } else {
                        path.to_owned()
                    };
                    self.2.insert(
                        line,
                        Folder {
                            container: container.into(),
                            path,
                        },
                    );
                }
                _ => {}
            }
        }
    }

    /// Hears which lines the canvas has drawn, when it was asked for all.
    pub(super) fn shown(&mut self, drawn: &BTreeSet<Ends>) {
        let lines = self.0.keys().copied();
        self.1 = lines.filter(|line| !drawn.contains(line)).collect();
    }

    /// Forgets the changes whose line is not among `drawn` any more. One that
    /// could not be drawn was not taken back.
    pub(super) fn keep(&mut self, drawn: &BTreeSet<Ends>) {
        let hidden = &self.1;
        self.0.retain(|line, (_, stage)| {
            drawn.contains(line) || hidden.contains(line) || matches!(stage, Stage::Conflict(_))
        });
        self.2.retain(|line, _| self.0.contains_key(line));
    }

    pub(super) fn remove(&mut self, line: Ends) {
        self.0.remove(&line);
        self.2.remove(&line);
    }

    /// Every change by its line, to go through while they change.
    pub(super) fn all(&self) -> Vec<(Ends, Change)> {
        let all = self.0.iter();
        all.map(|(line, (change, _))| (*line, change.clone()))
            .collect()
    }

    pub(super) fn block_progress(&self) -> impl Iterator<Item = (Id, BlockProgress)> + '_ {
        self.0.iter().map(|(&(service, _), (_, stage))| {
            let progress = match stage {
                Stage::Draft => BlockProgress::Draft,
                Stage::Sending => BlockProgress::Applying,
                Stage::Failed(_) => BlockProgress::Failed,
                Stage::Conflict(_) => BlockProgress::Choice,
            };
            (service, progress)
        })
    }

    /// The lines of this service that change.
    pub(super) fn lines(&self, service: Id) -> Vec<Ends> {
        let ours = self.0.keys().filter(|(of, _)| *of == service);
        ours.copied().collect()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    #[cfg(test)]
    pub(super) fn is_sending(&self) -> bool {
        self.0.values().any(|(_, stage)| *stage == Stage::Sending)
    }

    pub(super) fn has(&self, line: Ends) -> bool {
        self.0.contains_key(&line)
    }

    /// Whether a service is about to get this volume.
    pub(super) fn attaches(&self, volume: Id) -> bool {
        let mut changes = self.0.iter();
        changes.any(|((_, of), (change, _))| *of == volume && matches!(change, Change::Attach(_)))
    }

    /// The services that change, each once.
    pub(super) fn services(&self) -> BTreeSet<Id> {
        self.0.keys().map(|(service, _)| *service).collect()
    }

    pub(super) fn ready_services(&self) -> BTreeSet<Id> {
        self.0
            .keys()
            .filter(|line| self.ready(**line))
            .map(|(service, _)| *service)
            .collect()
    }

    pub(super) fn ready(&self, line: Ends) -> bool {
        self.0
            .get(&line)
            .is_some_and(|(_, stage)| matches!(stage, Stage::Draft | Stage::Failed(_)))
    }

    pub(super) fn saving(&self, line: Ends) -> bool {
        self.0
            .get(&line)
            .is_some_and(|(_, stage)| *stage == Stage::Sending)
    }

    pub(super) fn conflict(&self, line: Ends) -> Option<&str> {
        match self.0.get(&line).map(|(_, stage)| stage) {
            Some(Stage::Conflict(why)) => Some(why),
            _ => None,
        }
    }

    pub(super) fn mark_conflict(&mut self, line: Ends, why: String) {
        self.set(&[line], &Stage::Conflict(why));
    }

    pub(super) fn baseline(&self, line: Ends) -> Option<&Folder> {
        self.2.get(&line)
    }

    pub(super) fn rebase(&mut self, line: Ends, folder: Option<Folder>) {
        self.set(&[line], &Stage::Draft);
        if let Some(folder) = folder {
            self.2.insert(line, folder);
        } else {
            self.2.remove(&line);
        }
    }

    pub(super) fn sendable(&self, service: Id) -> impl Iterator<Item = (Id, &Change)> {
        self.0.iter().filter_map(move |(&line, (change, _))| {
            (line.0 == service && self.ready(line)).then_some((line.1, change))
        })
    }

    /// What changes for this service, by volume.
    pub(super) fn of(&self, service: Id) -> Vec<(Id, &Change)> {
        let ours = self.0.iter().filter(|((of, _), _)| *of == service);
        ours.map(|((_, volume), (change, _))| (*volume, change))
            .collect()
    }

    /// The edit of this service is on its way.
    pub(super) fn send(&mut self, service: Id, include: impl Fn(Id) -> bool) {
        let lines: Vec<_> = self
            .sendable(service)
            .filter(|(volume, _)| include(*volume))
            .map(|(volume, _)| (service, volume))
            .collect();
        self.set(&lines, &Stage::Sending);
    }

    /// The edit of this service did not happen, so its changes wait again.
    /// Answers which those are.
    pub(super) fn fail(&mut self, service: Id, why: &str) -> Vec<Ends> {
        let mut lines = self.sent(service);
        if lines.is_empty() {
            // It was refused before it was sent.
            lines = self
                .sendable(service)
                .map(|(volume, _)| (service, volume))
                .collect();
        }
        self.set(&lines, &Stage::Failed(why.into()));
        lines
    }

    /// The lines that are in the edit of this service. One that was drawn since
    /// is not.
    fn sent(&self, service: Id) -> Vec<Ends> {
        let mut lines = self.lines(service);
        lines.retain(|line| self.0[line].1 == Stage::Sending);
        lines
    }

    /// The edit of this service happened. Answers which lines changed.
    #[cfg(test)]
    pub(super) fn applied(&mut self, service: Id) -> Vec<Ends> {
        let done = self.sent(service);
        for line in &done {
            self.remove(*line);
        }
        done
    }

    fn set(&mut self, lines: &[Ends], to: &Stage) {
        for line in lines {
            if let Some((_, stage)) = self.0.get_mut(line) {
                stage.clone_from(to);
            }
        }
    }

    /// Why the last edit of this service failed.
    pub(super) fn failure(&self, service: Id) -> Option<&str> {
        self.0.iter().find_map(|((of, _), (_, stage))| match stage {
            Stage::Failed(why) if *of == service => Some(why.as_str()),
            _ => None,
        })
    }

    pub(super) fn failure_for(&self, line: Ends) -> Option<&str> {
        match self.0.get(&line).map(|(_, stage)| stage) {
            Some(Stage::Failed(why)) => Some(why),
            _ => None,
        }
    }
}

fn read_line(line: &str) -> Option<(Ends, Change)> {
    let (what, line) = line.split_once(' ')?;
    let mut parts = line.splitn(4, ' ');
    let ends = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    let change = match (what, parts.next(), parts.next()) {
        ("detach", None, None) => Change::Detach,
        ("attach", Some(path), Some(container)) if !container.is_empty() => {
            let path = folder(path, &BTreeSet::new()).ok()?;
            let container = container.to_owned();
            Change::Attach(Folder { container, path })
        }
        _ => return None,
    };
    Some((ends, change))
}

/// The folders of a container that hold a volume, without those that a draft
/// takes it from. `None` without that container.
fn held(service: &ServiceResource, container: &str, changes: &Changes) -> Option<BTreeSet<String>> {
    let leaving = |volume: Id| {
        let changes = changes.of(service.id);
        let mut changes = changes.iter();
        changes.any(|(of, change)| *of == volume && **change == Change::Detach)
    };
    let mut containers = service.spec.workload.config.containers.iter();
    let container = containers.find(|known| known.name == container)?;
    let staying = container.volumes.iter().filter(|used| !leaving(used.id));
    Some(
        staying
            .filter_map(|used| used.destination.clone())
            .collect(),
    )
}

/// The folders of a container that a volume cannot take: those that hold a
/// volume, and those that another draft is for.
pub(super) fn taken(
    service: &ServiceResource,
    container: &str,
    changes: &Changes,
) -> BTreeSet<String> {
    let mut taken = held(service, container, changes).unwrap_or_default();
    for (_, change) in changes.of(service.id) {
        match change {
            Change::Attach(folder) if folder.container == container => {
                taken.insert(folder.path.clone());
            }
            _ => {}
        }
    }
    taken
}

/// Whether the folder of a draft can still be had, as the service is now.
pub(super) fn fits(
    service: &ServiceResource,
    folder: &Folder,
    changes: &Changes,
) -> Result<(), BadFolder> {
    match held(service, &folder.container, changes) {
        None => Err(BadFolder::Container),
        Some(held) if held.contains(&folder.path) => Err(BadFolder::Taken),
        Some(_) => Ok(()),
    }
}

/// A folder that is free, to start from.
pub(super) fn free(taken: &BTreeSet<String>) -> String {
    let first = std::iter::once("/data".to_owned());
    let more = (2..).map(|number| format!("/data-{number}"));
    first
        .chain(more)
        .find(|path| !taken.contains(path))
        .expect("numbers do not end")
}

/// Why a volume cannot be in this folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BadFolder {
    /// It is not one folder at the top, in small letters.
    Form,
    /// The system of the container is in it.
    System,
    Taken,
    /// The container that it is in is gone.
    Container,
    /// The container has no room for one more.
    Full,
}

/// The folders that belong to the system of a container. The API refuses them
/// too, without saying which part of a service was wrong.
const SYSTEM: [&str; 19] = [
    "bin",
    "boot",
    "dev",
    "etc",
    "home",
    "lib",
    "lib32",
    "lib64",
    "libx32",
    "lost-found",
    "opt",
    "proc",
    "root",
    "run",
    "sbin",
    "sys",
    "tmp",
    "usr",
    "var",
];

/// The folder that someone typed, such as "/data" or "data".
pub(super) fn folder(typed: &str, taken: &BTreeSet<String>) -> Result<String, BadFolder> {
    let typed = typed.trim();
    let name = typed.strip_prefix('/').unwrap_or(typed);
    let name = name.strip_suffix('/').unwrap_or(name);
    let small = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if !(1..=63).contains(&name.len())
        || !name.starts_with(|c: char| c.is_ascii_lowercase())
        || !name.chars().all(small)
    {
        return Err(BadFolder::Form);
    }
    if SYSTEM.contains(&name) {
        return Err(BadFolder::System);
    }
    let path = format!("/{name}");
    if taken.contains(&path) {
        return Err(BadFolder::Taken);
    }
    if taken.len() >= PER_CONTAINER {
        return Err(BadFolder::Full);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(number: u8) -> Id {
        format!("00000000-0000-4000-8000-0000000000{number:02x}")
            .parse()
            .unwrap()
    }

    fn at(path: &str) -> Change {
        Change::Attach(Folder {
            container: "api".into(),
            path: path.into(),
        })
    }

    #[test]
    fn the_changes_of_one_service_go_and_fail_together() {
        let (api, web) = (id(1), id(2));
        let mut changes = Changes::default();
        changes.add((api, id(11)), at("/data"));
        changes.add((api, id(12)), Change::Detach);
        changes.add((web, id(13)), at("/data"));
        assert_eq!(changes.services(), BTreeSet::from([api, web]));
        assert!(changes.attaches(id(11)));
        assert!(!changes.attaches(id(12)), "it is taken away");
        let of_api = [(id(11), &at("/data")), (id(12), &Change::Detach)];
        assert_eq!(changes.of(api), of_api);

        changes.send(api, |_| true);
        assert!(changes.is_sending());
        changes.fail(api, "Refused.");
        assert!(!changes.is_sending());
        assert_eq!(changes.failure(api), Some("Refused."));
        assert_eq!(changes.failure(web), None);
        assert_eq!(changes.len(), 3, "what failed still waits");

        // Drawing it again is a new try.
        changes.add((api, id(11)), at("/files"));
        changes.add((api, id(12)), Change::Detach);
        assert_eq!(changes.failure(api), None);
        assert_eq!(changes.applied(api), [], "nothing was sent");
        changes.send(api, |_| true);
        // Drawn while the edit is on its way, so it is not in it.
        changes.add((api, id(14)), at("/later"));
        assert_eq!(changes.applied(api), [(api, id(11)), (api, id(12))]);
        assert_eq!(changes.of(api), [(id(14), &at("/later"))]);
        assert_eq!(changes.services(), BTreeSet::from([api, web]));
    }

    #[test]
    fn a_failed_edit_leaves_what_was_drawn_since_alone() {
        let mut changes = Changes::default();
        changes.add((id(1), id(11)), at("/data"));
        changes.send(id(1), |_| true);
        changes.add((id(1), id(12)), at("/files"));
        let failed = changes.fail(id(1), "Refused.");
        assert_eq!(failed, [(id(1), id(11))]);
        // A canvas that refuses to send refuses all of it.
        let refused = changes.fail(id(1), "Refused.");
        assert_eq!(refused, [(id(1), id(11)), (id(1), id(12))]);
    }

    #[test]
    fn a_change_goes_with_its_line() {
        let mut changes = Changes::default();
        changes.add((id(1), id(11)), at("/data"));
        changes.add((id(1), id(12)), at("/files"));
        changes.keep(&BTreeSet::from([(id(1), id(12))]));
        assert!(!changes.has((id(1), id(11))));
        assert!(changes.has((id(1), id(12))));
    }

    #[test]
    fn a_change_that_could_not_be_drawn_is_not_taken_back() {
        let (hidden, other) = ((id(1), id(11)), (id(2), id(12)));
        let mut changes = Changes::default();
        changes.add(hidden, at("/data"));
        changes.add(other, at("/data"));
        changes.shown(&BTreeSet::from([other]));
        // Someone takes the other one back.
        changes.keep(&BTreeSet::new());
        assert!(changes.has(hidden));
        assert!(!changes.has(other));
        // Once it is drawn, it goes with its line too.
        changes.shown(&BTreeSet::from([hidden]));
        changes.keep(&BTreeSet::new());
        assert!(changes.is_empty());
    }

    #[test]
    fn what_is_written_is_read_again() {
        let mut changes = Changes::default();
        assert_eq!(changes.written(), None);
        changes.add((id(1), id(11)), at("/data"));
        changes.add((id(1), id(12)), Change::Detach);
        changes.add((id(2), id(13)), at("/files"));
        // An edit that is on its way may still fail.
        changes.send(id(1), |_| true);
        let written = changes.written().unwrap();
        let mut again = Changes::default();
        again.read(&written);
        assert_eq!(again.all(), changes.all());
        assert!(!again.is_sending());

        // What was drawn since stays as it is.
        let mut later = Changes::default();
        later.add((id(1), id(11)), at("/later"));
        later.read(&written);
        assert_eq!(later.len(), 3);
        assert_eq!(
            later.of(id(1)),
            [(id(11), &at("/later")), (id(12), &Change::Detach)]
        );
    }

    #[test]
    fn what_cannot_be_read_is_left_out() {
        let (service, volume) = (id(1), id(11));
        let mut changes = Changes::default();
        for line in [
            String::new(),
            "something else".into(),
            format!("detach {service}"),
            format!("detach {service} {volume} "),
            format!("attach {service} {volume}"),
            format!("attach {service} {volume} /data"),
            format!("attach {service} {volume} /data "),
            format!("attach {service} {volume} /etc api"),
            format!("attach {service} {volume} /../data api"),
            format!("take {service} {volume}"),
        ] {
            changes.read(&line);
            assert_eq!(changes.all(), [], "{line:?}");
        }
        changes.read(&format!("nothing\nattach {service} {volume} /data api\n"));
        assert_eq!(changes.all(), [((service, volume), at("/data"))]);
    }

    #[test]
    fn a_folder_is_one_that_the_api_takes() {
        let taken = BTreeSet::from(["/data".to_owned()]);
        for (typed, path) in [
            ("/files", "/files"),
            (" files/ ", "/files"),
            ("/data-2", "/data-2"),
        ] {
            assert_eq!(folder(typed, &taken).as_deref(), Ok(path), "{typed:?}");
        }
        let long = "v".repeat(64);
        for typed in [
            "", "/", "//a", "/a/b", "/Data", "/2", "/-a", "/a b", "/é", &long,
        ] {
            assert_eq!(folder(typed, &taken), Err(BadFolder::Form), "{typed:?}");
        }
        for typed in SYSTEM {
            assert_eq!(folder(typed, &taken), Err(BadFolder::System), "{typed:?}");
        }
        assert_eq!(folder("data", &taken), Err(BadFolder::Taken));
        let full: BTreeSet<_> = (0..PER_CONTAINER)
            .map(|one| format!("/data-{one}"))
            .collect();
        assert_eq!(folder("data", &full), Err(BadFolder::Full));
        assert_eq!(free(&taken), "/data-2");
        assert_eq!(free(&BTreeSet::new()), "/data");
    }
}
