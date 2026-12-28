//! The lines between services and volumes that someone drew or took away here
//! and that are not applied yet. Nothing in the project changes before they
//! are, and all of those of one service go into one edit, so it restarts once.

use std::collections::{BTreeMap, BTreeSet};

use canaveral_sdk::types::{Id, ServiceResource};

use crate::model::errors::Wording;

/// Where a service finds a volume: the container by its place in the service,
/// and a folder in it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Folder {
    pub container: usize,
    pub path: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Change {
    Attach(Folder),
    Detach,
}

/// A line by its ends: the service and the volume.
pub type Ends = (Id, Id);

#[derive(Clone, Debug, PartialEq)]
enum Stage {
    Draft,
    Sending,
    /// It is a draft again, and this is why.
    Failed(Wording),
}

/// Every change that waits, by its line.
#[derive(Default)]
pub struct Changes(BTreeMap<Ends, (Change, Stage)>);

impl Changes {
    pub fn add(&mut self, line: Ends, change: Change) {
        self.0.insert(line, (change, Stage::Draft));
    }

    /// Forgets the changes whose line is not among `drawn` any more.
    pub fn keep(&mut self, drawn: &BTreeSet<Ends>) {
        self.0.retain(|line, _| drawn.contains(line));
    }

    pub fn remove(&mut self, line: Ends) {
        self.0.remove(&line);
    }

    /// Every change by its line, to go through while they change.
    pub fn all(&self) -> Vec<(Ends, Change)> {
        let all = self.0.iter();
        all.map(|(line, (change, _))| (*line, change.clone()))
            .collect()
    }

    /// The lines of this service that change.
    pub fn lines(&self, service: Id) -> Vec<Ends> {
        let ours = self.0.keys().filter(|(of, _)| *of == service);
        ours.copied().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_sending(&self) -> bool {
        self.0.values().any(|(_, stage)| *stage == Stage::Sending)
    }

    pub fn has(&self, line: Ends) -> bool {
        self.0.contains_key(&line)
    }

    /// The services that change, each once.
    pub fn services(&self) -> BTreeSet<Id> {
        self.0.keys().map(|(service, _)| *service).collect()
    }

    /// What changes for this service, by volume.
    pub fn of(&self, service: Id) -> Vec<(Id, &Change)> {
        let ours = self.0.iter().filter(|((of, _), _)| *of == service);
        ours.map(|((_, volume), (change, _))| (*volume, change))
            .collect()
    }

    /// The edit of this service is on its way.
    pub fn send(&mut self, service: Id) {
        self.set(&self.lines(service), &Stage::Sending);
    }

    /// The edit of this service did not happen, so its changes wait again.
    /// Answers which those are.
    pub fn fail(&mut self, service: Id, why: &Wording) -> Vec<Ends> {
        let mut lines = self.sent(service);
        if lines.is_empty() {
            // It was refused before it was sent.
            lines = self.lines(service);
        }
        self.set(&lines, &Stage::Failed(why.clone()));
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
    pub fn applied(&mut self, service: Id) -> Vec<Ends> {
        let done = self.sent(service);
        for line in &done {
            self.0.remove(line);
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
    pub fn failure(&self, service: Id) -> Option<&Wording> {
        self.0.iter().find_map(|((of, _), (_, stage))| match stage {
            Stage::Failed(why) if *of == service => Some(why),
            _ => None,
        })
    }
}

/// The folders of a container that a volume cannot take: those that hold a
/// volume, and those that another draft is for.
pub fn taken(service: &ServiceResource, container: usize, changes: &Changes) -> BTreeSet<String> {
    let changes = changes.of(service.id);
    let leaving = |volume: Id| {
        let mut changes = changes.iter();
        changes.any(|(of, change)| *of == volume && **change == Change::Detach)
    };
    let containers = &service.spec.workload.config.containers;
    let now = containers.get(container).into_iter();
    let now = now
        .flat_map(|container| &container.volumes)
        .filter(|used| !leaving(used.id))
        .filter_map(|used| used.destination.clone());
    let coming = changes.iter().filter_map(|(_, change)| match change {
        Change::Attach(folder) if folder.container == container => Some(folder.path.clone()),
        _ => None,
    });
    now.chain(coming).collect()
}

/// A folder that is free, to start from.
pub fn free(taken: &BTreeSet<String>) -> String {
    let first = std::iter::once("/data".to_owned());
    let more = (2..).map(|number| format!("/data-{number}"));
    first
        .chain(more)
        .find(|path| !taken.contains(path))
        .expect("numbers do not end")
}

/// Why a volume cannot be in this folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BadFolder {
    /// It is not one folder at the top, in small letters.
    Form,
    /// The system of the container is in it.
    System,
    Taken,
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
pub fn folder(typed: &str, taken: &BTreeSet<String>) -> Result<String, BadFolder> {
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
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::errors;

    fn id(number: u8) -> Id {
        format!("00000000-0000-4000-8000-0000000000{number:02x}")
            .parse()
            .unwrap()
    }

    fn at(path: &str) -> Change {
        Change::Attach(Folder {
            container: 0,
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
        let of_api = [(id(11), &at("/data")), (id(12), &Change::Detach)];
        assert_eq!(changes.of(api), of_api);

        changes.send(api);
        assert!(changes.is_sending());
        changes.fail(api, &errors::NOT_SIGNED_IN);
        assert!(!changes.is_sending());
        assert_eq!(changes.failure(api), Some(&errors::NOT_SIGNED_IN));
        assert_eq!(changes.failure(web), None);
        assert_eq!(changes.len(), 3, "what failed still waits");

        // Drawing it again is a new try.
        changes.add((api, id(11)), at("/files"));
        changes.add((api, id(12)), Change::Detach);
        assert_eq!(changes.failure(api), None);
        assert_eq!(changes.applied(api), [], "nothing was sent");
        changes.send(api);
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
        changes.send(id(1));
        changes.add((id(1), id(12)), at("/files"));
        let failed = changes.fail(id(1), &errors::NOT_SIGNED_IN);
        assert_eq!(failed, [(id(1), id(11))]);
        // A canvas that refuses to send refuses all of it.
        let refused = changes.fail(id(1), &errors::NOT_SIGNED_IN);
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
        assert_eq!(free(&taken), "/data-2");
        assert_eq!(free(&BTreeSet::new()), "/data");
    }
}
