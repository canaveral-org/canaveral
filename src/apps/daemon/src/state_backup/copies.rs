//! Copies of the backups on the other machines of the cluster.
//!
//! Each machine asks the control node for a backup newer than its own and
//! keeps it next to its state. The files are encrypted for the owner's
//! recovery key, so the machine that holds one cannot read it.

use super::{
    free, list, name, partial, prune, publish, refuse_without_room, remove_unfinished, sealed,
    DIRECTORY, FETCHED,
};
use crate::{local_cli::Failure, private_file};
use canaveral_domain::ErrorCode;
use canaveral_store::Identity;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use uuid::Uuid;

/// One request gets one part, which keeps each within the few seconds the
/// control node gives a connection.
pub(crate) const PART_BYTES: u64 = 1 << 20;
const ASK: Duration = Duration::from_secs(20);
/// The control node answers a few requests of one machine every few seconds.
const PAUSE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    /// When the newest backup on the asking machine was made.
    held: Option<u64>,
    /// Where to go on in the backup it is fetching.
    next: Option<Next>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Next {
    created_at: u64,
    offset: u64,
}

/// What follows the answer: `length` bytes of the backup made at
/// `created_at`, which has `size` bytes in all.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Part {
    created_at: u64,
    size: u64,
    pub(crate) length: u64,
}

/// The control node's side.
pub(crate) struct Copies {
    directory: PathBuf,
    identity: Identity,
    /// When the newest backup that another machine has was made, or zero.
    newest: AtomicU64,
}

impl Copies {
    pub(crate) fn new(state: &Path, identity: Identity) -> Self {
        Self {
            directory: state.join(DIRECTORY),
            identity,
            newest: AtomicU64::new(0),
        }
    }

    pub(super) fn newest(&self) -> Option<u64> {
        Some(self.newest.load(Ordering::Relaxed)).filter(|at| *at > 0)
    }

    /// The part to send to `node`, or nothing when it is up to date.
    pub(crate) fn part(&self, node: Uuid, request: Request) -> io::Result<Option<(Part, Vec<u8>)>> {
        // The control node's own host role would copy onto the same disk.
        if node == self.identity.node_id {
            return Ok(None);
        }
        let backups = match list(&self.directory, self.identity.installation_id) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            backups => backups?,
        };
        let Some((latest, _)) = backups.first() else {
            return Ok(None);
        };
        if let Some(held) = request.held.filter(|held| held <= latest) {
            self.newest.fetch_max(held, Ordering::Relaxed);
        }
        let next = request.next.unwrap_or(Next {
            created_at: *latest,
            offset: 0,
        });
        let wanted = backups
            .iter()
            .find(|(at, _)| *at == next.created_at && Some(*at) > request.held);
        let Some((created_at, path)) = wanted else {
            return Ok(None);
        };
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(next.offset))?;
        let mut bytes = Vec::new();
        file.take(PART_BYTES).read_to_end(&mut bytes)?;
        let part = Part {
            created_at: *created_at,
            size,
            length: bytes.len() as u64,
        };
        Ok(Some((part, bytes)))
    }
}

/// Why there is no copy of the newest backup.
#[derive(Debug)]
enum Problem {
    /// No usable answer from the control node.
    Contact,
    /// It could not be kept here.
    Here(io::Error),
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self::Here(error)
    }
}

/// Fetch the newest backup, if it is newer than the one here.
async fn fetch(
    directory: &Path,
    installation: Uuid,
    contact: &impl AsyncFn(Request) -> Result<Option<(Part, Vec<u8>)>, Failure>,
) -> Result<bool, Problem> {
    private_file::private_state_dir(directory)?;
    let mut request = Request {
        held: list(directory, installation)?.first().map(|(at, _)| *at),
        next: None,
    };
    let mut out = None;
    let mut written = 0;
    loop {
        let (part, bytes) = match contact(request).await {
            Ok(Some(part)) => part,
            // Also when the control node removed it in the meantime.
            Ok(None) => return Ok(false),
            Err(Failure::Api(ErrorCode::RateLimited)) => {
                tokio::time::sleep(PAUSE).await;
                continue;
            }
            Err(_) => return Err(Problem::Contact),
        };
        let other = request
            .next
            .is_some_and(|next| next.created_at != part.created_at);
        written += part.length;
        if other || part.length == 0 || written > part.size {
            return Err(Problem::Contact);
        }
        let mut file = match out.take() {
            Some(file) => file,
            None => {
                refuse_without_room(part.size, free(directory)?).map_err(io::Error::other)?;
                partial(directory, FETCHED)?
            }
        };
        file.write_all(&bytes)?;
        if written < part.size {
            request.next = Some(Next {
                created_at: part.created_at,
                offset: written,
            });
            out = Some(file);
            continue;
        }
        let (header, _) = sealed::read_header(&mut File::open(file.path())?)?;
        if (header.request.installation_id, header.request.created_at)
            != (installation, part.created_at)
        {
            return Err(Problem::Contact);
        }
        let directory = directory.to_owned();
        tokio::task::spawn_blocking(move || {
            publish(file, &directory.join(name(part.created_at)))?;
            prune(&directory, installation, crate::node_enrolment::now())
        })
        .await
        .map_err(|_| Problem::Contact)??;
        return Ok(true);
    }
}

/// Keep copies of the control node's backups until the daemon stops.
pub(crate) async fn follow(
    state: &Path,
    installation: Uuid,
    contact: impl AsyncFn(Request) -> Result<Option<(Part, Vec<u8>)>, Failure>,
) {
    let directory = state.join(DIRECTORY);
    remove_unfinished(&directory, &[FETCHED]);
    let mut timer = tokio::time::interval(ASK);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut problem = None;
    loop {
        timer.tick().await;
        // The request after a copy tells the control node that it is here.
        let result = loop {
            match fetch(&directory, installation, &contact).await {
                Ok(true) => tracing::info!(
                    condition = "state_backup_copied",
                    "keeping a copy of the newest backup of the cluster state"
                ),
                result => break result,
            }
        };
        let now = match result {
            Err(Problem::Here(error)) => Some(error.to_string()),
            // Without an answer there is nothing to copy. The regular reports
            // of this machine already say when the control node is away, and
            // one on an older version does not know the question.
            _ => None,
        };
        if now != problem {
            if let Some(problem) = &now {
                tracing::warn!(condition = "state_backup_copy_failed", %problem, "no copy of the newest backup");
            }
            problem = now;
        }
    }
}

#[cfg(test)]
#[path = "copies/tests.rs"]
mod tests;
