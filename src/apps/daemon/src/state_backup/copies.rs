//! Copies of the backups on the other machines of the cluster.
//!
//! Each machine asks the control node for a backup newer than its own and
//! keeps it next to its state. The files are encrypted for the owner's
//! recovery key, so the machine that holds one cannot read it.

use super::{
    free, list, name, partial, prune, publish, refuse_without_room, remove_unfinished, sealed,
    DIRECTORY, FETCHED,
};
use crate::{local_cli::Failure, node_enrolment::now, private_file};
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

/// One request gets one part. A slow link has to carry it within the few
/// seconds that the control node gives a connection.
pub(crate) const PART_BYTES: u64 = 256 << 10;
const ASK: Duration = Duration::from_secs(20);
/// The control node answers a few requests of one machine every few seconds.
const PAUSE: Duration = Duration::from_secs(2);
/// How often to ask again for one part.
const RETRIES: u32 = 5;
/// A backup dated later than this many seconds from now was made while the
/// clock was wrong. It must not pass for the newest one.
const AHEAD: u64 = 300;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    /// When each backup on the asking machine was made.
    held: Vec<u64>,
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
        let mut backups = match list(&self.directory, self.identity.installation_id) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            backups => backups?,
        };
        let limit = now() + AHEAD;
        backups.retain(|(at, _)| *at <= limit);
        let Some((latest, _)) = backups.first() else {
            return Ok(None);
        };
        let held = request.held.iter().filter(|held| *held <= latest).max();
        if let Some(held) = held {
            self.newest.fetch_max(*held, Ordering::Relaxed);
        }
        let next = request.next.unwrap_or(Next {
            created_at: *latest,
            offset: 0,
        });
        let wanted = backups
            .iter()
            .find(|(at, _)| *at == next.created_at && Some(at) > held);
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
    /// It sent a part, and then no more.
    CutOff,
    /// It could not be kept here.
    Here(io::Error),
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self::Here(error)
    }
}

/// Files are written apart from the task that also keeps this machine's place
/// in the cluster, which a slow disk must not hold up.
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

/// Fetch the newest backup, if it is not here yet.
async fn fetch(
    directory: &Path,
    installation: Uuid,
    contact: &impl AsyncFn(Request) -> Result<Option<(Part, Vec<u8>)>, Failure>,
) -> Result<bool, Problem> {
    let folder = directory.to_owned();
    let held = on_disk(move || {
        private_file::private_state_dir(&folder)?;
        let backups = list(&folder, installation)?;
        Ok(backups.into_iter().map(|(at, _)| at).collect())
    })
    .await?;
    let mut request = Request { held, next: None };
    let mut out = None;
    let mut written = 0;
    let mut failures = 0;
    loop {
        let (part, bytes) = match contact(request.clone()).await {
            Ok(Some(part)) => part,
            // Also when the control node removed it in the meantime.
            Ok(None) => return Ok(false),
            Err(Failure::Api(ErrorCode::RateLimited)) => {
                tokio::time::sleep(PAUSE).await;
                continue;
            }
            Err(_) if out.is_none() => return Err(Problem::Contact),
            Err(_) if failures == RETRIES => return Err(Problem::CutOff),
            Err(_) => {
                failures += 1;
                tokio::time::sleep(PAUSE).await;
                continue;
            }
        };
        failures = 0;
        let other = request
            .next
            .is_some_and(|next| next.created_at != part.created_at);
        written += part.length;
        if other || part.length == 0 || written > part.size {
            return Err(Problem::Contact);
        }
        let (folder, started) = (directory.to_owned(), out.take());
        let file = on_disk(move || {
            let mut file = match started {
                Some(file) => file,
                None => {
                    refuse_without_room(part.size, free(&folder)?).map_err(io::Error::other)?;
                    partial(&folder, FETCHED)?
                }
            };
            file.write_all(&bytes)?;
            Ok(file)
        })
        .await?;
        if written < part.size {
            request.next = Some(Next {
                created_at: part.created_at,
                offset: written,
            });
            out = Some(file);
            continue;
        }
        let folder = directory.to_owned();
        let kept = on_disk(move || {
            let (header, _) = sealed::read_header(&mut File::open(file.path())?)?;
            if (header.request.installation_id, header.request.created_at)
                != (installation, part.created_at)
            {
                return Ok(false);
            }
            publish(file, &folder.join(name(part.created_at)))?;
            prune(&folder, installation, now())?;
            Ok(true)
        });
        return match kept.await? {
            true => Ok(true),
            false => Err(Problem::Contact),
        };
    }
}

/// Keep copies of the control node's backups until the daemon stops.
pub(crate) async fn follow(
    state: &Path,
    installation: Uuid,
    contact: impl AsyncFn(Request) -> Result<Option<(Part, Vec<u8>)>, Failure>,
) {
    let directory = state.join(DIRECTORY);
    let folder = directory.clone();
    let _ = on_disk(move || {
        remove_unfinished(&folder, &[FETCHED]);
        Ok(())
    })
    .await;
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
            Ok(_) => None,
            Err(Problem::Here(error)) => Some(error.to_string()),
            Err(Problem::CutOff) => Some(
                "the control node sent only a part of it; the connection is too slow or breaks off"
                    .into(),
            ),
            // Without an answer there is nothing to copy. The regular reports
            // of this machine already say when the control node is away, and
            // one on an older version does not know the question.
            Err(Problem::Contact) => continue,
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
