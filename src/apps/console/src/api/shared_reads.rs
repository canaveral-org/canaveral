//! A sign-in's reads. A reader keeps its subscriptions for as long as it uses
//! them, and a request lives only while someone awaits it.

use std::{
    collections::{BTreeSet, HashMap},
    future::Future,
    ops::Deref,
    pin::Pin,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use canaveral_sdk::{
    ApiResponse, Call, CanaveralClient, Collected, Error, GetServiceMetricsOptions, ListOptions,
    Route, WatchSubject, collect_pages, types::Id,
};
use futures_util::{FutureExt as _, future::Shared};
use serde_json::Value;

use super::{
    followers::Scope,
    pacing::{REFRESH_INTERVAL, REPORT_INTERVAL},
};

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
            [
                "organisations",
                organisation,
                "projects",
                project,
                collection,
                rest @ ..,
            ] => (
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    pace: Option<Duration>,
    receipt: Arc<Mutex<Receipt>>,
}

#[derive(Default)]
struct Receipt {
    oldest: Option<Asked>,
    /// When the first list that was passed over may be asked for.
    turn: Option<Instant>,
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
            pace: None,
            receipt: Arc::default(),
        }
    }

    pub(super) fn after(mut self, mark: u64) -> Self {
        self.after = mark;
        self
    }

    /// A list that was not reported keeps its answer, and the ones that were
    /// are asked for no more often than `pace`.
    pub(super) fn reuse_unchanged(mut self, unchanged: bool, pace: Option<Duration>) -> Self {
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

    pub(super) fn turn(&self) -> Option<Instant> {
        self.receipt.lock().expect("lock the read receipt").turn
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

    /// The scope whose changes the cursor of this list continues, when it has one. The calls of the
    /// SDK say which list it is, so that no operation is named by hand.
    fn watched_by<R>(&self, list: &Call<R>) -> Option<Scope> {
        let is = |route: &Route| route.operation_id == list.route().operation_id;
        let page = ListOptions::default;
        if is(self.client.list_nodes(page()).route())
            || is(self.client.list_organisations(page()).route())
        {
            return Some(Scope::Installation);
        }
        // An organisation is named just before the last part: its projects.
        let organisation = list.path().rsplit('/').nth(1)?.parse().ok()?;
        is(self.client.list_projects(organisation, page()).route())
            .then_some(Scope::Organisation(organisation))
    }

    /// Shares a whole list using the SDK's default page size and cursor handling.
    pub(in crate::api) async fn list<R: 'static>(
        &self,
        page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
    ) -> Answer<Collected> {
        let first = page(&self.client, ListOptions::default());
        assert_eq!(first.route().method, "GET");
        let scope = self.watched_by(&first);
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
                    && now.saturating_duration_since(saved.asked.clock) < REFRESH_INTERVAL));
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
    if let Some((pace, started)) = client.pace.zip(entry.started) {
        let left = |pace| (started.clock + pace).saturating_duration_since(now);
        // One list that was read a moment ago does not hold up the others of
        // a slow round. It stays due for the next one.
        let earlier = entry.good.as_ref().filter(|saved| {
            !left(pace).is_zero()
                && pace > REPORT_INTERVAL
                && entry.failure.is_none()
                && !below_known_version(key, &saved.value, versions)
        });
        if let Some(saved) = earlier {
            let turn = started.clock + pace;
            let mut receipt = client.receipt.lock().expect("lock the read receipt");
            receipt.turn = Some(receipt.turn.map_or(turn, |first| first.min(turn)));
            using.seen = saved.asked.order;
            return Attempt::Ready((Ok(saved.value.clone()), false), saved.asked);
        }
        let left = left(REPORT_INTERVAL);
        if !left.is_zero() {
            return Attempt::Wait(left);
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
    use std::{future::poll_fn, sync::atomic::Ordering::Relaxed, task::Poll};

    use canaveral_sdk::{
        Uuid,
        testing::{FakeApi, FakeReply, FakeResponse},
    };
    use serde_json::json;

    use super::*;
    use crate::api::{
        followers::{Reason, Status},
        pacing::{Begin, Next, Pacing, Shows, Started, Timer},
    };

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
        "plugins",
        "priority",
        "priority-levels",
        "role-changes",
        "setting-changes",
        "settings",
        "stack-releases",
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
    fn a_refusal_removes_the_answer_from_before_it() {
        run(async {
            let api = FakeApi::new();
            let scope = SharedReads::default();
            let first = handle(&api, &scope);
            api.reply("getService", FakeResponse::new(200, json!("before")));
            first.get(fixture(&first, 3)).await.unwrap();
            let again = handle(&api, &scope).after(mark());
            api.reply("getService", FakeResponse::problem(403, "forbidden"));
            let refused = again.get(fixture(&again, 3)).await.unwrap_err();
            assert_eq!(refused.status(), Some(403));

            let later = handle(&api, &scope);
            api.reply("getService", FakeResponse::problem(403, "forbidden"));
            assert!(later.get(fixture(&later, 3)).await.is_err());
            assert_eq!(api.requests().len(), 3);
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
        run(async {
            for round in 0..48 {
                let seed = SEED.rotate_left(round);
                for online in [false, true] {
                    eprintln!("shared read seed: {seed:#x}, stream={online}");
                    generated_reads(seed, online).await;
                }
            }
        });
    }

    type Reading = Pin<Box<dyn Future<Output = (ReadClient, Answer<ApiResponse>)>>>;

    /// A screen without a window. When it reads, and what an answer does, is
    /// up to the same [`Pacing`] that a screen of the Console follows.
    struct Viewer {
        reader: Reader,
        pacing: Pacing,
        visible: bool,
        /// Heard while nobody looked.
        unheard: Option<Reason>,
        shown: Option<(u64, u64)>,
        failure: Option<u16>,
        timer: Option<(Instant, Timer)>,
        reading: Option<(Started, Reading)>,
        /// The server asked to be left alone until then.
        spare: Option<Instant>,
    }

    impl Viewer {
        fn new(scene: &Scene) -> Self {
            let mut viewer = Self {
                reader: Reader::default(),
                pacing: Pacing::new(true),
                visible: false,
                unheard: None,
                shown: None,
                failure: None,
                timer: None,
                reading: None,
                spare: None,
            };
            viewer.sign_in(scene);
            viewer
        }

        fn sign_in(&mut self, scene: &Scene) {
            self.reader = Reader::default();
            self.pacing.restart();
            (self.shown, self.failure, self.spare) = (None, None, None);
            (self.timer, self.reading) = (None, None);
            let next = self.pacing.changed(true, scene.now());
            self.follow(next, scene);
        }

        fn watch(&mut self, reason: Option<Reason>, scene: &Scene) {
            let status = Status {
                visible: self.visible,
                live: self.visible && scene.listening,
                surface_live: self.visible && scene.listening,
                overview_only: false,
            };
            let reason = match self.visible {
                true => reason.or(self.unheard.take()),
                false => {
                    self.unheard = reason.or(self.unheard);
                    None
                }
            };
            let reads = (self.reader.is_due(), self.reading.is_some());
            let next = self.pacing.watched(status, reason, reads, scene.now());
            if self.pacing.hidden() {
                self.reading = None;
            }
            self.follow(next, scene);
        }

        fn show(&mut self, visible: bool, scene: &Scene) {
            let failed = self.failure.is_some();
            self.visible = visible;
            self.watch(None, scene);
            if visible && failed && self.spare.is_none_or(|until| until <= scene.now()) {
                assert!(
                    self.reading.is_some(),
                    "{scene:?}, a failed screen that opens again reads"
                );
            }
        }

        fn change(&mut self, scene: &Scene) {
            self.mark_due();
            let next = self.pacing.changed(true, scene.now());
            self.follow(next, scene);
        }

        fn try_again(&mut self, scene: &Scene) {
            self.mark_due();
            self.spare = None;
            let next = self.pacing.try_again();
            self.follow(next, scene);
        }

        /// Due because of a change, and not because another reader failed.
        fn marked_due(&self) -> bool {
            self.reader.resources.lock().unwrap().values().any(|using| {
                let entry = using.slot.lock().unwrap();
                entry.due > entry.answered || using.seen < entry.due
            })
        }

        fn mark_due(&mut self) {
            let mark = mark();
            self.pacing.mark_due(mark);
            self.reader.invalidate(mark);
        }

        fn follow(&mut self, next: Next, scene: &Scene) {
            let round = match next {
                Next::Stay => return,
                Next::Rest => return self.timer = None,
                Next::Wait(delay, timer) => {
                    return self.timer = Some((scene.now() + delay, timer));
                }
                Next::Read(round) => round,
            };
            let begin = self
                .pacing
                .begin(round, self.reading.is_some(), scene.now());
            let Begin::Now(started) = begin else {
                return;
            };
            assert!(
                self.spare.is_none_or(|until| until <= scene.now()),
                "{scene:?}, the server asked to wait"
            );
            self.timer = None;
            self.reader = self.reader.round();
            let (watch, timer) = (scene.clock.clone(), scene.clock.clone());
            let origin = scene.origin;
            let read = move |clock: &AtomicU64| origin + Duration::from_secs(clock.load(Relaxed));
            let client = ReadClient::new(
                scene.api.client(),
                scene.scope.clone(),
                self.reader.clone(),
                move || read(&watch),
            )
            .after(started.after)
            .reuse_unchanged(started.reported, started.pace)
            .pause_with(move |delay| {
                let watch = timer.clone();
                let deadline = read(&watch) + delay;
                Box::pin(poll_fn(move |_| match read(&watch) >= deadline {
                    true => Poll::Ready(()),
                    false => Poll::Pending,
                }))
            });
            self.reading = Some((
                started,
                Box::pin(async move {
                    let answer = client.get(fixture(&client, 3)).await;
                    (client, answer)
                }),
            ));
        }

        async fn turn(&mut self, scene: &mut Scene) {
            let now = scene.now();
            if let Some((_, timer)) = self.timer.take_if(|(at, _)| *at <= now) {
                let next = self.pacing.rang(timer, now);
                self.follow(next, scene);
            }
            let Some((started, reading)) = self.reading.as_mut() else {
                return;
            };
            let started = *started;
            let output = poll_fn(|cx| Poll::Ready(reading.as_mut().poll(cx))).await;
            let Poll::Ready((client, answer)) = output else {
                return;
            };
            self.reading = None;
            self.reader.finish();
            self.pacing.passed_over(client.turn());
            if client.outdated() {
                let next = self.pacing.outdated(now);
                return self.follow(next, scene);
            }
            let asked = client.asked().unwrap_or(started.asked);
            self.spare = None;
            self.failure = answer.as_ref().err().and_then(Error::status);
            match Shows::of(&answer) {
                Shows::Answer => {
                    let version = answer.as_ref().unwrap().data["version"].as_u64();
                    let shown = (asked.order, version.unwrap());
                    if let Some(before) = self.shown {
                        assert!(
                            shown.0 >= before.0 && shown.1 >= before.1,
                            "{scene:?}, {shown:?} after {before:?}"
                        );
                    }
                    assert!(
                        asked.order >= scene.refused,
                        "{scene:?}, an answer from before a refusal"
                    );
                    self.shown = Some(shown);
                }
                Shows::Previous => {
                    let wait = answer.as_ref().unwrap_err().retry_after();
                    self.spare = wait.map(|wait| now + wait);
                }
                Shows::Nothing => {
                    scene.refused = scene.refused.max(asked.order);
                    self.shown = None;
                }
            }
            let due = self.reader.is_due();
            let next = self
                .pacing
                .finished(started, asked, &answer, false, due, now);
            self.follow(next, scene);
        }
    }

    struct Scene {
        seed: u64,
        api: FakeApi,
        origin: Instant,
        clock: Arc<AtomicU64>,
        scope: SharedReads,
        listening: bool,
        /// The latest request that was refused.
        refused: u64,
    }

    impl Scene {
        fn now(&self) -> Instant {
            self.origin + Duration::from_secs(self.clock.load(Relaxed))
        }

        /// Whether a request is out.
        fn asks(&self) -> bool {
            let pool = self.scope.resources.lock().unwrap();
            pool.values().filter_map(Weak::upgrade).any(|slot| {
                let entry = slot.lock().unwrap();
                let flight = entry.flight.as_ref();
                flight.is_some_and(|(_, flight)| flight.strong_count() > 0)
            })
        }
    }

    impl std::fmt::Debug for Scene {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            let at = self.clock.load(Relaxed);
            write!(f, "{:#x} at {at}, stream={}", self.seed, self.listening)
        }
    }

    fn versioned_service(version: u64) -> FakeResponse {
        FakeResponse::new(200, json!({ "id": Uuid::from_u128(3), "version": version }))
    }

    async fn generated_reads(seed: u64, online: bool) {
        const QUIET: u64 = 320;
        let mut scene = Scene {
            seed,
            api: FakeApi::new(),
            origin: Instant::now(),
            clock: Arc::default(),
            scope: SharedReads::default(),
            listening: online,
            refused: 0,
        };
        let mut viewers: [Viewer; 3] = std::array::from_fn(|_| Viewer::new(&scene));
        for viewer in &mut viewers {
            viewer.show(true, &scene);
        }
        let mut queue = None;
        let mut pending: Option<(u64, FakeReply, FakeResponse)> = None;
        let mut last_request = None;
        let mut reads = 0;
        let mut version = 1;
        let mut fault = None;
        let mut random = seed;
        let subject = WatchSubject {
            kind: "service".into(),
            id: Uuid::from_u128(3),
            organisation_id: Some(Uuid::from_u128(1)),
            project_id: Some(Uuid::from_u128(2)),
        };
        // Our own wait after a failure is at most a minute, and a report ends
        // it. The server asks for seven seconds.
        let settled = QUIET + if online { 7 + 12 } else { 60 + 12 };

        for now in 0..=settled + 30 {
            tokio::task::yield_now().await;
            scene.clock.store(now, Relaxed);
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let chosen = (random % 3) as usize;
            let mut heard = None;
            if now == QUIET {
                version += 1;
                fault = None;
                for viewer in viewers.iter_mut().filter(|viewer| !viewer.visible) {
                    viewer.show(true, &scene);
                }
                if online {
                    heard = Some(match scene.listening {
                        true => Reason::Report,
                        false => Reason::Relist,
                    });
                } else {
                    // Only a person asks again after a refusal.
                    for viewer in viewers.iter_mut().filter(|it| it.failure == Some(403)) {
                        viewer.try_again(&scene);
                    }
                }
            } else if (QUIET - 40..QUIET).contains(&now) {
                // Several failures in a row make our own wait longer.
                fault = Some(503);
            } else if now < QUIET {
                match (random >> 18) % 13 {
                    0..=2 => {
                        version += 1;
                        heard = scene.listening.then_some(Reason::Report);
                    }
                    3 => {
                        version += 1;
                        let client = scene.api.client();
                        let write = client.edit_service(
                            subject.organisation_id.unwrap(),
                            subject.project_id.unwrap(),
                            subject.id,
                            version - 1,
                            canaveral_sdk::Body::raw(json!({})),
                        );
                        scene.api.reply(
                            "editService",
                            FakeResponse::new(200, json!({ "version": version })),
                        );
                        let answer = write.clone().untyped().send().await.unwrap();
                        scene.scope.wrote(write.path(), &answer);
                        viewers[chosen].change(&scene);
                        heard = scene.listening.then_some(Reason::Report);
                    }
                    4 => fault = Some(503),
                    5 => fault = Some(403),
                    6 => {
                        fault = None;
                        heard = scene.listening.then_some(Reason::Report);
                    }
                    7 | 8 => {
                        let visible = !viewers[chosen].visible;
                        viewers[chosen].show(visible, &scene);
                    }
                    9 => {
                        viewers[chosen] = Viewer::new(&scene);
                        viewers[chosen].show(true, &scene);
                    }
                    10 if scene.listening => {
                        scene.listening = false;
                        for viewer in &mut viewers {
                            viewer.watch(None, &scene);
                        }
                    }
                    10 => heard = online.then_some(Reason::Relist),
                    11 if viewers[chosen].visible => viewers[chosen].try_again(&scene),
                    12 => {
                        scene.scope = SharedReads::default();
                        scene.refused = 0;
                        for viewer in &mut viewers {
                            viewer.sign_in(&scene);
                        }
                        last_request = None;
                    }
                    _ => {}
                }
            }
            if let Some(reason) = heard {
                match reason {
                    Reason::Report => scene.scope.reported(&subject),
                    Reason::Relist => {
                        scene.listening = true;
                        scene.scope.relist(Scope::Installation);
                        scene.scope.reported(&subject);
                    }
                }
                for viewer in &mut viewers {
                    viewer.watch(Some(reason), &scene);
                }
            }

            for _ in 0..4 {
                if !scene.asks() {
                    // Nobody waits for that answer any more.
                    pending = None;
                }
                if pending.as_ref().is_some_and(|(at, _, _)| *at <= now) {
                    let (_, reply, answer) = pending.take().unwrap();
                    reply.send(answer);
                }
                if queue.is_none() {
                    queue = Some(scene.api.reply_later("getService"));
                }
                for viewer in &mut viewers {
                    viewer.turn(&mut scene).await;
                }
                let requests = scene.api.requests();
                let asked = requests
                    .iter()
                    .filter(|request| request.operation == "getService")
                    .count();
                if asked == reads {
                    continue;
                }
                assert_eq!(asked, reads + 1, "{scene:?}, duplicate reads");
                assert!(pending.is_none(), "{scene:?}, two in flight");
                let mut asking = viewers.iter().filter(|viewer| viewer.reading.is_some());
                assert!(
                    asking.clone().any(|viewer| viewer.visible),
                    "{scene:?}, a read that nobody looks at"
                );
                if asking.all(|viewer| viewer.reading.as_ref().unwrap().0.pace.is_some()) {
                    assert!(
                        last_request.is_none_or(|last| now - last >= 2),
                        "{scene:?}, two report reads within two seconds"
                    );
                }
                let answer = match fault {
                    Some(403) => FakeResponse::problem(403, "forbidden"),
                    Some(503) if random & 8 == 0 => {
                        FakeResponse::problem(503, "internal").header("Retry-After", "7")
                    }
                    Some(503) => FakeResponse::problem(503, "internal"),
                    _ => versioned_service(version),
                };
                let latency = (random >> 29) % 6;
                pending = Some((now + latency, queue.take().unwrap(), answer));
                last_request = Some(now);
                reads = asked;
            }
            for viewer in viewers.iter().filter(|viewer| viewer.visible) {
                // A refusal stays until a report, or until a person asks again
                // on this very screen.
                let refused = viewer.failure == Some(403) && heard.is_none();
                assert!(
                    refused
                        || !viewer.marked_due()
                        || viewer.reading.is_some()
                        || viewer.timer.is_some(),
                    "{scene:?}, due and no read follows"
                );
                if now >= settled {
                    assert_eq!(viewer.failure, None, "{scene:?}");
                    let shown = viewer.shown.map(|(_, version)| version);
                    assert_eq!(shown, Some(version), "{scene:?}");
                }
            }
        }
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
