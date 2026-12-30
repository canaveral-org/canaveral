//! A sign-in's reads. A reader keeps its subscriptions for as long as it uses
//! them, and a request lives only while someone awaits it.

use std::{
    collections::{BTreeSet, HashMap},
    future::Future,
    ops::Deref,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant, SystemTime},
};

use canaveral_sdk::{
    collect_pages, types::Id, ApiResponse, Call, CanaveralClient, Collected, Error,
    GetServiceMetricsOptions, ListOptions, WatchSubject,
};
use futures_util::{future::Shared, FutureExt as _};
use serde_json::Value;

use super::followers::Scope;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum AnswerKind {
    Resource,
    LastExit,
    Metrics {
        generation: u64,
        step: Option<u16>,
        since: Option<u64>,
    },
}

#[derive(PartialEq, Eq, Hash, Clone)]
struct Key {
    path: String,
    answer: AnswerKind,
    topic: Option<Topic>,
}

impl Key {
    fn new(path: &str, answer: AnswerKind) -> Self {
        Self {
            path: path.into(),
            answer,
            topic: Topic::path(path),
        }
    }

    fn versions<T: Tracked>(&self, value: &T) -> Vec<(Topic, u64)> {
        self.topic
            .filter(|_| self.answer == AnswerKind::Resource)
            .map(|topic| value.versions(topic, Topic::is_whole(&self.path)))
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Topic {
    scope: Scope,
    kind: &'static str,
    id: Option<Id>,
}

impl Topic {
    fn path(path: &str) -> Option<Self> {
        let pieces: Vec<_> = path.trim_start_matches('/').split('/').collect();
        let (scope, collection, identity) = match pieces.as_slice() {
            ["organisations", organisation, "projects", project, collection, rest @ ..] => (
                Scope::Project(organisation.parse().ok()?, project.parse().ok()?),
                *collection,
                rest.first().copied(),
            ),
            ["organisations", organisation, collection, rest @ ..] => (
                Scope::Organisation(organisation.parse().ok()?),
                *collection,
                rest.first().copied(),
            ),
            [collection, rest @ ..] => (Scope::Installation, *collection, rest.first().copied()),
            _ => return None,
        };
        let kind = match collection {
            "organisations" => "organisation",
            "projects" => "project",
            "installation" => "installation",
            "nodes" => "node",
            "members" if matches!(scope, Scope::Project(..)) => "project_member",
            "members" => "organisation_member",
            "services" => "service",
            "volumes" => "volume",
            "routes" => "route",
            "vms" => "vm",
            "databases" => "database",
            "secrets" => "secret",
            "builds" => "build",
            "keys" => "project_key",
            "canvas" => "project_canvas",
            "ephemeral-requests" => "ephemeral",
            "join-tokens" => "join_token",
            "setup-credentials" => "setup_audit",
            "system-images" => "system_image",
            "volume-snapshots" => "volume_snapshot",
            _ => return None,
        };
        Some(Self {
            scope,
            kind,
            id: identity.and_then(|id| id.parse().ok()),
        })
    }

    /// Whether `path` is that of a list or of one resource, and not of a part
    /// below it. A part can have a counter of its own: the ETag of a hostname
    /// is the number of its claim, not the version of its route.
    fn is_whole(path: &str) -> bool {
        let pieces: Vec<_> = path.trim_start_matches('/').split('/').collect();
        let below = match pieces.as_slice() {
            ["organisations", _, "projects", _, _, rest @ ..] => rest,
            ["organisations", _, _, rest @ ..] => rest,
            [_, rest @ ..] => rest,
            [] => return false,
        };
        match below {
            [] => true,
            [id] => id.parse::<Id>().is_ok(),
            _ => false,
        }
    }

    fn matches(self, subject: &WatchSubject) -> bool {
        if self.kind != subject.kind
            && !(self.kind == "project" && subject.kind == "project_member")
        {
            return false;
        }
        let scope = match self.scope {
            Scope::Installation => true,
            Scope::Organisation(org) => subject.organisation_id.is_none_or(|id| id == org),
            Scope::Project(org, project) => {
                subject.organisation_id.is_none_or(|id| id == org)
                    && subject.project_id.is_none_or(|id| id == project)
            }
        };
        scope
            && (self.kind == "project" && subject.kind == "project_member"
                || self.id.is_none_or(|id| id == subject.id))
    }

    fn within(self, scope: Scope) -> bool {
        match (scope, self.scope) {
            (Scope::Organisation(organisation), Scope::Project(org, _)) => organisation == org,
            (scope, topic) => scope == topic,
        }
    }
}

type Answer<T> = Result<T, Error>;
type Fetched<T> = (Answer<T>, bool);
type Flight<T> = Shared<Pin<Box<dyn Future<Output = Fetched<T>> + Send>>>;
type Versions = Arc<Mutex<HashMap<Topic, u64>>>;
type Pause = Pin<Box<dyn Future<Output = ()> + Send>>;
const REPORT_INTERVAL: Duration = Duration::from_secs(2);

trait Tracked {
    /// The versions in an answer on the path of `topic`, which is that of a
    /// `whole` resource or list, or of a part of one.
    fn versions(&self, topic: Topic, whole: bool) -> Vec<(Topic, u64)>;
}

fn object_version(value: &Value, topic: Topic, etag: Option<u64>) -> Option<(Topic, u64)> {
    let named = value["id"].as_str().and_then(|id| id.parse().ok());
    let id = topic.id.or(named)?;
    if named.is_some_and(|named| named != id) {
        return None;
    }
    let version = etag.or_else(|| value["version"].as_u64())?;
    Some((
        Topic {
            id: Some(id),
            ..topic
        },
        version,
    ))
}

impl Tracked for ApiResponse {
    fn versions(&self, topic: Topic, whole: bool) -> Vec<(Topic, u64)> {
        // An action below a resource can answer with the resource itself.
        let known = whole || topic.id.is_some() && self.data.get("id").is_some();
        known
            .then(|| object_version(&self.data, topic, self.version.filter(|_| whole)))
            .flatten()
            .into_iter()
            .collect()
    }
}

impl Tracked for Collected {
    fn versions(&self, topic: Topic, whole: bool) -> Vec<(Topic, u64)> {
        if !whole {
            return Vec::new();
        }
        self.items
            .iter()
            .filter_map(|item| object_version(item, topic, None))
            .collect()
    }
}

/// Orders requests and changes even when several happen in one UI clock tick.
pub(super) fn mark() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy)]
pub(super) struct Asked {
    pub order: u64,
    pub clock: Instant,
    pub at: SystemTime,
}

impl Asked {
    pub(super) fn now(clock: Instant) -> Self {
        Self {
            order: mark(),
            clock,
            at: SystemTime::now(),
        }
    }
}

struct Entry<T> {
    flight: Option<(Asked, Weak<Flight<T>>)>,
    started: Option<Asked>,
    good: Option<Cached<T>>,
    answered: u64,
    due: u64,
    failure: Option<Error>,
}

struct Cached<T> {
    asked: Asked,
    value: T,
}

impl<T> Default for Entry<T> {
    fn default() -> Self {
        Self {
            flight: None,
            started: None,
            good: None,
            answered: 0,
            due: 0,
            failure: None,
        }
    }
}

type Slot<T> = Mutex<Entry<T>>;
type Pool<T> = Arc<Mutex<HashMap<Key, Weak<Slot<T>>>>>;
type Uses<T> = Arc<Mutex<HashMap<Key, Use<T>>>>;

struct Use<T> {
    slot: Arc<Slot<T>>,
    seen: u64,
    needed: bool,
}

/// Created anew when the credentials or the account's access change.
#[derive(Clone, Default)]
pub(super) struct SharedReads {
    resources: Pool<ApiResponse>,
    lists: Pool<Collected>,
    checkpoints: Arc<Mutex<HashMap<Scope, String>>>,
    versions: Versions,
}

impl SharedReads {
    pub(super) fn same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.resources, &other.resources)
    }

    pub(super) fn checkpoint(&self, scope: Scope) -> Option<String> {
        self.checkpoints
            .lock()
            .expect("lock watch checkpoints")
            .get(&scope)
            .cloned()
    }

    pub(super) fn reported(&self, subject: &WatchSubject) {
        self.invalidate(|key| key.topic.is_some_and(|topic| topic.matches(subject)));
    }

    pub(super) fn relist(&self, scope: Scope) {
        self.invalidate(|key| key.topic.is_some_and(|topic| topic.within(scope)));
    }

    pub(super) fn reconnect(&self) {
        self.invalidate(|_| true);
    }

    pub(super) fn wrote(&self, path: &str, response: &ApiResponse) {
        let Some(topic) = Topic::path(path) else {
            return;
        };
        let report = response.versions(topic, Topic::is_whole(path));
        {
            let mut versions = self.versions.lock().expect("lock resource versions");
            for (resource, version) in report {
                let floor = versions.entry(resource).or_default();
                *floor = (*floor).max(version);
            }
        }
        self.invalidate(|key| {
            key.topic.is_some_and(|read| {
                read.scope == topic.scope
                    && read.kind == topic.kind
                    && (read.id.is_none() || read.id == topic.id)
            })
        });
    }

    fn invalidate(&self, matches: impl Fn(&Key) -> bool) {
        let at = mark();
        invalidate_pool(&self.resources, at, &matches);
        invalidate_pool(&self.lists, at, &matches);
    }
}

fn invalidate_pool<T>(pool: &Pool<T>, at: u64, matches: &impl Fn(&Key) -> bool) {
    let pool = pool.lock().expect("lock the shared reads");
    for (_, slot) in pool.iter().filter(|(key, _)| matches(key)) {
        if let Some(slot) = slot.upgrade() {
            let mut entry = slot.lock().expect("lock the answer");
            entry.due = entry.due.max(at);
        }
    }
}

/// One reader's hold on the answers that it uses.
#[derive(Clone, Default)]
pub(super) struct Reader {
    resources: Uses<ApiResponse>,
    lists: Uses<Collected>,
}

impl Reader {
    pub(super) fn round(&self) -> Self {
        Self {
            resources: inherited(&self.resources),
            lists: inherited(&self.lists),
        }
    }

    pub(super) fn finish(&self) {
        self.resources
            .lock()
            .expect("lock the reader")
            .retain(|_, using| using.needed);
        self.lists
            .lock()
            .expect("lock the reader")
            .retain(|_, using| using.needed);
    }

    pub(super) fn keep_lists(&mut self) {
        self.resources = Uses::default();
    }

    pub(super) fn invalidate(&self, at: u64) {
        invalidate_uses(&self.resources, at);
        invalidate_uses(&self.lists, at);
    }

    pub(super) fn is_due(&self) -> bool {
        due_uses(&self.resources) || due_uses(&self.lists)
    }

    pub(super) fn projects(&self) -> Vec<Scope> {
        self.lists
            .lock()
            .expect("lock the reader")
            .keys()
            .filter_map(|key| match key.topic?.scope {
                scope @ Scope::Project(..) => Some(scope),
                _ => None,
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

fn invalidate_uses<T>(uses: &Uses<T>, at: u64) {
    let uses = uses.lock().expect("lock the reader");
    for using in uses.values() {
        let mut entry = using.slot.lock().expect("lock the answer");
        entry.due = entry.due.max(at);
    }
}

fn due_uses<T>(uses: &Uses<T>) -> bool {
    let uses = uses.lock().expect("lock the reader");
    uses.values().any(|using| {
        let entry = using.slot.lock().expect("lock the answer");
        entry.due > entry.answered
            || using.seen < entry.due
            || (entry.failure.is_some() && using.seen < entry.answered)
    })
}

fn inherited<T>(uses: &Uses<T>) -> Uses<T> {
    let uses = uses.lock().expect("lock the reader");
    let inherited = uses.iter().map(|(key, using)| {
        (
            key.clone(),
            Use {
                slot: using.slot.clone(),
                seen: using.seen,
                needed: false,
            },
        )
    });
    Arc::new(Mutex::new(inherited.collect()))
}

#[derive(Clone)]
pub(in crate::api) struct ReadClient {
    client: CanaveralClient,
    shared: SharedReads,
    reader: Reader,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    pause: Arc<dyn Fn(Duration) -> Pause + Send + Sync>,
    after: u64,
    unchanged: bool,
    pace: bool,
    receipt: Arc<Mutex<Receipt>>,
}

#[derive(Default)]
struct Receipt {
    oldest: Option<Asked>,
    outdated: bool,
    versions: HashMap<Topic, u64>,
}

impl Deref for ReadClient {
    type Target = CanaveralClient;

    fn deref(&self) -> &CanaveralClient {
        &self.client
    }
}

impl ReadClient {
    pub(super) fn new(
        client: CanaveralClient,
        shared: SharedReads,
        reader: Reader,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
    ) -> Self {
        Self {
            client,
            shared,
            reader,
            clock: Arc::new(clock),
            pause: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
            after: 0,
            unchanged: false,
            pace: false,
            receipt: Arc::default(),
        }
    }

    pub(super) fn after(mut self, mark: u64) -> Self {
        self.after = mark;
        self
    }

    pub(super) fn reuse_unchanged(mut self, unchanged: bool, pace: bool) -> Self {
        self.unchanged = unchanged;
        self.pace = pace;
        self
    }

    pub(super) fn pause_with(
        mut self,
        pause: impl Fn(Duration) -> Pause + Send + Sync + 'static,
    ) -> Self {
        self.pause = Arc::new(pause);
        self
    }

    pub(super) fn asked(&self) -> Option<Asked> {
        self.receipt.lock().expect("lock the read receipt").oldest
    }

    pub(super) fn outdated(&self) -> bool {
        let receipt = self.receipt.lock().expect("lock the read receipt");
        receipt.outdated
            || precedes_known_version(
                &receipt.versions,
                &self.shared.versions.lock().expect("lock resource versions"),
            )
    }

    fn received<T: Tracked>(
        &self,
        key: &Key,
        ((answer, outdated), asked): (Fetched<T>, Asked),
    ) -> Answer<T> {
        let mut receipt = self.receipt.lock().expect("lock the read receipt");
        if receipt.oldest.is_none_or(|old| asked.order < old.order) {
            receipt.oldest = Some(asked);
        }
        receipt.outdated |= outdated;
        if let Ok(value) = &answer {
            for (resource, version) in key.versions(value) {
                let newest = receipt.versions.entry(resource).or_default();
                *newest = (*newest).max(version);
            }
        }
        answer
    }

    pub(super) fn scope(&self) -> &SharedReads {
        &self.shared
    }

    /// Reads a GET with its default options.
    pub(in crate::api) async fn get<R>(&self, call: Call<R>) -> Answer<ApiResponse> {
        self.resource(call, AnswerKind::Resource).await
    }

    /// The output read has more data and needs a different permission.
    pub(super) async fn last_exit<R>(&self, call: Call<R>) -> Answer<ApiResponse> {
        self.resource(call, AnswerKind::LastExit).await
    }

    pub(super) async fn service_metrics(
        &self,
        (organisation, project, service): (Id, Id, Id),
        generation: u64,
        options: GetServiceMetricsOptions,
    ) -> Answer<ApiResponse> {
        let kind = AnswerKind::Metrics {
            generation,
            step: options.step,
            since: options.since,
        };
        let call = self
            .client
            .get_service_metrics(organisation, project, service, options);
        self.resource(call, kind).await
    }

    async fn resource<R>(&self, call: Call<R>, kind: AnswerKind) -> Answer<ApiResponse> {
        assert_eq!(call.route().method, "GET");
        let key = Key::new(call.path(), kind);
        self.received(
            &key,
            answer(
                self,
                &self.shared.resources,
                &self.reader.resources,
                &key,
                call.untyped().send(),
            )
            .await,
        )
    }

    /// Shares a whole list using the SDK's default page size and cursor handling.
    pub(in crate::api) async fn list<R: 'static>(
        &self,
        page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
    ) -> Answer<Collected> {
        let first = page(&self.client, ListOptions::default());
        assert_eq!(first.route().method, "GET");
        let scope = match first.route().operation_id {
            "listNodes" | "listOrganisations" => Some(Scope::Installation),
            "listProjects" => first
                .path()
                .trim_end_matches("/projects")
                .rsplit('/')
                .next()
                .and_then(|id| id.parse().ok())
                .map(Scope::Organisation),
            _ => None,
        };
        let key = Key::new(first.path(), AnswerKind::Resource);
        let client = self.client.clone();
        let read = collect_pages(move |cursor| {
            page(
                &client,
                ListOptions {
                    cursor,
                    limit: None,
                },
            )
        });
        let collected = self.received(
            &key,
            answer(self, &self.shared.lists, &self.reader.lists, &key, read).await,
        )?;
        if let Some((scope, cursor)) = scope.zip(collected.watch_cursor.as_ref()) {
            self.shared
                .checkpoints
                .lock()
                .expect("lock watch checkpoints")
                .entry(scope)
                .or_insert_with(|| cursor.clone());
        }
        Ok(collected)
    }
}

async fn answer<T: Tracked + Clone + Send + Sync + 'static>(
    client: &ReadClient,
    pool: &Pool<T>,
    uses: &Uses<T>,
    key: &Key,
    read: impl Future<Output = Answer<T>> + Send + 'static,
) -> (Fetched<T>, Asked) {
    let mut read = Some(read);
    loop {
        match attempt(client, pool, uses, key, &mut read) {
            Attempt::Ready(answer, asked) => return (answer, asked),
            Attempt::InFlight(asked, flight) => {
                return (flight.as_ref().clone().await, asked);
            }
            Attempt::Wait(delay) => (client.pause)(delay).await,
        }
    }
}

enum Attempt<T> {
    Ready(Fetched<T>, Asked),
    InFlight(Asked, Arc<Flight<T>>),
    Wait(Duration),
}

fn attempt<T: Tracked + Clone + Send + Sync + 'static>(
    client: &ReadClient,
    pool: &Pool<T>,
    uses: &Uses<T>,
    key: &Key,
    read: &mut Option<impl Future<Output = Answer<T>> + Send + 'static>,
) -> Attempt<T> {
    let now = (client.clock)();
    let after = client.after;
    let versions = &client.shared.versions;
    let mut uses = uses.lock().expect("lock the reader");
    let using = uses.entry(key.clone()).or_insert_with(|| {
        let mut pool = pool.lock().expect("lock the shared reads");
        let slot = pool.get(key).and_then(Weak::upgrade).unwrap_or_else(|| {
            pool.retain(|_, slot| slot.strong_count() > 0);
            let slot = Arc::new(Slot::default());
            pool.insert(key.clone(), Arc::downgrade(&slot));
            slot
        });
        Use {
            slot,
            seen: 0,
            needed: false,
        }
    });
    let slot = &using.slot;
    let mut entry = slot.lock().expect("lock the answer");
    using.needed = true;
    entry.due = entry.due.max(after);
    let due = entry.due > entry.answered;
    if let Some(saved) = &entry.good {
        let opening = using.seen == 0 && after == 0;
        let can_reuse = !due
            && entry.failure.is_none()
            && (client.unchanged
                || (saved.asked.order > using.seen
                    && now.saturating_duration_since(saved.asked.clock)
                        < super::live::REFRESH_INTERVAL));
        if opening || can_reuse {
            using.seen = saved.asked.order;
            let outdated = below_known_version(key, &saved.value, versions);
            if !outdated {
                return Attempt::Ready((Ok(saved.value.clone()), false), saved.asked);
            }
        }
    }
    let pending = entry
        .flight
        .as_ref()
        .and_then(|(asked, flight)| flight.upgrade().map(|flight| (*asked, flight)));
    if let Some(pending) = pending {
        using.seen = pending.0.order;
        return Attempt::InFlight(pending.0, pending.1);
    }
    if client.pace {
        if let Some(started) = entry.started {
            let remaining = (started.clock + REPORT_INTERVAL).saturating_duration_since(now);
            if !remaining.is_zero() {
                return Attempt::Wait(remaining);
            }
        }
    }
    let asked = Asked::now(now);
    using.seen = asked.order;
    entry.started = Some(asked);
    let weak = Arc::downgrade(slot);
    let versions = versions.clone();
    let key = key.clone();
    let read = read.take().expect("the request has not been started");
    let flight: Pin<Box<dyn Future<Output = Fetched<T>> + Send>> = Box::pin(async move {
        let result = read.await;
        let outdated = result
            .as_ref()
            .is_ok_and(|value| below_known_version(&key, value, &versions));
        if let Some(slot) = weak.upgrade() {
            let mut entry = slot.lock().expect("lock the answer");
            entry.flight = None;
            entry.answered = asked.order;
            entry.failure = result.as_ref().err().cloned();
            match &result {
                Ok(_) if outdated => entry.due = entry.due.max(mark()),
                Ok(value) => {
                    entry.good = Some(Cached {
                        asked,
                        value: value.clone(),
                    })
                }
                Err(error) if !error.is_transient() => entry.good = None,
                Err(_) => {}
            }
        }
        (result, outdated)
    });
    let flight = Arc::new(flight.shared());
    entry.flight = Some((asked, Arc::downgrade(&flight)));
    Attempt::InFlight(asked, flight)
}

fn below_known_version<T: Tracked>(key: &Key, value: &T, versions: &Versions) -> bool {
    let observed = key.versions(value);
    let mut versions = versions.lock().expect("lock resource versions");
    if precedes_known_version(
        observed.iter().map(|(topic, version)| (topic, version)),
        &versions,
    ) {
        return true;
    }
    for (resource, version) in observed {
        versions.insert(resource, version);
    }
    false
}

fn precedes_known_version<'a>(
    observed: impl IntoIterator<Item = (&'a Topic, &'a u64)>,
    known: &HashMap<Topic, u64>,
) -> bool {
    observed
        .into_iter()
        .any(|(resource, version)| known.get(resource).is_some_and(|known| known > version))
}

#[cfg(test)]
mod tests {
    use std::{future::poll_fn, task::Poll};

    use canaveral_sdk::{
        testing::{FakeApi, FakeReply, FakeResponse},
        Uuid,
    };
    use serde_json::json;

    use super::*;

    fn run(test: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test);
    }

    fn handle(api: &FakeApi, scope: &SharedReads) -> ReadClient {
        ReadClient::new(api.client(), scope.clone(), Reader::default(), Instant::now)
    }

    async fn pending<T>(future: Pin<&mut impl Future<Output = T>>) {
        let mut future = future;
        poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
    }

    fn fixture(client: &ReadClient, id: u128) -> Call {
        client
            .get_service(
                Uuid::from_u128(1),
                Uuid::from_u128(2),
                Uuid::from_u128(id),
                Default::default(),
            )
            .untyped()
    }

    /// Collections whose changes the server does not report. A read of one is
    /// repeated on a timer.
    const WITHOUT_REPORTS: &[&str] = &[
        "apps",
        "client-connections",
        "ephemeral-ceiling",
        "ephemeral-choices",
        "ephemeral-policy",
        "ephemeral-queue",
        "image-lookup",
        "ingress-delegation",
        "me",
        "model-lookup",
        "models",
        "node-maintenance",
        "node-metrics",
        "openapi.json",
        "operators",
        "placement",
        "priority",
        "priority-levels",
        "role-changes",
        "setting-changes",
        "settings",
        "watch",
        "work-queue",
    ];

    /// The kinds that the server names in its reports.
    const REPORTED: &[&str] = &[
        "database",
        "ephemeral",
        "installation",
        "join_token",
        "node",
        "organisation",
        "organisation_member",
        "project",
        "project_key",
        "project_member",
        "route",
        "secret",
        "service",
        "setup_audit",
        "system_image",
        "vm",
        "volume",
        "volume_snapshot",
    ];

    #[test]
    fn every_read_hears_its_reports_or_is_named_as_one_without() {
        let mut lists = 0;
        for call in FakeApi::new().client().sample_calls() {
            let route = call.route();
            if route.method != "GET" {
                continue;
            }
            let path = call.path();
            let Some(topic) = Topic::path(path) else {
                let pieces: Vec<_> = path.trim_start_matches('/').split('/').collect();
                let collection = match pieces.as_slice() {
                    ["organisations", _, "projects", _, collection, ..]
                    | ["organisations", _, collection, ..]
                    | [collection, ..] => collection,
                    [] => unreachable!(),
                };
                assert!(
                    WITHOUT_REPORTS.contains(collection),
                    "{} has no topic, so it would not hear a report",
                    route.operation_id
                );
                continue;
            };
            if topic.kind == "project_canvas" {
                continue;
            }
            assert!(
                REPORTED.contains(&topic.kind),
                "{} waits for {}, which the server never names",
                route.operation_id,
                topic.kind
            );
            lists += usize::from(topic.id.is_none());
            let (organisation_id, project_id) = match topic.scope {
                Scope::Installation => (None, None),
                Scope::Organisation(organisation) => (Some(organisation), None),
                Scope::Project(organisation, project) => (Some(organisation), Some(project)),
            };
            let subject = WatchSubject {
                kind: topic.kind.into(),
                id: topic.id.unwrap_or(Uuid::from_u128(7)),
                organisation_id,
                project_id,
            };
            assert!(topic.matches(&subject), "{}", route.operation_id);
        }
        assert!(lists > 10, "the lists of the API are in the samples");
    }

    #[test]
    fn a_part_of_a_resource_does_not_say_its_version() {
        run(async {
            let api = FakeApi::new();
            let client = api.client();
            let (organisation, project) = (Uuid::from_u128(1), Uuid::from_u128(2));
            let id = Uuid::from_u128(3);
            let claim = || {
                FakeResponse::new(200, json!({ "routeId": id, "generation": 900 }))
                    .header("etag", "\"900\"")
            };
            let parts = [
                client.get_hostname(organisation, project, id).untyped(),
                client
                    .get_ingress_publication(organisation, project, id)
                    .untyped(),
                client.list_node_settings(id).untyped(),
            ];
            for part in parts {
                let scope = SharedReads::default();
                let whole = match part.path().starts_with("/nodes") {
                    true => client.get_node(id).untyped(),
                    false => client.get_route(organisation, project, id).untyped(),
                };
                let operation = part.route().operation_id;
                let read = handle(&api, &scope);
                api.reply(operation, claim());
                let answer = read.get(part.clone()).await.unwrap();
                assert_eq!(answer.version, Some(900), "{operation}");
                scope.wrote(part.path(), &answer);

                let resource = json!({ "id": id, "version": 4 });
                api.reply(
                    whole.route().operation_id,
                    FakeResponse::new(200, resource).header("etag", "\"4\""),
                );
                read.get(whole.clone()).await.unwrap();
                assert!(!read.outdated(), "{operation} set the version of another");
            }
        });
    }

    #[test]
    fn an_action_that_answers_with_its_resource_says_its_version() {
        run(async {
            let api = FakeApi::new();
            let id = Uuid::from_u128(3);
            let call = api.client().roll_back_service(
                Uuid::from_u128(1),
                Uuid::from_u128(2),
                id,
                8,
                canaveral_sdk::types::ServiceRollback {
                    generation: 1,
                    manager: None,
                },
            );
            let scope = SharedReads::default();
            let topic = Topic::path(call.path()).unwrap();
            for (named, version, known) in [(Uuid::from_u128(4), 90, None), (id, 9, Some(9))] {
                let body = json!({ "id": named, "version": version });
                api.reply(call.route().operation_id, FakeResponse::new(200, body));
                let answer = call.clone().untyped().send().await.unwrap();
                scope.wrote(call.path(), &answer);
                let versions = scope.versions.lock().unwrap();
                assert_eq!(versions.get(&topic).copied(), known);
            }
        });
    }

    #[test]
    fn a_list_reader_reuses_all_the_pages() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let first = handle(&api, &scope);
            let list = |client: &CanaveralClient, options| {
                client.list_services(Uuid::from_u128(1), Uuid::from_u128(2), options)
            };
            api.reply(
                "listServices",
                FakeResponse::new(
                    200,
                    json!({
                        "items": [1], "nextCursor": "next", "watchCursor": "first",
                    }),
                ),
            );
            api.reply(
                "listServices",
                FakeResponse::new(200, json!({ "items": [2] })),
            );
            let initial = first.list(list).await.unwrap();
            let later = handle(&api, &scope);
            assert_eq!(later.list(list).await.unwrap(), initial);
            assert_eq!(initial.items, [json!(1), json!(2)]);
            assert_eq!(api.requests().len(), 2);
            assert_eq!(api.requests()[1].query, [("cursor".into(), "next".into())]);
        });
    }

    #[test]
    fn a_second_reader_joins_a_pending_read_and_a_later_one_reuses_its_answer() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let first = handle(&api, &scope);
            let second = handle(&api, &scope);
            let reply = api.reply_later("getService");
            let mut first_read = Box::pin(first.get(fixture(&first, 3)));
            let mut second_read = Box::pin(second.get(fixture(&second, 3)));
            pending(first_read.as_mut()).await;
            pending(second_read.as_mut()).await;
            assert_eq!(api.requests().len(), 1);
            reply.send(FakeResponse::new(200, json!({ "version": 1 })));
            let first_answer = first_read.await.unwrap();
            let second_answer = second_read.await.unwrap();
            assert_eq!(first_answer.data, second_answer.data);
            assert_eq!(first.asked().unwrap().at, second.asked().unwrap().at);
            let later = handle(&api, &scope);
            assert_eq!(
                later.get(fixture(&later, 3)).await.unwrap().data,
                first_answer.data
            );
            assert_eq!(api.requests().len(), 1);

            api.reply(
                "getService",
                FakeResponse::new(200, json!({ "version": 2 })),
            );
            let next = second.get(fixture(&second, 3)).await.unwrap();
            assert_eq!(first.get(fixture(&first, 3)).await.unwrap().data, next.data);
            assert_eq!(api.requests().len(), 2);
        });
    }

    #[test]
    fn a_late_answer_is_shown_and_leaves_the_shared_key_due() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let saved = handle(&api, &scope);
            api.reply("getService", FakeResponse::new(200, json!("saved")));
            saved.get(fixture(&saved, 3)).await.unwrap();

            let pending_read = handle(&api, &scope);
            let old = api.reply_later("getService");
            let mut older_answer = Box::pin(pending_read.get(fixture(&pending_read, 4)));
            pending(older_answer.as_mut()).await;
            let changed = mark();

            let reader = handle(&api, &scope).after(changed);
            api.reply("getService", FakeResponse::new(200, json!("new")));
            assert_eq!(reader.get(fixture(&reader, 3)).await.unwrap().data, "new");

            let other = handle(&api, &scope).after(changed);
            let mut joined = Box::pin(other.get(fixture(&other, 4)));
            pending(joined.as_mut()).await;
            assert_eq!(api.requests().len(), 3);
            old.send(FakeResponse::new(200, json!("before the change")));
            assert_eq!(older_answer.await.unwrap().data, "before the change");
            assert_eq!(joined.await.unwrap().data, "before the change");
            assert!(other.reader.is_due());

            let reopened = handle(&api, &scope);
            assert_eq!(
                reopened.get(fixture(&reopened, 4)).await.unwrap().data,
                "before the change"
            );
            assert!(
                reopened.reader.is_due(),
                "the due mark belongs to the shared key"
            );
            api.reply(
                "getService",
                FakeResponse::new(200, json!("after the change")),
            );
            assert_eq!(
                reopened.get(fixture(&reopened, 4)).await.unwrap().data,
                "after the change",
            );
            assert!(!reopened.reader.is_due());
            assert!(
                other.reader.is_due(),
                "the second reader still shows the late answer"
            );
            let other = ReadClient::new(
                api.client(),
                scope.clone(),
                other.reader.round(),
                Instant::now,
            );
            assert_eq!(
                other.get(fixture(&other, 4)).await.unwrap().data,
                "after the change"
            );
            assert!(!other.reader.is_due());
            assert_eq!(api.requests().len(), 4);
        });
    }

    #[test]
    fn a_new_round_does_not_duplicate_a_pending_request() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let first = handle(&api, &scope);
            let old = api.reply_later("getService");
            let mut first_read = Box::pin(first.get(fixture(&first, 3)));
            pending(first_read.as_mut()).await;

            let next_round = ReadClient::new(
                api.client(),
                scope.clone(),
                first.reader.round(),
                Instant::now,
            );
            let mut next_read = Box::pin(next_round.get(fixture(&next_round, 3)));
            pending(next_read.as_mut()).await;
            assert_eq!(api.requests().len(), 1);
            old.send(FakeResponse::new(200, json!("before the change")));
            assert_eq!(first_read.await.unwrap().data, "before the change");
            assert_eq!(next_read.await.unwrap().data, "before the change");

            let later = handle(&api, &scope);
            assert_eq!(
                later.get(fixture(&later, 3)).await.unwrap().data,
                "before the change"
            );
            assert_eq!(api.requests().len(), 1);
        });
    }

    #[test]
    fn a_new_reader_asks_after_a_saved_refusal() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let first = handle(&api, &scope);
            api.reply("getService", FakeResponse::problem(403, "forbidden"));
            assert_eq!(
                first.get(fixture(&first, 3)).await.unwrap_err().status(),
                Some(403)
            );
            let later = handle(&api, &scope);
            api.reply("getService", FakeResponse::new(200, json!("available")));
            assert_eq!(
                later.get(fixture(&later, 3)).await.unwrap().data,
                "available"
            );
            assert_eq!(api.requests().len(), 2);
        });
    }

    #[test]
    fn a_read_cannot_move_a_resource_behind_a_confirmed_write() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let reader = handle(&api, &scope);
            let service = Uuid::from_u128(3);
            let previous = api.reply_later("getService");
            let mut before = Box::pin(reader.get(fixture(&reader, 3)));
            pending(before.as_mut()).await;

            let changed = json!({ "id": service, "version": 5 });
            api.reply(
                "editService",
                FakeResponse::new(200, json!({ "version": 5 })),
            );
            let client = api.client();
            let write = client.edit_service(
                Uuid::from_u128(1),
                Uuid::from_u128(2),
                service,
                4,
                canaveral_sdk::Body::raw(json!({})),
            );
            let response = write.clone().untyped().send().await.unwrap();
            scope.wrote(write.path(), &response);
            previous.send(FakeResponse::new(
                200,
                json!({ "id": service, "version": 4 }),
            ));
            before.await.unwrap();
            assert!(reader.outdated());
            assert!(reader.reader.is_due());

            let following = handle(&api, &scope);
            api.reply("getService", FakeResponse::new(200, changed));
            assert_eq!(
                following.get(fixture(&following, 3)).await.unwrap().data["version"],
                5
            );
            assert!(!following.outdated());
            assert!(!following.reader.is_due());
        });
    }

    #[test]
    fn generated_shared_reads_converge_without_duplicate_requests() {
        const SEED: u64 = 0x9545_e10d_ab3b_f1d3;
        eprintln!("shared read seed: {SEED:#x}");
        run(async {
            for online in [false, true] {
                generated_reads(SEED, online).await;
            }
        });
    }

    type Reading = Pin<Box<dyn Future<Output = (ReadClient, Answer<ApiResponse>)>>>;

    #[derive(Default)]
    struct Viewer {
        reader: Reader,
        shown: Option<(u64, u64)>,
        failure: Option<u16>,
        opened: bool,
        paced: bool,
        reading: Option<Reading>,
    }

    fn versioned_service(version: u64) -> FakeResponse {
        FakeResponse::new(200, json!({ "id": Uuid::from_u128(3), "version": version }))
    }

    async fn generated_reads(seed: u64, online: bool) {
        let api = FakeApi::new();
        let origin = Instant::now();
        let clock = Arc::new(AtomicU64::default());
        let mut scope = SharedReads::default();
        let mut retained = Reader::default();
        let mut viewers: [Viewer; 3] = Default::default();
        let mut queue = None;
        let mut pending = None;
        let mut last_request = None;
        let mut reads = 0;
        let mut version = 1;
        let mut fault = None;
        let mut random = seed;
        let mut listening = online;
        let mut quiet_steps = Vec::new();
        let subject = WatchSubject {
            kind: "service".into(),
            id: Uuid::from_u128(3),
            organisation_id: Some(Uuid::from_u128(1)),
            project_id: Some(Uuid::from_u128(2)),
        };
        let received =
            move |clock: &AtomicU64| origin + Duration::from_secs(clock.load(Ordering::Relaxed));

        for now in 0..=360 {
            tokio::task::yield_now().await;
            clock.store(now, Ordering::Relaxed);
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let chosen = (random % 3) as usize;
            let quiet = now >= 320;
            let mut action = false;
            if now == 320 {
                version += 1;
                fault = None;
                listening = online;
                for viewer in &mut viewers {
                    if !viewer.opened {
                        *viewer = Viewer {
                            opened: true,
                            ..Default::default()
                        };
                    }
                }
                if online {
                    scope.reported(&subject);
                }
            } else if !quiet {
                match (random >> 18) % 12 {
                    0..=2 => {
                        version += 1;
                        if listening {
                            scope.reported(&subject);
                        }
                    }
                    3 => {
                        version += 1;
                        action = true;
                        let client = api.client();
                        let write = client.edit_service(
                            subject.organisation_id.unwrap(),
                            subject.project_id.unwrap(),
                            subject.id,
                            version - 1,
                            canaveral_sdk::Body::raw(json!({})),
                        );
                        api.reply(
                            "editService",
                            FakeResponse::new(200, json!({ "version": version })),
                        );
                        let answer = write.clone().untyped().send().await.unwrap();
                        scope.wrote(write.path(), &answer);
                    }
                    4 => fault = Some(503),
                    5 => fault = Some(403),
                    6 => {
                        fault = None;
                        if listening {
                            scope.reported(&subject);
                        }
                    }
                    7 => {
                        let opened = !viewers[chosen].opened;
                        action = opened;
                        viewers[chosen] = Viewer {
                            opened,
                            ..Default::default()
                        };
                    }
                    8 => listening = false,
                    9 => {
                        listening = online;
                        action = true;
                        scope.reconnect();
                    }
                    10 => {
                        action = true;
                        scope = SharedReads::default();
                        for viewer in &mut viewers {
                            *viewer = Viewer {
                                opened: viewer.opened,
                                ..Default::default()
                            };
                        }
                        retained = Reader::default();
                        last_request = None;
                    }
                    _ => {}
                }
            }

            if !viewers.iter().any(|viewer| viewer.reading.is_some()) {
                pending = None;
            }
            for _ in 0..3 {
                if pending.as_ref().is_some_and(|(at, _, _)| *at <= now) {
                    let (_, reply, answer): (_, FakeReply, _) = pending.take().unwrap();
                    reply.send(answer);
                }
                if pending.is_none()
                    && queue.is_none()
                    && viewers.iter().any(|viewer| viewer.opened)
                {
                    queue = Some(api.reply_later("getService"));
                }
                for viewer in viewers.iter_mut().filter(|viewer| viewer.opened) {
                    let opening = viewer.shown.is_none() && viewer.failure.is_none();
                    let poll = !listening && last_request.is_none_or(|last| now - last >= 15);
                    if viewer.reading.is_none() && (opening || viewer.reader.is_due() || poll) {
                        viewer.reader = viewer.reader.round();
                        viewer.paced = !action && !opening && !poll;
                        let (watch, timer) = (clock.clone(), clock.clone());
                        let client = ReadClient::new(
                            api.client(),
                            scope.clone(),
                            viewer.reader.clone(),
                            move || received(&watch),
                        )
                        .reuse_unchanged(!poll, viewer.paced)
                        .pause_with(move |delay| {
                            let watch = timer.clone();
                            let deadline = received(&watch) + delay;
                            Box::pin(poll_fn(move |_| {
                                if received(&watch) >= deadline {
                                    Poll::Ready(())
                                } else {
                                    Poll::Pending
                                }
                            }))
                        });
                        viewer.reading = Some(Box::pin(async move {
                            let answer = client.get(fixture(&client, 3)).await;
                            (client, answer)
                        }));
                    }
                    let Some(reading) = viewer.reading.as_mut() else {
                        continue;
                    };
                    let output = poll_fn(|cx| Poll::Ready(reading.as_mut().poll(cx))).await;
                    if let Poll::Ready((client, answer)) = output {
                        viewer.reading = None;
                        retained = viewer.reader.clone();
                        match answer {
                            Ok(answer) if !client.outdated() => {
                                let shown = (
                                    client.asked().unwrap().order,
                                    answer.data["version"].as_u64().unwrap(),
                                );
                                if let Some(previous) = viewer.shown {
                                    assert!(
                                        shown.0 >= previous.0 && shown.1 >= previous.1,
                                        "{seed:#x} at {now}, {shown:?} after {previous:?}"
                                    );
                                }
                                viewer.shown = Some(shown);
                                viewer.failure = None;
                            }
                            Err(error) => viewer.failure = error.status(),
                            _ => {}
                        }
                    }
                }
                let asked = api
                    .requests()
                    .iter()
                    .filter(|request| request.operation == "getService")
                    .count();
                if asked > reads {
                    assert_eq!(asked, reads + 1, "{seed:#x} at {now}, duplicate reads");
                    assert!(pending.is_none(), "{seed:#x} at {now}, two in flight");
                    assert!(viewers.iter().any(|viewer| viewer.opened));
                    if viewers
                        .iter()
                        .filter(|viewer| viewer.reading.is_some())
                        .all(|viewer| viewer.paced)
                    {
                        assert!(
                            last_request.is_none_or(|last| now - last >= 2),
                            "{seed:#x} at {now}, two report reads within two seconds"
                        );
                    }
                    let answer = match fault {
                        Some(403) => FakeResponse::problem(403, "forbidden"),
                        Some(503) => FakeResponse::problem(503, "internal"),
                        _ => versioned_service(version),
                    };
                    let latency = (random >> 29) % 6;
                    pending = Some((now + latency, queue.take().unwrap(), answer));
                    last_request = Some(now);
                    reads = asked;
                }
            }
            let limit = if online { 330 } else { 350 };
            if quiet && now <= limit {
                quiet_steps.push((
                    now,
                    pending.as_ref().map(|(at, _, _)| *at),
                    viewers.each_ref().map(|viewer| {
                        (
                            viewer.shown,
                            viewer.failure,
                            viewer.reading.is_some(),
                            viewer.reader.is_due(),
                        )
                    }),
                ));
            }
            if now >= limit {
                for viewer in &viewers {
                    assert_eq!(viewer.failure, None, "{seed:#x} at {now}, stream={online}");
                    assert_eq!(
                        viewer.shown.map(|(_, version)| version),
                        Some(version),
                        "{seed:#x} at {now}, stream={online}: {quiet_steps:?}"
                    );
                }
            }
        }
        drop(retained);
    }

    #[test]
    fn sign_ins_resource_ids_and_privileged_reads_have_separate_answers() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let first = handle(&api, &scope);
            let other = handle(&api, &SharedReads::default());
            api.reply("getService", FakeResponse::problem(403, "forbidden"));
            assert_eq!(
                first.get(fixture(&first, 3)).await.unwrap_err().status(),
                Some(403)
            );
            for answer in ["other sign-in", "other service", "last exit"] {
                api.reply("getService", FakeResponse::new(200, json!(answer)));
            }
            assert_eq!(
                other.get(fixture(&other, 3)).await.unwrap().data,
                "other sign-in"
            );
            let later = handle(&api, &scope);
            assert_eq!(
                later.get(fixture(&later, 4)).await.unwrap().data,
                "other service"
            );
            assert_eq!(
                later.last_exit(fixture(&later, 3)).await.unwrap().data,
                "last exit"
            );
            assert_eq!(api.requests().len(), 4);
        });
    }

    #[test]
    fn metrics_for_new_settings_get_a_fresh_answer() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let first = handle(&api, &scope);
            let later = handle(&api, &scope);
            let ids = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
            let options = GetServiceMetricsOptions {
                step: Some(10),
                since: None,
            };
            api.reply("getServiceMetrics", FakeResponse::new(200, json!(1)));
            api.reply("getServiceMetrics", FakeResponse::new(200, json!(2)));
            assert_eq!(
                first
                    .service_metrics(ids, 1, options.clone())
                    .await
                    .unwrap()
                    .data,
                1
            );
            assert_eq!(
                later.service_metrics(ids, 2, options).await.unwrap().data,
                2
            );
            assert_eq!(api.requests().len(), 2);
        });
    }

    #[test]
    fn dropping_the_last_reader_cancels_the_call_and_releases_the_answer() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let first = handle(&api, &scope);
            let second = handle(&api, &scope);
            let reply = api.reply_later("getService");
            let mut first_read = Box::pin(first.get(fixture(&first, 3)));
            let mut second_read = Box::pin(second.get(fixture(&second, 3)));
            pending(first_read.as_mut()).await;
            pending(second_read.as_mut()).await;
            drop(first_read);
            drop(first);
            reply.send(FakeResponse::new(200, json!("first")));
            assert_eq!(second_read.await.unwrap().data, "first");
            assert_eq!(api.requests().len(), 1);
            let _never = api.reply_later("getService");
            let mut again = Box::pin(second.get(fixture(&second, 3)));
            pending(again.as_mut()).await;
            drop(again);
            drop(second);

            let reopened = handle(&api, &scope);
            api.reply("getService", FakeResponse::new(200, json!("reopened")));
            assert_eq!(
                reopened.get(fixture(&reopened, 3)).await.unwrap().data,
                "reopened"
            );
            assert_eq!(api.requests().len(), 3);
        });
    }
}
