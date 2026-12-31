//! How a machine gets the AI models that an operator put on it.
//!
//! The machine asks which models it should have and what the control nodes
//! know about its copies. It downloads one model at a time, deletes what it
//! should no longer have, and reports only what differs from what it was told.
//! A control node of an earlier version closes the connection. The machine then
//! changes nothing and asks again later.

use super::*;
use canaveral_image_cache::{
    Cancellation, Digest,
    download::{Checksum, DownloadError},
    models::{
        hub::{DOWNLOAD_HOSTS, ListedFile, ModelName},
        shelf::{Publisher, Shelf, WantedModel},
    },
};
use canaveral_store::SqliteStore;
use canaverald::ChangeSignal;
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
};
use tokio::{task::JoinSet, time::Instant};

/// The folder in the state directory. A complete model is at
/// [`Shelf::path`] in it.
pub(crate) const FOLDER: &str = "models";
/// Enough for a 400 Mbit/s share of the network.
const DEFAULT_RATE: NonZeroU64 = NonZeroU64::new(50_000_000).unwrap();
/// How often a machine asks, and how often while it downloads.
const IDLE: Duration = Duration::from_secs(30);
const BUSY: Duration = Duration::from_secs(10);
/// The first pause after a failed download. It doubles up to the longest.
const PAUSE: Duration = Duration::from_secs(60);
const LONGEST_PAUSE: Duration = Duration::from_secs(3600);
/// The largest models make a page of this many fit in one reply.
const PAGE: u16 = 8;
const MAX_REPORTS: usize = 64;
/// Between two requests of one round. A control node takes 32 in five seconds.
const STEP: Duration = Duration::from_millis(200);

/// What a machine's own settings say about downloads.
#[derive(Clone, Debug)]
pub(crate) struct Downloads {
    hosts: Vec<String>,
    bytes_per_second: NonZeroU64,
}

impl Downloads {
    pub(crate) fn new(
        hosts: Option<Vec<String>>,
        bytes_per_second: Option<NonZeroU64>,
    ) -> Result<Self, Failure> {
        let hosts =
            hosts.unwrap_or_else(|| DOWNLOAD_HOSTS.iter().map(|&host| host.into()).collect());
        if !hosts.iter().all(|host| host_entry(host)) {
            return Err(local(
                "model_download_hosts takes names such as files.example.com, or .example.com for every name under it",
            ));
        }
        Ok(Self {
            hosts,
            bytes_per_second: bytes_per_second.unwrap_or(DEFAULT_RATE),
        })
    }
}

/// A full name in lower case, or one with a leading dot. A single label would
/// allow a whole top-level domain.
fn host_entry(entry: &str) -> bool {
    let name = entry.strip_prefix('.').unwrap_or(entry);
    name.len() <= 253
        && name.contains('.')
        && name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    /// The next models of this machine after this one.
    List {
        after: Option<Uuid>,
    },
    Report {
        reports: Vec<(Uuid, ModelReport)>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Reply {
    Models {
        models: Vec<Told>,
        next: Option<Uuid>,
    },
    Recorded,
}

/// One model of this machine as the control nodes know it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Told {
    id: Uuid,
    spec: ModelSpec,
    copy: ModelCopy,
}

/// Answers one machine from the committed state.
pub(super) async fn answer(
    store: &impl Store,
    signal: Option<&ChangeSignal>,
    node: NodeActor,
    request: Request,
) -> Result<Reply, Failure> {
    match request {
        Request::List { after } => list(store, node, after).await,
        Request::Report { reports } => {
            if reports.len() > MAX_REPORTS {
                return Err(Failure::Api(ErrorCode::InvalidRequest));
            }
            for (id, report) in reports {
                let mutation = Mutation::ReportModel { node, id, report };
                match control::propose(store, signal, Actor::Node(node), mutation, None).await {
                    // Another change came first. The next question shows it.
                    Ok(_) | Err(Failure::Api(ErrorCode::NotFound)) => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(Reply::Recorded)
        }
    }
}

async fn list(store: &impl Store, node: NodeActor, after: Option<Uuid>) -> Result<Reply, Failure> {
    let unavailable = || Failure::Api(ErrorCode::Unavailable);
    let read = store
        .read(Query {
            actor: Actor::Internal,
            at: now(),
            kind: QueryKind::NodeModels {
                node: node.node_id,
                after,
                limit: PAGE,
            },
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(Failure::Api)?;
    let View::Page(page) = read.value else {
        return Err(unavailable());
    };
    let told = page.items.into_iter().map(|item| {
        let Resource::Model(model) = item else {
            return None;
        };
        let mut copies = model.copies.iter();
        let copy = *copies.find(|copy| copy.node_id == node.node_id)?;
        Some(Told {
            id: model.id,
            spec: model.spec,
            copy,
        })
    });
    Ok(Reply::Models {
        models: told.collect::<Option<_>>().ok_or_else(unavailable)?,
        next: page.next_after,
    })
}

/// How this machine reaches the control nodes.
pub(crate) enum Link<'a> {
    /// Over the control port, as the node in its own state.
    Member(&'a Path),
    /// This machine is a control node.
    Control {
        store: &'a SqliteStore,
        signal: Option<&'a ChangeSignal>,
        node: NodeActor,
    },
}

impl Link<'_> {
    async fn ask(&self, request: Request) -> Result<Reply, Failure> {
        match self {
            Self::Member(state_dir) => {
                let state = member::MemberState::read(state_dir)?.ok_or_else(crypto_error)?;
                member::contact_models(&state, request).await
            }
            Self::Control {
                store,
                signal,
                node,
            } => tokio::time::timeout(DEADLINE, answer(*store, *signal, *node, request))
                .await
                .map_err(|_| Failure::Network)?,
        }
    }

    async fn told(&self) -> Result<Vec<Told>, Failure> {
        let mut all = Vec::<Told>::new();
        let mut after = None;
        loop {
            let Reply::Models { models, next } = self.ask(Request::List { after }).await? else {
                return Err(crypto_error());
            };
            all.extend(models);
            // The order ends the walk, whatever the other side answers.
            if next.is_some() && next <= after {
                return Err(crypto_error());
            }
            after = next;
            if after.is_none() {
                return Ok(all);
            }
            self.step().await;
        }
    }

    async fn step(&self) {
        if let Self::Member(_) = self {
            tokio::time::sleep(STEP).await;
        }
    }

    async fn report(&self, reports: Vec<(Uuid, ModelReport)>) -> Result<(), Failure> {
        for reports in reports.chunks(MAX_REPORTS) {
            let reports = reports.to_vec();
            self.step().await;
            self.ask(Request::Report { reports }).await?;
        }
        Ok(())
    }
}

/// Keeps this machine's models as the operators want them, for as long as the
/// process runs.
pub(crate) async fn run(state_dir: &Path, downloads: &Downloads, link: Link<'_>) {
    let publisher = Publisher::new(downloads.hosts.clone(), Some(downloads.bytes_per_second));
    let ready = publisher
        .map_err(|error| error.to_string())
        .and_then(|publisher| {
            let shelf = Shelf::open(&state_dir.join(FOLDER)).map_err(|error| error.to_string())?;
            Ok((publisher, shelf))
        });
    let (publisher, shelf) = match ready {
        Ok(ready) => ready,
        Err(error) => {
            tracing::error!(%error, "this machine cannot keep AI models");
            return std::future::pending().await;
        }
    };
    let mut worker = Worker::new(shelf, publisher);
    let mut failing = false;
    loop {
        match worker.round(&link).await {
            Ok(()) => failing = false,
            // Said once, until a round succeeds again.
            Err(error) if !failing => {
                failing = true;
                tracing::warn!(%error, "AI models could not be compared with the control nodes");
            }
            Err(_) => {}
        }
        worker.wait().await;
    }
}

struct Failed {
    reason: ModelRefusal,
    times: u32,
    until: Instant,
}

struct Download {
    model: Uuid,
    task: JoinSet<Result<(), DownloadError>>,
    cancellation: Cancellation,
}

/// Ends the work on the disk too, which a daemon that stops waits for.
impl Drop for Download {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

struct Worker {
    shelf: Shelf,
    publisher: Publisher,
    current: Option<Download>,
    failed: BTreeMap<Uuid, Failed>,
}

impl Worker {
    fn new(shelf: Shelf, publisher: Publisher) -> Self {
        Self {
            shelf,
            publisher,
            current: None,
            failed: BTreeMap::new(),
        }
    }

    /// Returns when it is time for another round.
    async fn wait(&mut self) {
        let Some(download) = &mut self.current else {
            return tokio::time::sleep(IDLE).await;
        };
        let ended = tokio::select! {
            ended = download.task.join_next() => ended,
            () = tokio::time::sleep(BUSY) => return,
        };
        let model = download.model;
        self.current = None;
        match ended {
            Some(Ok(Ok(()))) => {
                self.failed.remove(&model);
                tracing::info!(%model, "an AI model is complete on this machine");
            }
            Some(Ok(Err(DownloadError::Cancelled))) => {}
            Some(Ok(Err(error))) => self.failed(model, error),
            Some(Err(_)) | None => {
                self.failed(model, DownloadError::Io(std::io::ErrorKind::Other));
            }
        }
    }

    fn failed(&mut self, model: Uuid, error: DownloadError) {
        let host = match error {
            DownloadError::HostNotAllowed => self.publisher.refused_hosts().pop(),
            _ => None,
        };
        tracing::warn!(%model, %error, host, "an AI model was not downloaded");
        let times = self.failed.get(&model).map_or(0, |failed| failed.times) + 1;
        let pause = PAUSE
            .saturating_mul(1 << (times - 1).min(6))
            .min(LONGEST_PAUSE);
        let failed = Failed {
            reason: refusal(error),
            times,
            until: Instant::now() + pause,
        };
        self.failed.insert(model, failed);
    }

    async fn round(&mut self, link: &Link<'_>) -> Result<(), Failure> {
        let told = link.told().await?;
        let mut wanted = BTreeMap::new();
        for told in &told {
            // A model that this version cannot read is not one to delete.
            let model = read(told).ok_or_else(crypto_error)?;
            if !told.copy.removing {
                wanted.insert(told.id, model);
            }
        }
        self.failed.retain(|id, _| wanted.contains_key(id));
        let unwanted = |download: &Download| !wanted.contains_key(&download.model);
        if self.current.as_ref().is_some_and(unwanted) {
            if let Some(mut download) = self.current.take() {
                download.cancellation.cancel();
                while download.task.join_next().await.is_some() {}
            }
        }

        let shelf = self.shelf.clone();
        let listed = told.iter().map(|told| told.id).collect::<BTreeSet<_>>();
        let keep = wanted.clone();
        let seen = tokio::task::spawn_blocking(move || clean(&shelf, &listed, &keep))
            .await
            .map_err(|_| Failure::Network)?
            .map_err(|_| local("the AI model folder cannot be read or changed"))?;

        if self.current.is_none() {
            let now = Instant::now();
            let next = wanted.values().find(|model| {
                !seen[&model.id].complete
                    && self
                        .failed
                        .get(&model.id)
                        .is_none_or(|failed| failed.until <= now)
            });
            if let Some(model) = next {
                self.start(model.clone());
            }
        }
        let reports = told
            .iter()
            .filter_map(|told| Some((told.id, self.news(told, &seen[&told.id])?)))
            .collect();
        link.report(reports).await
    }

    fn start(&mut self, model: WantedModel) {
        let (shelf, publisher) = (self.shelf.clone(), self.publisher.clone());
        let (cancellation, id) = (Cancellation::default(), model.id);
        let stop = cancellation.clone();
        let mut task = JoinSet::new();
        task.spawn(async move { shelf.fetch(&model, &publisher, &stop).await });
        self.current = Some(Download {
            model: id,
            task,
            cancellation,
        });
    }

    /// What the control nodes do not know yet about one copy.
    fn news(&self, told: &Told, seen: &Seen) -> Option<ModelReport> {
        if told.copy.removing && seen.gone {
            return Some(ModelReport::Gone);
        }
        let progress = if seen.complete {
            ModelProgress::Ready
        } else if told.copy.removing {
            told.copy.progress
        } else if self
            .current
            .as_ref()
            .is_some_and(|download| download.model == told.id)
        {
            ModelProgress::Downloading {
                received_bytes: seen.received,
            }
        } else if let Some(failed) = self.failed.get(&told.id) {
            ModelProgress::Refused {
                reason: failed.reason,
            }
        } else {
            ModelProgress::Waiting
        };
        let same = told.copy.progress == progress && told.copy.in_use == seen.in_use;
        (!same).then_some(ModelReport::Held {
            progress,
            in_use: seen.in_use,
        })
    }
}

/// What is on this machine's disk for one model.
#[derive(Default)]
struct Seen {
    complete: bool,
    received: u64,
    in_use: bool,
    gone: bool,
}

/// Deletes every model and file that nobody wants here, and looks at the rest.
/// `listed` also has the models that must go, which only then can be `gone`.
fn clean(
    shelf: &Shelf,
    listed: &BTreeSet<Uuid>,
    wanted: &BTreeMap<Uuid, WantedModel>,
) -> std::io::Result<BTreeMap<Uuid, Seen>> {
    let mut seen = BTreeMap::new();
    // The control nodes may have forgotten a model that is still here.
    let here = shelf.list()?.into_iter().collect();
    for &id in listed.union(&here) {
        if !wanted.contains_key(&id) {
            let gone = shelf.remove(id)?;
            seen.insert(
                id,
                Seen {
                    complete: !gone && shelf.path(id).is_some(),
                    in_use: !gone,
                    gone,
                    ..Seen::default()
                },
            );
        }
    }
    let files = wanted
        .values()
        .flat_map(|model| model.contents().into_keys())
        .collect();
    shelf.sweep(&files)?;
    for (&id, model) in wanted {
        seen.insert(
            id,
            Seen {
                complete: shelf.complete(model),
                received: shelf.received(model),
                in_use: shelf.held(id)?,
                gone: false,
            },
        );
    }
    Ok(seen)
}

fn read(told: &Told) -> Option<WantedModel> {
    if !told.spec.valid() {
        return None;
    }
    let files = told.spec.files.iter().map(|file| {
        let Ok(Checksum::Sha256(digest)) = format!("sha256:{}", file.sha256).parse() else {
            return None;
        };
        Some(ListedFile {
            path: file.path.clone(),
            size: file.size_bytes,
            sha256: Digest(digest),
        })
    });
    Some(WantedModel {
        id: told.id,
        name: ModelName::new(&told.spec.repository, &told.spec.revision).ok()?,
        files: files.collect::<Option<_>>()?,
    })
}

fn refusal(error: DownloadError) -> ModelRefusal {
    match error {
        DownloadError::DiskFull { .. } => ModelRefusal::NotEnoughSpace,
        DownloadError::Changed
        | DownloadError::WrongSize { .. }
        | DownloadError::TooLarge { .. } => ModelRefusal::ChecksumMismatch,
        DownloadError::Refused { status: 401 | 403 } => ModelRefusal::NeedsAccount,
        DownloadError::Refused { status: 404 | 410 } => ModelRefusal::NotFound,
        DownloadError::HostNotAllowed | DownloadError::AddressNotAllowed => {
            ModelRefusal::HostNotAllowed
        }
        DownloadError::Unreachable
        | DownloadError::Refused { .. }
        | DownloadError::BadAnswer
        | DownloadError::Cancelled => ModelRefusal::PublisherUnavailable,
        DownloadError::Invalid(_) | DownloadError::Busy | DownloadError::Io(_) => {
            ModelRefusal::StorageFailed
        }
    }
}

#[cfg(test)]
mod tests;
