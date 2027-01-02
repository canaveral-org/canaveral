//! What the keeper holds and what it answers. The keeper is a small process
//! beside the executor. It ends a container at the last deadline that the
//! executor confirmed, also when no executor runs on the host any more.
//!
//! An update leaves the keeper running, so an executor can meet one from an
//! older release. Each request names the version it was written for.
use crate::Execution;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// The only version so far.
pub const VERSION: u32 = 1;
/// The most an executor can leave with a registration for its successor.
pub const NOTE_LIMIT: usize = 4096;

/// A stopped group can still get a process that was on its way.
const CHECK_STOPPED: u64 = 1_000_000_000;
const CHECK_STOPPING: u64 = 25_000_000;

/// One replica, from before its first process until its group is gone.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Registration {
    /// The replica's group, by its name in the keeper's parent.
    pub group: String,
    /// The kernel gives a later group of the same name another number.
    pub inode: u64,
    /// On this boot's `CLOCK_BOOTTIME`, in nanoseconds.
    pub deadline: u64,
    /// Names the permit, the replica and the placement.
    pub execution: Execution,
    /// The run of that permit.
    pub generation: Uuid,
    pub service: Uuid,
    /// Digest of the spec and the images that control committed.
    pub launch: [u8; 32],
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    /// Its time is over and processes remain.
    Stopping,
    /// Its time is over and no process remains.
    Stopped,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Entry {
    pub registration: Registration,
    /// The executor process that may change this registration.
    pub session: u64,
    pub note: String,
    pub state: State,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub call: Call,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Call {
    /// An executor process introduces itself. A later one gets a higher number.
    Open,
    /// Only the newest session can register, before the replica starts.
    Register {
        session: u64,
        registration: Box<Registration>,
        note: String,
    },
    Renew {
        session: u64,
        group: String,
        deadline: u64,
    },
    End {
        session: u64,
        group: String,
    },
    /// The newest session takes over a registration of an earlier one. The
    /// deadline stays.
    Adopt {
        session: u64,
        group: String,
    },
    Note {
        session: u64,
        group: String,
        note: String,
    },
    List,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Answer {
    Opened {
        session: u64,
    },
    Held(Box<Entry>),
    /// Deadlines only mean something in the boot they were set in.
    Listed {
        boot: Uuid,
        entries: Vec<Entry>,
    },
    Refused(Refusal),
    /// The keeper speaks only these versions. This answer never changes.
    Unsupported {
        versions: Vec<u32>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    Malformed,
    /// From an earlier keeper, which ended every container when it stopped.
    UnknownSession,
    /// A later executor process has opened a session.
    Superseded,
    /// Another session holds this registration.
    NotHolder,
    UnknownGroup,
    /// No empty group with this name and number exists.
    GroupMismatch,
    AlreadyRegistered,
    /// The deadline has passed. Nothing brings the replica back.
    Expired,
    EarlierDeadline,
    NoteTooLong,
}

pub(crate) enum Containment {
    Stopping,
    Stopped,
    /// The group no longer exists, so nothing can run in it.
    Gone,
}

pub(crate) trait Group {
    /// Hold and kill every process in the group. Safe to repeat.
    fn contain(&self) -> Containment;
}

struct Held<G> {
    entry: Entry,
    group: G,
    /// Whether the end of this replica needs no report any more.
    reported: bool,
}

impl<G> Held<G> {
    /// Whether the time of this replica is over, which is final.
    fn over(&mut self, now: u64) -> bool {
        if self.entry.state == State::Running && now >= self.entry.registration.deadline {
            self.entry.state = State::Stopping;
        }
        self.entry.state != State::Running
    }
}

/// Every method takes the present boot time. A clock that cannot be read
/// counts as past every deadline.
pub(crate) struct Registry<G> {
    first: u64,
    newest: u64,
    held: BTreeMap<String, Held<G>>,
}

impl<G: Group> Registry<G> {
    pub(crate) fn new(now: u64) -> Self {
        Self {
            first: now,
            newest: now,
            held: BTreeMap::new(),
        }
    }

    /// `find` returns the group of a registration, if it exists and is empty.
    pub(crate) fn answer(
        &mut self,
        call: Call,
        boot: Uuid,
        now: u64,
        find: impl FnOnce(&Registration) -> Option<G>,
    ) -> Answer {
        let entry = match call {
            // Boot time tells the sessions of an earlier keeper apart.
            Call::Open => {
                self.newest = now.max(self.newest.saturating_add(1));
                return Answer::Opened {
                    session: self.newest,
                };
            }
            Call::List => {
                return Answer::Listed {
                    boot,
                    entries: self
                        .held
                        .values_mut()
                        .map(|held| {
                            held.over(now);
                            held.entry.clone()
                        })
                        .collect(),
                };
            }
            Call::Register {
                session,
                registration,
                note,
            } => self.register(session, *registration, note, now, find),
            Call::Renew {
                session,
                group,
                deadline,
            } => self.renew(session, &group, deadline, now),
            Call::End { session, group } => self.holder(session, &group).map(|held| {
                held.entry.state = State::Stopping;
                held.reported = true;
                held.entry.clone()
            }),
            Call::Adopt { session, group } => self.adopt(session, &group, now),
            Call::Note {
                session,
                group,
                note,
            } => self.note(session, &group, note),
        };
        entry.map_or_else(Answer::Refused, |entry| Answer::Held(Box::new(entry)))
    }

    /// Stop what is past its time, and forget what is gone. Returns when to
    /// look again. `passed` hears once of each replica that reached its
    /// deadline.
    pub(crate) fn enforce(&mut self, now: u64, mut passed: impl FnMut(&Entry)) -> Option<u64> {
        let mut next: Option<u64> = None;
        self.held.retain(|_, held| {
            let again = if held.over(now) {
                let again = match held.group.contain() {
                    // Ended and removed before its deadline.
                    Containment::Gone => return false,
                    Containment::Stopped => {
                        held.entry.state = State::Stopped;
                        now.saturating_add(CHECK_STOPPED)
                    }
                    Containment::Stopping => {
                        held.entry.state = State::Stopping;
                        now.saturating_add(CHECK_STOPPING)
                    }
                };
                if !std::mem::replace(&mut held.reported, true) {
                    passed(&held.entry);
                }
                again
            } else {
                held.entry.registration.deadline
            };
            next = Some(next.map_or(again, |next| next.min(again)));
            true
        });
        next
    }

    fn known(&self, session: u64) -> Result<(), Refusal> {
        if session <= self.first || session > self.newest {
            Err(Refusal::UnknownSession)
        } else {
            Ok(())
        }
    }

    fn newest(&self, session: u64) -> Result<(), Refusal> {
        self.known(session)?;
        if session == self.newest {
            Ok(())
        } else {
            Err(Refusal::Superseded)
        }
    }

    fn holder(&mut self, session: u64, group: &str) -> Result<&mut Held<G>, Refusal> {
        self.known(session)?;
        let held = self.held.get_mut(group).ok_or(Refusal::UnknownGroup)?;
        if held.entry.session == session {
            Ok(held)
        } else {
            Err(Refusal::NotHolder)
        }
    }

    fn register(
        &mut self,
        session: u64,
        registration: Registration,
        note: String,
        now: u64,
        find: impl FnOnce(&Registration) -> Option<G>,
    ) -> Result<Entry, Refusal> {
        self.newest(session)?;
        if note.len() > NOTE_LIMIT {
            return Err(Refusal::NoteTooLong);
        }
        if now >= registration.deadline {
            return Err(Refusal::Expired);
        }
        let entry = Entry {
            registration,
            session,
            note,
            state: State::Running,
        };
        let name = &entry.registration.group;
        if let Some(held) = self.held.get(name) {
            // The answer to the first of two equal calls can be lost.
            if held.entry == entry {
                return Ok(entry);
            }
            // One name has one group at a time. If the new number is found
            // below, the earlier group is gone.
            if held.entry.registration.inode == entry.registration.inode {
                return Err(Refusal::AlreadyRegistered);
            }
        }
        let group = find(&entry.registration).ok_or(Refusal::GroupMismatch)?;
        self.held.insert(
            name.clone(),
            Held {
                entry: entry.clone(),
                group,
                reported: false,
            },
        );
        Ok(entry)
    }

    fn renew(
        &mut self,
        session: u64,
        group: &str,
        deadline: u64,
        now: u64,
    ) -> Result<Entry, Refusal> {
        let held = self.holder(session, group)?;
        if held.over(now) {
            return Err(Refusal::Expired);
        }
        if deadline < held.entry.registration.deadline {
            return Err(Refusal::EarlierDeadline);
        }
        held.entry.registration.deadline = deadline;
        Ok(held.entry.clone())
    }

    fn adopt(&mut self, session: u64, group: &str, now: u64) -> Result<Entry, Refusal> {
        self.newest(session)?;
        let held = self.held.get_mut(group).ok_or(Refusal::UnknownGroup)?;
        held.over(now);
        held.entry.session = session;
        Ok(held.entry.clone())
    }

    fn note(&mut self, session: u64, group: &str, note: String) -> Result<Entry, Refusal> {
        let held = self.holder(session, group)?;
        if note.len() > NOTE_LIMIT {
            return Err(Refusal::NoteTooLong);
        }
        held.entry.note = note;
        Ok(held.entry.clone())
    }
}

/// Read one request. Only the version of an unknown one is looked at.
pub(crate) fn decode(bytes: &[u8]) -> Result<Call, Answer> {
    #[derive(Deserialize)]
    struct Versioned {
        version: u32,
    }
    let malformed = |_| Answer::Refused(Refusal::Malformed);
    let Versioned { version } = serde_json::from_slice(bytes).map_err(malformed)?;
    if version != VERSION {
        return Err(Answer::Unsupported {
            versions: vec![VERSION],
        });
    }
    serde_json::from_slice::<Request>(bytes)
        .map(|request| request.call)
        .map_err(malformed)
}

#[cfg(target_os = "linux")]
pub use crate::native::keeper::{Client, Failure, check, end_all, run};

#[cfg(test)]
mod tests;
