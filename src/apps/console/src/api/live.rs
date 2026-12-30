//! Data that a screen reads from the API, as a GPUI entity.
//!
//! A [`Live`] refreshes while its screen retains it and the session is valid.
//! A change can require a newer request than the one already in flight.

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    future::Future,
    pin::Pin,
    rc::Rc,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use canaveral_sdk::{
    collect_pages,
    types::{
        ControlSetReport, DatabaseResource, DatabaseStatusPhase, EphemeralPlacement,
        EphemeralPolicy, EphemeralQueue, EphemeralRequest, GrantCandidate, HostnameStatus, Id,
        IngressStatus, Installation, InstallationDiagnostics, JoinMaterial, JoinToken, Node,
        NodeDefaults, NodeUsage, Organisation, OrganisationListItem, OrganisationMember,
        PermanentReplicaState, PermanentState, PlacementExplanation, Project, ProjectKey,
        ProjectMember, ProjectRoleChange, RemotePlacementStep, RouteResource, SecretResource,
        ServiceMetrics, ServiceResource, SetupAudit, ShownApps, VmResource, VolumeResource,
    },
    Call, CanaveralClient, Error, ErrorCode, ExplainPlacementBucket, ExplainPlacementOptions,
    GetServiceMetricsOptions, GetServiceOptions, GetServiceOutput, InvalidResponseError,
    ListGrantCandidatesOptions, ListOptions,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EntityId, Global, Subscription, Task, WeakEntity,
};
use serde_json::Value;

use super::{
    displayed, expired,
    followers::{self, Filter, Scope},
    shared_reads::{self, Asked, ReadClient, Reader, SharedReads},
    Revision, Session,
};
use crate::{
    bridge,
    model::{
        databases::{ServiceName, UsedVolume},
        errors::{self, Wording},
        forms::{Bucket, PlacementQuery},
        ingress,
        live::LiveState,
        services,
        session::Session as SessionState,
        text::routes as route_words,
        usage::{self, Usage},
        volumes as volume_model,
    },
};

#[path = "../project_canvas/api/read.rs"]
mod project_canvas;

pub(super) use project_canvas::read_places;
pub use project_canvas::{project_places, project_things, reload_things, ProjectThings};

#[path = "../cluster/api/settings.rs"]
mod settings;

pub use settings::{change_setting, setting_changes, settings};

pub(super) type Answer<T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send>>;
pub(super) type Read<T> = Arc<dyn Fn(&CanaveralClient) -> Answer<T> + Send + Sync>;
type SharedRead<T> = Arc<dyn Fn(&ReadClient) -> Answer<T> + Send + Sync>;

/// Wait between successful reads, or before the first retry.
pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(15);
const SAFETY_INTERVAL: Duration = Duration::from_secs(60);
const ENTRY_FRESHNESS: Duration = Duration::from_secs(5);
const SUMMARY_INTERVAL: Duration = Duration::from_secs(30);
const WATCH_INTERVAL: Duration = Duration::from_secs(2);
const SERVICE_CONTEXT_INTERVAL: Duration = Duration::from_secs(5);
const UNSETTLED_INTERVAL: Duration = Duration::from_secs(5);

/// Reconnect after transient errors, doubling the delay up to one minute.
/// The SDK parses and bounds the server's Retry-After header.
#[derive(Default)]
pub(super) struct Refresh {
    failures: u32,
    server_wait: bool,
}

impl Refresh {
    pub(super) fn next<T>(&mut self, answer: &Result<T, Error>) -> Option<Duration> {
        self.server_wait = false;
        match answer {
            Ok(_) => {
                self.failures = 0;
                Some(REFRESH_INTERVAL)
            }
            Err(error) if !expired(error) && error.is_transient() => {
                let backoff = REFRESH_INTERVAL * (1 << self.failures);
                self.failures = (self.failures + 1).min(2);
                let retry_after = error.retry_after();
                self.server_wait = retry_after.is_some_and(|delay| !delay.is_zero());
                Some(backoff.max(retry_after.unwrap_or_default()))
            }
            Err(_) => {
                self.failures = 0;
                None
            }
        }
    }

    pub(super) fn can_reload(&self) -> bool {
        !self.server_wait
    }

    fn backing_off(&self) -> bool {
        self.failures != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_backoff_caps_resets_and_stops_for_permanent_failures() {
        let mut refresh = Refresh::default();
        let unavailable = Err::<(), _>(invalid(503));
        for seconds in [15, 30, 60, 60] {
            assert_eq!(
                refresh.next(&unavailable),
                Some(Duration::from_secs(seconds))
            );
        }
        assert_eq!(refresh.next(&Ok(())), Some(REFRESH_INTERVAL));
        assert_eq!(refresh.next(&unavailable), Some(REFRESH_INTERVAL));
        assert_eq!(refresh.next(&Err::<(), _>(invalid(401))), None);
        assert_eq!(refresh.next(&Err::<(), _>(invalid(403))), None);
    }

    #[test]
    fn a_service_is_stopped_once_no_copy_runs() {
        let mut service = serde_json::json!({
            "id": "2c000000-0000-4000-8000-000000000001",
            "spec": { "name": "api", "workload": { "config": { "stopped": true } } },
        });
        let stopped = |service: &Value| ServiceName::decode(service.clone()).unwrap().stopped;
        assert!(!stopped(&service));
        service["conditions"] = serde_json::json!([{ "type": "stopped" }]);
        assert!(stopped(&service));
        service["spec"]["workload"]["config"]["stopped"] = false.into();
        assert!(!stopped(&service));
    }
}

/// Whether a screen drew the data since its last answer. See
/// [`Live::while_seen`].
#[derive(Default)]
struct Sight {
    seen: bool,
    /// The next read is held back until a screen draws the data.
    held: bool,
}

/// The last answer for this read, including an answer with nothing in it.
/// Kept data is for display only. Writes still need a current answer and
/// its revision.
pub struct LastRead<'a, T> {
    pub value: &'a T,
    pub at: SystemTime,
    pub failed: Option<&'a Wording>,
}

struct Received {
    at: SystemTime,
    sign_in: (Id, u64),
    permissions: u64,
}

/// Periodic picture reads share two turns per refresh interval. A report, a
/// retry, or a stale picture entering the viewport can read sooner.
#[derive(Default)]
pub(super) struct PicturePolls {
    next: Option<Instant>,
    waiting: VecDeque<EntityId>,
}

impl PicturePolls {
    fn wait(&mut self, owner: EntityId, now: Instant, interval: Duration) -> Option<Duration> {
        if !self.waiting.contains(&owner) {
            self.waiting.push_back(owner);
        }
        let next = self.next.unwrap_or(now).max(now);
        if self.waiting.front() == Some(&owner) && next == now {
            self.waiting.pop_front();
            self.next = Some(now + interval / 2);
            None
        } else {
            Some(
                next.saturating_duration_since(now)
                    .max(Duration::from_secs(1)),
            )
        }
    }

    fn leave(&mut self, owner: EntityId) {
        self.waiting.retain(|waiting| *waiting != owner);
    }
}

/// One piece of data that a screen shows, and where its read stands.
pub struct Live<T> {
    owner: EntityId,
    session: Entity<Session>,
    read: SharedRead<T>,
    shared: Option<SharedReads>,
    reader: Reader,
    is_empty: fn(&T) -> bool,
    /// The words for a failed read.
    describe: fn(&Error) -> Wording,
    state: LiveState<T>,
    received: Option<Received>,
    kept: Option<T>,
    connection_failure: Option<Wording>,
    name_of: Option<fn(&T) -> String>,
    name: Option<String>,
    /// The HTTP status of the last failed read, when known.
    failed_status: Option<u16>,
    /// The sign-in that the state belongs to. See [`Session::epoch`].
    epoch: Option<u64>,
    reading: Option<Task<()>>,
    timer: Option<Task<()>>,
    started: Option<Asked>,
    after: u64,
    watch_interval: Duration,
    /// The last successful answer, while waiting for the safety poll.
    answered: Option<Instant>,
    watch: Option<followers::Status>,
    dirty: bool,
    urgent: bool,
    _visibility: Subscription,
    refresh: Refresh,
    /// Every installation of this version has it, so "not found" means that
    /// the installation is older.
    always_there: bool,
    /// Set when another version of the installation could be why the last read
    /// failed: [`Session::changes`] at that time.
    suspected: Option<u64>,
    /// The wait after a read that succeeded.
    every: Duration,
    unsettled: Option<fn(&T) -> bool>,
    keep_lists: bool,
    watch_totals: bool,
    directory: bool,
    picture_polls: Option<Rc<RefCell<PicturePolls>>>,
    once: bool,
    sight: Option<Sight>,
    _session: Subscription,
}

impl<T: Send + 'static> Live<T> {
    /// Reads with `read` whenever someone signs in. `is_empty` says when an
    /// answer has nothing to show.
    pub(super) fn new(read: Read<T>, is_empty: fn(&T) -> bool, cx: &mut Context<Self>) -> Self {
        Self::start(Arc::new(move |client| read(client)), is_empty, false, cx)
    }

    pub(super) fn shared(
        read: SharedRead<T>,
        is_empty: fn(&T) -> bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::start(read, is_empty, true, cx)
    }

    fn start(
        read: SharedRead<T>,
        is_empty: fn(&T) -> bool,
        sharing: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = Session::global(cx);
        let shared = sharing.then(|| session.read(cx).shared_reads.clone());
        let observing = cx.observe(&session, |this, _, cx| this.session_changed(cx));
        let reader = cx.weak_entity();
        let owner = reader.entity_id();
        followers::register(
            owner,
            Rc::new(move |status, refresh, cx| {
                let _ = reader.update(cx, |this, cx| this.watched(status, refresh, cx));
            }),
            cx,
        );
        let mut this = Self {
            owner,
            session,
            read,
            shared,
            reader: Reader::default(),
            is_empty,
            describe: errors::describe,
            state: LiveState::SignedOut,
            received: None,
            kept: None,
            connection_failure: None,
            name_of: None,
            name: None,
            failed_status: None,
            epoch: None,
            reading: None,
            timer: None,
            started: None,
            after: 0,
            watch_interval: WATCH_INTERVAL,
            answered: None,
            watch: None,
            dirty: false,
            urgent: false,
            _visibility: cx.on_release(move |live: &mut Self, cx| {
                live.leave_picture_polls();
                followers::release(owner, cx);
            }),
            refresh: Refresh::default(),
            always_there: false,
            suspected: None,
            every: REFRESH_INTERVAL,
            unsettled: None,
            keep_lists: false,
            watch_totals: false,
            directory: false,
            picture_polls: None,
            once: false,
            sight: None,
            _session: observing,
        };
        this.session_changed(cx);
        this
    }

    /// One call, whose answer is the data.
    fn call<R: Send + 'static>(
        call: impl Fn(&CanaveralClient) -> Call<R> + Send + Sync + 'static,
        decode: fn(Value) -> Option<T>,
        is_empty: fn(&T) -> bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let read: Read<T> = Arc::new(move |client| {
            let call = call(client);
            Box::pin(async move {
                let response = call.await?;
                let status = response.status;
                decode(response.data).ok_or_else(|| invalid(status))
            })
        });
        Self::new(read, is_empty, cx)
    }

    fn resource<R: Send + 'static>(
        call: impl Fn(&CanaveralClient) -> Call<R> + Send + Sync + 'static,
        decode: fn(Value) -> Option<T>,
        cx: &mut Context<Self>,
    ) -> Self {
        let read: SharedRead<T> = Arc::new(move |client| {
            let call = call(client);
            let client = client.clone();
            Box::pin(async move {
                let response = client.get(call).await?;
                decode(response.data).ok_or_else(|| invalid(response.status))
            })
        });
        Self::shared(read, |_| false, cx)
    }

    /// Words a failed read with `describe`, where a refusal has more to say
    /// here than on every screen.
    fn described(mut self, describe: fn(&Error) -> Wording) -> Self {
        self.describe = describe;
        self
    }

    pub(super) fn always_there(mut self) -> Self {
        self.always_there = true;
        self
    }

    pub(super) fn watching(self, filter: followers::Filter, cx: &mut Context<Self>) -> Self {
        followers::watch(self.owner, filter, cx);
        self
    }

    pub(super) fn watch_interval(mut self, interval: Duration) -> Self {
        self.watch_interval = interval;
        self
    }

    fn watched(
        &mut self,
        status: followers::Status,
        reason: Option<followers::Reason>,
        cx: &mut Context<Self>,
    ) {
        if self.watch.is_none() && !status.visible {
            return;
        }
        let previous = self.watch.replace(status);
        let changed = previous != Some(status);
        let now = cx.background_executor().now();
        if let Some(reason) = reason {
            self.dirty = true;
            self.urgent |= matches!(reason, followers::Reason::Relist);
            self.refresh = Refresh::default();
        }
        if !status.visible {
            self.leave_picture_polls();
            let can_reload = self.refresh.can_reload();
            if can_reload {
                self.timer = None;
            }
            self.dirty |= self.reading.take().is_some();
            if self.keep_lists {
                self.reader.keep_lists();
            }
            if let Some(sight) = &mut self.sight {
                sight.seen = false;
                sight.held = false;
            }
            return;
        }
        if self.reading.is_some() {
            return;
        }
        let age = self.answered.map(|at| now.saturating_duration_since(at));
        let interval = self.cadence();
        let failed = matches!(self.state, LiveState::Failed(_));
        let reopened = previous.map_or(age.is_some(), |watch| !watch.visible);
        if reopened && failed {
            self.refresh = Refresh::default();
            self.read(true, cx);
            return;
        }
        if !self.refresh.can_reload() {
            return;
        }
        if reopened && self.due_after_absence(age, interval) {
            if let Some(sight) = &mut self.sight {
                if !sight.seen {
                    sight.held = true;
                    return;
                }
            }
            self.refresh(cx);
        } else if self.dirty {
            self.after_event(cx);
        } else if changed && self.polls() {
            if let Some(age) = age {
                self.wait(interval.saturating_sub(age), true, cx);
            }
        } else if changed && !self.refresh.backing_off() {
            self.timer = None;
        }
    }

    fn cadence(&self) -> Duration {
        let overview = self.watch.is_some_and(|watch| watch.overview_only);
        if self
            .unsettled
            .is_some_and(|pending| self.state.loaded().is_some_and(pending))
        {
            UNSETTLED_INTERVAL
        } else if self
            .watch
            .is_some_and(|watch| watch.live || overview && watch.surface_live && !self.watch_totals)
            && self.every == REFRESH_INTERVAL
        {
            SAFETY_INTERVAL
        } else if overview && self.every == REFRESH_INTERVAL {
            SUMMARY_INTERVAL
        } else {
            self.every
        }
    }

    fn due_after_absence(&self, age: Option<Duration>, interval: Duration) -> bool {
        let interval = self.entry_interval(interval);
        self.dirty
            || self.reader.is_due()
            || !self.once && age.map_or_else(|| self.refresh.backing_off(), |age| age >= interval)
    }

    fn entry_interval(&self, interval: Duration) -> Duration {
        if self.shared.is_some() && self.watch.is_none_or(|watch| !watch.live) {
            interval.min(ENTRY_FRESHNESS)
        } else {
            interval
        }
    }

    fn polls(&self) -> bool {
        !self.once && (!self.directory || self.watch.is_some_and(|watch| watch.live))
    }

    fn after_event(&mut self, cx: &mut Context<Self>) {
        if self.reading.is_some() {
            return;
        }
        if let Some(sight) = &mut self.sight {
            if !sight.seen {
                sight.held = true;
                return;
            }
        }
        let now = cx.background_executor().now();
        let until = self
            .started
            .filter(|_| !self.urgent)
            .map_or(now, |at| at.clock + self.watch_interval);
        if now >= until {
            self.read_with(false, true, cx);
        } else {
            self.wait(until - now, false, cx);
        }
    }

    fn wait(&mut self, delay: Duration, periodic: bool, cx: &mut Context<Self>) {
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.timer = None;
                if !this.watch.is_some_and(|watch| watch.visible) {
                    if !this.refresh.can_reload() {
                        this.refresh.server_wait = false;
                    }
                    this.dirty |= this.refresh.backing_off();
                } else if this.dirty && this.refresh.can_reload() {
                    this.after_event(cx);
                } else if let Some(wait) = periodic.then(|| this.wait_for_picture(cx)).flatten() {
                    this.wait(wait, true, cx);
                } else {
                    match &mut this.sight {
                        Some(sight) if !sight.seen => sight.held = true,
                        _ => this.read(false, cx),
                    }
                }
            });
        }));
    }

    /// Reads this often, where that brings something new.
    fn every(mut self, every: Duration) -> Self {
        self.every = every;
        self
    }

    /// Polls sooner while the API says a change is still under way.
    pub(super) fn while_unsettled(mut self, unsettled: fn(&T) -> bool) -> Self {
        self.unsettled = Some(unsettled);
        self
    }

    /// Lets another screen use recent list answers after leaving the overview.
    pub(super) fn keep_lists(mut self) -> Self {
        self.keep_lists = true;
        self
    }

    pub(crate) fn release_reads(&mut self) {
        self.reader = Reader::default();
    }

    pub(super) fn watch_totals(mut self) -> Self {
        self.watch_totals = true;
        self
    }

    pub(super) fn share_picture_polls(&mut self, polls: Rc<RefCell<PicturePolls>>) {
        self.picture_polls = Some(polls);
    }

    fn wait_for_picture(&self, cx: &App) -> Option<Duration> {
        self.picture_polls.as_ref()?.borrow_mut().wait(
            self.owner,
            cx.background_executor().now(),
            self.cadence(),
        )
    }

    fn leave_picture_polls(&self) {
        if let Some(polls) = &self.picture_polls {
            polls.borrow_mut().leave(self.owner);
        }
    }

    /// Refreshes only while a screen draws the data, for a read that costs many
    /// requests. That screen calls [`Live::seen`] each time it is drawn. An
    /// answer that nobody saw is the last one until then.
    pub(super) fn while_seen(mut self) -> Self {
        self.sight = Some(Sight::default());
        self
    }

    /// Marks the data visible and resumes any read held until the screen opens.
    pub fn seen(&mut self, cx: &mut Context<Self>) {
        self.displayed();
        if let Some(sight) = &mut self.sight {
            sight.seen = true;
            if std::mem::take(&mut sight.held) {
                if self.dirty {
                    self.after_event(cx);
                } else {
                    self.read(false, cx);
                }
            }
        }
    }

    pub fn state(&self) -> &LiveState<T> {
        self.displayed();
        &self.state
    }

    /// What was last read for this entity, even during a transient failure.
    /// Use the value only for display. A write still needs a current revision.
    pub fn last_read(&self) -> Option<LastRead<'_, T>> {
        self.displayed();
        let received = self.received.as_ref()?;
        let value = self.state.loaded().or(self.kept.as_ref())?;
        let failed = match &self.state {
            LiveState::Failed(wording) => Some(wording),
            _ => self.connection_failure.as_ref(),
        };
        Some(LastRead {
            value,
            at: received.at,
            failed,
        })
    }

    pub(crate) fn is_reading(&self) -> bool {
        self.reading.is_some() || self.state.is_loading()
    }

    /// Whether what is shown was asked for after the last [`Live::reload`].
    pub(crate) fn answers_last_request(&self) -> bool {
        self.after == 0
    }

    pub(crate) fn stale_without_watch(&self, age: Duration, cx: &App) -> bool {
        self.watch.is_none_or(|watch| !watch.live)
            && !self.is_reading()
            && self.answered.is_some_and(|at| {
                cx.background_executor().now().saturating_duration_since(at) >= age
            })
    }

    pub(crate) fn refresh_search(
        &mut self,
        age: Duration,
        reopening: bool,
        cx: &mut Context<Self>,
    ) {
        if reopening && matches!(self.state, LiveState::Failed(_)) {
            self.refresh = Refresh::default();
            self.read(true, cx);
        } else if (self.stale_without_watch(age, cx) || reopening && self.reader.is_due())
            && self.refresh.can_reload()
        {
            self.read(!reopening, cx);
        }
    }

    fn keep_answer(&mut self, next: LiveState<T>) {
        if let LiveState::Loaded(value) = std::mem::replace(&mut self.state, next) {
            self.kept = self.received.is_some().then_some(value);
        }
    }

    fn forget_answer(&mut self) {
        self.received = None;
        self.kept = None;
        self.connection_failure = None;
    }

    fn record_answer(&mut self, answer: Result<T, Error>, received: Option<Received>) {
        self.connection_failure = None;
        match answer {
            Ok(value) => {
                self.received = received;
                self.kept = None;
                self.name = self.name_of.map(|name| name(&value));
                self.state = if (self.is_empty)(&value) {
                    self.kept = self.received.is_some().then_some(value);
                    LiveState::Empty
                } else {
                    LiveState::Loaded(value)
                };
            }
            Err(error) => {
                let failed = LiveState::Failed((self.describe)(&error));
                if error.is_transient() {
                    self.keep_answer(failed);
                } else {
                    self.name = None;
                    self.forget_answer();
                    self.state = failed;
                }
            }
        }
    }

    /// Marks data drawn from a snapshot kept by an observer of this read.
    pub(crate) fn displayed(&self) {
        displayed::read(self.owner);
    }

    fn named(mut self, name_of: fn(&T) -> String) -> Self {
        self.name_of = Some(name_of);
        self
    }

    /// The detail page's last confirmed name, including during a reload of
    /// the same resource in the same session.
    pub fn detail_name(&self, cx: &App) -> Option<&str> {
        self.displayed();
        (self.epoch == self.session.read(cx).epoch())
            .then_some(self.name.as_deref())
            .flatten()
    }

    pub(crate) fn for_current_session(&self, cx: &App) -> bool {
        self.displayed();
        self.epoch.is_some() && self.epoch == self.session.read(cx).epoch()
    }

    pub(crate) fn last_authorized_read(&self, cx: &App) -> Option<LastRead<'_, T>> {
        let session = self.session.read(cx);
        let received = self.received.as_ref()?;
        (Some(received.sign_in) == session.confirmed_sign_in()
            && received.permissions == session.read_permissions_version)
            .then(|| self.last_read())
            .flatten()
    }

    /// Whether the last answer was that this person may not read it, or that it
    /// does not exist. What was read before is then no longer theirs to see. A
    /// read that failed in another way says nothing about that.
    pub fn refused(&self) -> bool {
        self.displayed();
        matches!(self.failed_status, Some(403 | 404))
    }

    pub(crate) fn forbidden(&self) -> bool {
        self.displayed();
        self.failed_status == Some(403)
    }

    /// Reads again, for Try again or after a change. Nothing happens while
    /// nobody is signed in.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.mark_due();
        if self.refresh.can_reload() {
            self.read(true, cx);
        }
    }

    fn recheck(&mut self, cx: &mut Context<Self>) {
        self.mark_due();
        self.refresh(cx);
    }

    fn mark_due(&mut self) {
        self.after = shared_reads::mark();
        self.reader.invalidate(self.after);
    }

    /// Reads again after a change, and keeps what is on screen until the answer.
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refresh.can_reload() {
            self.read(false, cx);
        }
    }

    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let sign_in = session.confirmed_sign_in();
        let epoch = if self.shared.is_some() && sign_in.is_none() {
            None
        } else {
            session.epoch()
        };
        let changes = session.changes();
        let access = session.shared_reads.clone();
        let showing = self.received.as_ref().is_some_and(|last| {
            Some(last.sign_in) == sign_in && last.permissions == session.read_permissions_version
        });
        let failure = match session.state() {
            SessionState::ConnectionLost(wording) if showing => Some(wording.clone()),
            _ => None,
        };
        if !showing && self.received.is_some() {
            self.forget_answer();
            cx.notify();
        }
        if self.connection_failure != failure {
            self.connection_failure = failure;
            cx.notify();
        }
        let access_changed = self
            .shared
            .as_ref()
            .is_some_and(|shared| !shared.same_session(&access));
        if epoch == self.epoch && !access_changed {
            if self.suspected.is_some_and(|before| before != changes) {
                self.suspected = None;
                self.reload(cx);
            }
            return;
        }
        self.epoch = epoch;
        self.leave_picture_polls();
        if self.shared.is_some() {
            self.shared = Some(access);
            self.reader = Reader::default();
        }
        self.name = None;
        self.failed_status = None;
        self.refresh = Refresh::default();
        self.started = None;
        self.answered = None;
        self.after = 0;
        self.dirty = false;
        self.urgent = false;
        self.timer = None;
        self.reading = None;
        if epoch.is_some() {
            if self.watch.is_some_and(|watch| !watch.visible) {
                self.dirty = true;
                self.keep_answer(LiveState::Loading);
                cx.notify();
            } else {
                self.read(true, cx);
            }
        } else {
            self.keep_answer(LiveState::SignedOut);
            cx.notify();
        }
    }

    fn read(&mut self, foreground: bool, cx: &mut Context<Self>) {
        self.read_with(foreground, false, cx);
    }

    fn read_with(&mut self, foreground: bool, unchanged: bool, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let Some(epoch) = session.epoch().filter(|epoch| Some(*epoch) == self.epoch) else {
            return;
        };
        if self.shared.as_ref().is_some_and(|shared| {
            session.confirmed_sign_in().is_none() || !shared.same_session(&session.shared_reads)
        }) {
            return;
        }
        if self.watch.is_some_and(|watch| !watch.visible) {
            self.dirty = true;
            if foreground {
                // Reopening may explicitly check access before the next frame.
                self.keep_answer(LiveState::Loading);
                cx.notify();
            }
            return;
        }
        if self.shared.is_some() && self.reading.is_some() {
            self.dirty = true;
            self.urgent |= foreground;
            return;
        }
        self.leave_picture_polls();
        self.reader = self.reader.round();
        let now = cx.background_executor().now();
        let sign_in = session.confirmed_sign_in();
        let permissions = session.read_permissions_version;
        let started = Asked::now(now);
        let clock = cx.background_executor().clone();
        let timers = clock.clone();
        let client = ReadClient::new(
            session.client.clone().expect("a signed-in client"),
            session.shared_reads.clone(),
            self.reader.clone(),
            move || clock.now(),
        )
        .after(self.after)
        .reuse_unchanged(unchanged, unchanged && !self.urgent)
        .pause_with(move |delay| Box::pin(timers.timer(delay)));
        let shared = self.shared.clone();
        let answer = bridge::run(cx, (self.read)(&client));
        self.started = Some(started);
        self.timer = None;
        self.dirty = false;
        self.urgent = false;
        if let Some(sight) = &mut self.sight {
            sight.held = false;
        }
        if foreground {
            self.keep_answer(LiveState::Loading);
            cx.notify();
        }
        // A shared read finishes before its follow-up can start.
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let asked = client.asked().unwrap_or(started);
            let _ = this.update(cx, |this, cx| {
                let session = this.session.read(cx);
                if session.epoch() != Some(epoch)
                    || shared.as_ref().is_some_and(|shared| {
                        session.confirmed_sign_in().is_none()
                            || !shared.same_session(&session.shared_reads)
                    })
                {
                    return;
                }
                this.reading = None;
                this.reader.finish();
                if this.watch_totals {
                    let projects = this.reader.projects();
                    let owner = this.owner;
                    cx.defer(move |cx| followers::watch_totals(owner, projects, cx));
                }
                if client.outdated() {
                    this.dirty = true;
                    this.after_event(cx);
                    return;
                }
                if asked.order > this.after {
                    this.after = 0;
                }
                if let Some(error) = answer.as_ref().err().filter(|error| expired(error)) {
                    this.forget_answer();
                    cx.notify();
                    this.session
                        .update(cx, |session, cx| session.report(error, cx));
                    return;
                }
                let listed = this.always_there;
                this.suspected = answer.as_ref().err().and_then(|error| {
                    this.session
                        .update(cx, |session, cx| session.suspect(error, listed, cx))
                });
                let delay = (!this.once).then(|| this.refresh.next(&answer)).flatten();
                if this.shared.is_some() {
                    this.dirty = this.reader.is_due();
                }
                if let Some(sight) = &mut this.sight {
                    sight.seen = false;
                }
                this.failed_status = answer.as_ref().err().and_then(Error::status);
                let succeeded = answer.is_ok();
                this.answered = succeeded.then_some(asked.clock);
                let session = this.session.read(cx);
                let received = sign_in
                    .filter(|_| {
                        succeeded
                            && sign_in == session.confirmed_sign_in()
                            && permissions == session.read_permissions_version
                    })
                    .map(|sign_in| Received {
                        at: asked.at,
                        sign_in,
                        permissions,
                    });
                this.record_answer(answer, received);
                cx.defer(followers::checkpoint);
                let age = cx
                    .background_executor()
                    .now()
                    .saturating_duration_since(asked.clock);
                let reused = asked.order < started.order;
                if reused && this.dirty && !unchanged {
                    this.urgent = true;
                }
                let delay = delay.and_then(|delay| {
                    if succeeded {
                        this.polls().then(|| {
                            let interval = this.cadence();
                            if reused {
                                interval.saturating_sub(age)
                            } else {
                                interval
                            }
                        })
                    } else {
                        Some(delay)
                    }
                });
                cx.notify();
                if this.watch.is_some_and(|watch| !watch.visible) && this.refresh.can_reload() {
                    return;
                }
                if this.dirty && this.refresh.can_reload() {
                    this.after_event(cx);
                } else if succeeded
                    && reused
                    && this.watch.is_some_and(|watch| watch.visible)
                    && age >= this.entry_interval(this.cadence())
                {
                    this.wait(Duration::ZERO, false, cx);
                } else if let Some(delay) = delay {
                    this.wait(delay, succeeded, cx);
                }
            });
        }));
    }
}

/// An answer that does not match the contract.
pub(super) fn invalid(status: u16) -> Error {
    Error::InvalidResponse(InvalidResponseError {
        status,
        retry_after: None,
    })
}

/// Every page of a list, read with `page` for a cursor. The data is the items
/// in order; an empty list is [`LiveState::Empty`].
fn pages<T: Send + 'static, R: 'static>(
    page: impl Fn(&CanaveralClient, Option<String>) -> Call<R> + Send + Sync + 'static,
    decode: fn(Value) -> Option<T>,
    cx: &mut Context<Live<Vec<T>>>,
) -> Live<Vec<T>> {
    let page = Arc::new(page);
    let read: Read<Vec<T>> = Arc::new(move |client| {
        let client = client.clone();
        let page = page.clone();
        Box::pin(async move {
            let collected = collect_pages(move |cursor| page(&client, cursor)).await?;
            collected
                .items
                .into_iter()
                .map(|item| decode(item).ok_or_else(|| invalid(200)))
                .collect()
        })
    });
    Live::new(read, Vec::is_empty, cx).always_there()
}

fn shared_pages<T: Send + 'static, R: 'static>(
    page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
    decode: fn(Value) -> Option<T>,
    cx: &mut Context<Live<Vec<T>>>,
) -> Live<Vec<T>> {
    let page = Arc::new(page);
    let read: SharedRead<Vec<T>> = Arc::new(move |client| {
        let client = client.clone();
        let page = page.clone();
        Box::pin(async move {
            let collected = client
                .list(move |client, options| page(client, options))
                .await?;
            collected
                .items
                .into_iter()
                .map(|item| decode(item).ok_or_else(|| invalid(200)))
                .collect()
        })
    });
    Live::shared(read, Vec::is_empty, cx).always_there()
}

/// The organisations that the account can see, shared by every screen that
/// lists them, so a change reloads them once.
struct Organisations(Entity<Live<Vec<OrganisationListItem>>>);

impl Global for Organisations {}

/// The organisations the account can see: `listOrganisations`, every page.
/// The first call creates it; later calls share it.
pub fn organisations(cx: &mut App) -> Entity<Live<Vec<OrganisationListItem>>> {
    if let Some(Organisations(live)) = cx.try_global::<Organisations>() {
        return live.clone();
    }
    let live = cx.new(|cx| {
        shared_pages(
            CanaveralClient::list_organisations,
            |item| serde_json::from_value::<OrganisationListItem>(item).ok(),
            cx,
        )
        .watching(
            Filter {
                scope: Scope::Installation,
                kinds: &["organisation"],
                id: None,
            },
            cx,
        )
    });
    cx.set_global(Organisations(live.clone()));
    live
}

/// Reads the shared organisations again, if a screen has read them.
pub(super) fn reload_organisations(cx: &mut App) {
    if let Some(Organisations(live)) = cx.try_global::<Organisations>() {
        live.clone().update(cx, |live, cx| live.reload(cx));
    }
}

pub(super) fn invalidate_organisations(cx: &mut App) {
    if let Some(Organisations(live)) = cx.try_global::<Organisations>() {
        live.clone().update(cx, |live, _| live.mark_due());
    }
}

/// The installation: `getInstallation`.
pub fn installation(cx: &mut App) -> Entity<Live<Installation>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_installation(),
            |value| serde_json::from_value::<Installation>(value).ok(),
            |_| false,
            cx,
        )
        .always_there()
        .watching(
            Filter {
                scope: Scope::Installation,
                kinds: &["installation"],
                id: None,
            },
            cx,
        )
    })
}

/// What the control node that answers says about itself:
/// `getInstallationDiagnostics`.
pub fn diagnostics(cx: &mut App) -> Entity<Live<InstallationDiagnostics>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_installation_diagnostics(),
            |value| serde_json::from_value::<InstallationDiagnostics>(value).ok(),
            |_| false,
            cx,
        )
        .always_there()
    })
}

/// One organisation: `getOrganisation`.
pub fn organisation(id: Id, cx: &mut App) -> Entity<Live<Organisation>> {
    cx.new(|cx| {
        Live::call(
            move |client| client.get_organisation(id),
            |value| serde_json::from_value::<Organisation>(value).ok(),
            |_| false,
            cx,
        )
        .named(|organisation| organisation.name.clone())
        .watching(
            Filter {
                scope: Scope::Organisation(id),
                kinds: &["organisation"],
                id: Some(id),
            },
            cx,
        )
    })
}

/// The nodes of the installation, shared by every screen that lists them, so
/// a change reloads them once.
struct Nodes(Entity<Live<Vec<Node>>>);

impl Global for Nodes {}

/// The nodes of the installation: `listNodes`, every page. The first call
/// creates it; later calls share it.
pub fn nodes(cx: &mut App) -> Entity<Live<Vec<Node>>> {
    if let Some(Nodes(live)) = cx.try_global::<Nodes>() {
        return live.clone();
    }
    let live = cx.new(|cx| {
        shared_pages(
            CanaveralClient::list_nodes,
            |item| serde_json::from_value::<Node>(item).ok(),
            cx,
        )
        .watching(
            Filter {
                scope: Scope::Installation,
                kinds: &["node"],
                id: None,
            },
            cx,
        )
    });
    cx.set_global(Nodes(live.clone()));
    live
}

/// Reads the shared nodes again, if a screen has read them.
pub(super) fn reload_nodes(cx: &mut App) {
    if let Some(Nodes(live)) = cx.try_global::<Nodes>() {
        live.clone().update(cx, |live, cx| live.reload(cx));
    }
}

/// One node: `getNode`.
pub fn node(id: Id, cx: &mut App) -> Entity<Live<Node>> {
    cx.new(|cx| {
        Live::call(
            move |client| client.get_node(id),
            |value| serde_json::from_value::<Node>(value).ok(),
            |_| false,
            cx,
        )
        .watching(
            Filter {
                scope: Scope::Installation,
                kinds: &["node"],
                id: Some(id),
            },
            cx,
        )
    })
}

/// What a node's budgets hold and what is reserved in them: `getNodeUsage`.
pub fn node_usage(id: Id, cx: &mut App) -> Entity<Live<NodeUsage>> {
    cx.new(|cx| {
        Live::call(
            move |client| client.get_node_usage(id),
            |value| serde_json::from_value::<NodeUsage>(value).ok(),
            |_| false,
            cx,
        )
    })
}

/// The roles and budgets that joining nodes get: `getNodeDefaults`.
pub fn node_defaults(cx: &mut App) -> Entity<Live<NodeDefaults>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_node_defaults(),
            |value| serde_json::from_value::<NodeDefaults>(value).ok(),
            |_| false,
            cx,
        )
        .always_there()
    })
}

/// The join tokens: `listJoinTokens`, every page.
pub fn join_tokens(cx: &mut App) -> Entity<Live<Vec<JoinToken>>> {
    cx.new(|cx| {
        pages(
            |client, cursor| {
                client.list_join_tokens(ListOptions {
                    cursor,
                    limit: None,
                })
            },
            |item| serde_json::from_value::<JoinToken>(item).ok(),
            cx,
        )
    })
}

/// What a join string carries besides its token: `getJoinMaterial`.
pub fn join_material(cx: &mut App) -> Entity<Live<JoinMaterial>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_join_material(),
            |value| serde_json::from_value::<JoinMaterial>(value).ok(),
            |_| false,
            cx,
        )
        .always_there()
    })
}

/// The committed control set and the members' confirmations:
/// `getControlSet`.
pub fn control_set(cx: &mut App) -> Entity<Live<ControlSetReport>> {
    cx.new(|cx| {
        Live::call(
            |client| client.get_control_set(),
            |value| serde_json::from_value::<ControlSetReport>(value).ok(),
            |_| false,
            cx,
        )
        .always_there()
    })
}

/// Where the installation would place a request like `query`, and why:
/// `explainPlacement`. It reads at once, and reserves nothing.
pub fn placement(query: PlacementQuery, cx: &mut App) -> Entity<Live<PlacementExplanation>> {
    cx.new(|cx| {
        Live::call(
            move |client| {
                client.explain_placement(ExplainPlacementOptions {
                    architecture: query.architecture.clone(),
                    role: query.role.clone(),
                    bucket: match query.bucket {
                        Bucket::Permanent => ExplainPlacementBucket::Permanent,
                        Bucket::Ephemeral => ExplainPlacementBucket::Ephemeral,
                    },
                    cpu_millicores: query.amounts.cpu_millicores,
                    memory_bytes: query.amounts.memory_bytes,
                    disk_bytes: query.amounts.disk_bytes,
                    gpu_memory_bytes: query.amounts.gpu_memory_bytes,
                    organisation_id: query.organisation,
                    workload_kind: None,
                    preemptible: None,
                    failover: Some(query.failover),
                    required_node: query.required_node,
                    excluded_nodes: Vec::new(),
                })
            },
            |value| serde_json::from_value::<PlacementExplanation>(value).ok(),
            |_| false,
            cx,
        )
        .always_there()
    })
}

/// Reads a value of the contract from JSON.
fn decode<T: Decode>(value: Value) -> Option<T> {
    T::decode(value)
}

/// As the API sent it.
impl Decode for Value {
    fn decode(value: Value) -> Option<Self> {
        Some(value)
    }
}

/// A generated type that a [`Live`] reads.
pub(crate) trait Decode: Sized {
    fn decode(value: Value) -> Option<Self>;
}

macro_rules! decode {
    ($($type:ty),*) => {$(
        impl Decode for $type {
            fn decode(value: Value) -> Option<Self> {
                serde_json::from_value(value).ok()
            }
        }
    )*};
}

decode!(
    OrganisationListItem,
    Node,
    OrganisationMember,
    SetupAudit,
    Project,
    ProjectMember,
    ProjectRoleChange,
    GrantCandidate,
    ProjectKey,
    VmResource,
    RouteResource,
    ServiceResource,
    EphemeralRequest,
    EphemeralPlacement,
    EphemeralPolicy,
    EphemeralQueue,
    HostnameStatus,
    IngressStatus,
    DatabaseResource,
    VolumeResource,
    SecretResource
);

/// A service of a project, by its ID, its name, its ports and its volumes. A
/// service whose spec this version cannot read in full is still one that a
/// database can be connected to, so the rest of it is not decoded.
impl Decode for ServiceName {
    fn decode(value: Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.parse().ok()?;
        let name = value.get("spec")?.get("name")?.as_str()?.to_owned();
        let asked = value.pointer("/spec/workload/config/stopped");
        let conditions = value.get("conditions").and_then(Value::as_array);
        let mut conditions = conditions.into_iter().flatten();
        // Until it has this condition, copies of it can still run.
        let stopped = asked.and_then(Value::as_bool) == Some(true)
            && conditions.any(|one| one.get("type").and_then(Value::as_str) == Some("stopped"));
        let containers = value.pointer("/spec/workload/config/containers");
        let containers = containers.and_then(Value::as_array);
        let ports = containers.and_then(|containers| {
            let mut ports = Vec::new();
            for container in containers {
                for port in container.get("ports")?.as_array()? {
                    ports.push(port.get("name")?.as_str()?.to_owned());
                }
            }
            Some(ports)
        });
        let volumes = containers
            .into_iter()
            .flatten()
            .filter_map(|container| container.get("volumes")?.as_array())
            .flatten()
            .filter_map(|used| {
                Some(UsedVolume {
                    id: used.get("id")?.as_str()?.parse().ok()?,
                    folder: used
                        .get("destination")
                        .and_then(Value::as_str)
                        .map(Into::into),
                })
            })
            .collect();
        Some(Self {
            id,
            name,
            leaving: false,
            stopped,
            ports,
            volumes,
        })
    }
}

/// Every page of a list of `T`, read with `page` for a list option.
fn list<T: Decode + Send + 'static, R: 'static>(
    page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
    cx: &mut App,
) -> Entity<Live<Vec<T>>> {
    listed(page, None, cx)
}

fn listed<T: Decode + Send + 'static, R: 'static>(
    page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
    watch: Option<Filter>,
    cx: &mut App,
) -> Entity<Live<Vec<T>>> {
    if let Some(watch) = watch {
        return cx.new(|cx| shared_pages(page, decode::<T>, cx).watching(watch, cx));
    }
    cx.new(|cx| {
        pages(
            move |client, cursor| {
                page(
                    client,
                    ListOptions {
                        cursor,
                        limit: None,
                    },
                )
            },
            decode::<T>,
            cx,
        )
    })
}

/// A short-lived search owns its reads and has its own request budget.
pub(crate) struct FindReads(Arc<tokio::sync::Semaphore>);

impl Default for FindReads {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::Semaphore::new(8)))
    }
}

impl FindReads {
    pub fn list<T: Decode + Send + 'static, R: 'static>(
        &self,
        scope: Option<Scope>,
        kinds: &'static [&'static str],
        page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
        cx: &mut App,
    ) -> Entity<Live<Vec<T>>> {
        let page = Arc::new(page);
        self.read(
            move |client| {
                let client = client.clone();
                let page = page.clone();
                Box::pin(async move {
                    let collected = client
                        .list(move |client, options| page(client, options))
                        .await?;
                    collected
                        .items
                        .into_iter()
                        .map(|item| decode::<T>(item).ok_or_else(|| invalid(200)))
                        .collect()
                })
            },
            scope.map(|scope| Filter {
                scope,
                kinds,
                id: None,
            }),
            cx,
        )
    }

    pub fn apps(
        &self,
        organisation: Id,
        project: Id,
        cx: &mut App,
    ) -> Entity<Live<Vec<ShownApps>>> {
        self.read(
            move |client| {
                let call = client.list_shown_apps(organisation, project);
                let client = client.clone();
                Box::pin(async move {
                    match client.get(call).await {
                        Ok(answer) => serde_json::from_value::<ShownApps>(answer.data)
                            .map(|apps| vec![apps])
                            .map_err(|_| invalid(200)),
                        Err(error)
                            if matches!(
                                error.code(),
                                Some(ErrorCode::Forbidden | ErrorCode::NotFound)
                            ) =>
                        {
                            Ok(Vec::new())
                        }
                        Err(error) => Err(error),
                    }
                })
            },
            None,
            cx,
        )
    }

    fn read<T: Send + 'static>(
        &self,
        read: impl Fn(&ReadClient) -> Answer<Vec<T>> + Send + Sync + 'static,
        watch: Option<Filter>,
        cx: &mut App,
    ) -> Entity<Live<Vec<T>>> {
        let permits = self.0.clone();
        let read = Arc::new(read);
        let limited: SharedRead<Vec<T>> = Arc::new(move |client| {
            let client = client.clone();
            let permits = permits.clone();
            let read = read.clone();
            Box::pin(async move {
                let _permit = permits
                    .acquire()
                    .await
                    .expect("Find never closes its semaphore");
                read(&client).await
            })
        });
        cx.new(|cx| {
            let mut live = Live::shared(limited, Vec::is_empty, cx);
            live.directory = true;
            match watch {
                Some(filter) => live.watching(filter, cx),
                None => live,
            }
        })
    }

    pub fn projects(&self, organisation: Id, cx: &mut App) -> Entity<Live<Vec<Project>>> {
        self.list(
            Some(Scope::Organisation(organisation)),
            &["project", "project_member"],
            move |client, page| client.list_projects(organisation, page),
            cx,
        )
    }
}

/// One thing of type `T`, read with `call`.
fn one<T: Decode + Send + 'static, R: Send + 'static>(
    call: impl Fn(&CanaveralClient) -> Call<R> + Send + Sync + 'static,
    cx: &mut App,
) -> Entity<Live<T>> {
    cx.new(|cx| Live::call(call, decode::<T>, |_| false, cx))
}

fn named_one<T: Decode + Send + 'static, R: Send + 'static>(
    call: impl Fn(&CanaveralClient) -> Call<R> + Send + Sync + 'static,
    name: fn(&T) -> String,
    watch: Filter,
    unsettled: fn(&T) -> bool,
    cx: &mut App,
) -> Entity<Live<T>> {
    cx.new(|cx| {
        Live::resource(call, decode::<T>, cx)
            .named(name)
            .watching(watch, cx)
            .while_unsettled(unsettled)
    })
}

/// The members of an organisation: `listOrganisationMembers`, every page.
pub fn organisation_members(
    organisation: Id,
    cx: &mut App,
) -> Entity<Live<Vec<OrganisationMember>>> {
    list(
        move |client, page| client.list_organisation_members(organisation, page),
        cx,
    )
}

/// The setup credentials issued in an organisation: `listSetupAudit`, every
/// page.
pub fn setup_audit(organisation: Id, cx: &mut App) -> Entity<Live<Vec<SetupAudit>>> {
    list(
        move |client, page| client.list_setup_audit(organisation, page),
        cx,
    )
}

/// One setup credential of the audit: `getSetupAudit`.
pub fn setup_audit_record(organisation: Id, setup: Id, cx: &mut App) -> Entity<Live<SetupAudit>> {
    one(
        move |client| client.get_setup_audit(organisation, setup),
        cx,
    )
}

/// The projects of the organisation that a screen shows last, shared by the
/// Projects screen and a project's own, so a change reloads them once.
struct Projects(Id, Entity<Live<Vec<Project>>>);

impl Global for Projects {}

/// The projects of an organisation that the account can see:
/// `listProjects`, every page. The projects of the organisation asked for
/// last are shared; another organisation replaces them.
pub fn projects(organisation: Id, cx: &mut App) -> Entity<Live<Vec<Project>>> {
    if let Some(Projects(kept, live)) = cx.try_global::<Projects>() {
        if *kept == organisation {
            return live.clone();
        }
    }
    let live = cx.new(|cx| {
        shared_pages(
            move |client, page| client.list_projects(organisation, page),
            decode,
            cx,
        )
        .watching(
            Filter {
                scope: Scope::Organisation(organisation),
                kinds: &["project", "project_member"],
                id: None,
            },
            cx,
        )
    });
    cx.set_global(Projects(organisation, live.clone()));
    live
}

/// Reads the projects of `organisation` again, if a screen has read them.
pub fn reload_projects(organisation: Id, cx: &mut App) {
    if let Some(Projects(kept, live)) = cx.try_global::<Projects>() {
        if *kept == organisation {
            live.clone().update(cx, |live, cx| live.reload(cx));
        }
    }
}

/// One project: `getProject`.
pub fn project(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Project>> {
    cx.new(|cx| {
        Live::call(
            move |client| client.get_project(organisation, project),
            decode,
            |_| false,
            cx,
        )
        .named(|project: &Project| project.name.clone())
        .watching(
            Filter::project((organisation, project), &["project"], Some(project)),
            cx,
        )
    })
}

/// Who has access to a project: `listProjectMembers`, every page.
pub fn project_members(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Vec<ProjectMember>>> {
    listed(
        move |client, page| client.list_project_members(organisation, project, page),
        Some(Filter::project(
            (organisation, project),
            &["project_member"],
            None,
        )),
        cx,
    )
}

/// Changes to project access, newest first, across every page.
pub fn project_role_changes(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Vec<ProjectRoleChange>>> {
    list(
        move |client, page| client.list_project_role_changes(organisation, project, page),
        cx,
    )
}

/// The members of the organisation who can be given access to a project:
/// `listGrantCandidates`, every page.
pub fn grant_candidates(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Vec<GrantCandidate>>> {
    list(
        move |client, page| {
            client.list_grant_candidates(
                project,
                ListGrantCandidatesOptions {
                    organisation_id: organisation,
                    cursor: page.cursor,
                    limit: page.limit,
                },
            )
        },
        cx,
    )
}

/// The keys of a project: `listProjectKeys`, every page.
pub fn project_keys(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<ProjectKey>>> {
    listed(
        move |client, page| client.list_project_keys(organisation, project, page),
        Some(Filter::project(
            (organisation, project),
            &["project_key"],
            None,
        )),
        cx,
    )
}

/// One key of a project: `getProjectKey`.
pub fn project_key(
    organisation: Id,
    project: Id,
    key: Id,
    cx: &mut App,
) -> Entity<Live<ProjectKey>> {
    one(
        move |client| client.get_project_key(organisation, project, key),
        cx,
    )
}

/// A permanent resource as read, with its spec as the API sent it. The typed
/// resource drops fields that this version does not know; a change builds on
/// `spec`, so it never drops them.
#[derive(Clone, Debug, PartialEq)]
pub struct WithSpec<T> {
    pub resource: T,
    /// The resource's `spec`, every field kept.
    pub spec: Value,
    pub(crate) revision: Revision,
}

macro_rules! with_spec {
    ($($type:ty),*) => {$(
        impl Decode for WithSpec<$type> {
            fn decode(value: Value) -> Option<Self> {
                let spec = value.get("spec")?.clone();
                let revision = Revision::from_read(&value)?;
                Some(Self {
                    resource: serde_json::from_value(value).ok()?,
                    spec,
                    revision,
                })
            }
        }
    )*};
}

with_spec!(VmResource, RouteResource, ServiceResource);

type ProjectListKey = (EntityId, Id, Id);

struct ProjectLists<T>(HashMap<ProjectListKey, WeakEntity<Live<Vec<T>>>>);

impl<T: 'static> Global for ProjectLists<T> {}

/// Every page of a list of `T` of a project, shared while it is used.
fn project_list<T: Decode + Send + 'static, R: 'static>(
    organisation: Id,
    project: Id,
    page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
    watch: Filter,
    unsettled: fn(&Vec<T>) -> bool,
    cx: &mut App,
) -> Entity<Live<Vec<T>>> {
    shared_project_list(
        organisation,
        project,
        |cx| {
            cx.new(|cx| {
                shared_pages(page, decode::<T>, cx)
                    .watching(watch, cx)
                    .while_unsettled(unsettled)
            })
        },
        cx,
    )
}

fn shared_project_list<T: 'static>(
    organisation: Id,
    project: Id,
    create: impl FnOnce(&mut App) -> Entity<Live<Vec<T>>>,
    cx: &mut App,
) -> Entity<Live<Vec<T>>> {
    if let Some(live) = known_project_list(organisation, project, cx) {
        return live;
    }
    let live = create(cx);
    if !cx.has_global::<ProjectLists<T>>() {
        cx.set_global(ProjectLists::<T>(HashMap::new()));
    }
    let session = Session::global(cx).entity_id();
    let lists = &mut cx.global_mut::<ProjectLists<T>>().0;
    lists.retain(|_, live| live.upgrade().is_some());
    lists.insert((session, organisation, project), live.downgrade());
    live
}

fn known_project_list<T: 'static>(
    organisation: Id,
    project: Id,
    cx: &App,
) -> Option<Entity<Live<Vec<T>>>> {
    let session = Session::global(cx).entity_id();
    cx.try_global::<ProjectLists<T>>()?
        .0
        .get(&(session, organisation, project))?
        .upgrade()
}

/// Reads the shared list of `T` of a project again, if a screen has read it.
fn reload_project_list<T: Send + 'static>(organisation: Id, project: Id, cx: &mut App) {
    if let Some(live) = known_project_list::<T>(organisation, project, cx) {
        live.update(cx, |live, cx| live.reload(cx));
    }
}

/// The services of a project with all that the list says of them:
/// `listServices`, every page, shared. [`services`] reads only their names.
pub fn service_resources(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Vec<ServiceResource>>> {
    shared_project_list(
        organisation,
        project,
        |cx| {
            cx.new(|cx| {
                shared_pages(
                    move |client, page| client.list_services(organisation, project, page),
                    decode::<ServiceResource>,
                    cx,
                )
                .described(errors::describe_services)
                .while_unsettled(|items| items.iter().any(services::unsettled))
                .watch_interval(SERVICE_CONTEXT_INTERVAL)
                .watching(
                    Filter::project((organisation, project), &["service"], None),
                    cx,
                )
            })
        },
        cx,
    )
}

/// One service, with the placement of each copy: `getService`.
pub fn service(
    organisation: Id,
    project: Id,
    service: Id,
    cx: &mut App,
) -> Entity<Live<WithSpec<ServiceResource>>> {
    cx.new(|cx| {
        Live::resource(
            move |client| {
                client.get_service(organisation, project, service, GetServiceOptions::default())
            },
            decode,
            cx,
        )
        .described(errors::describe_services)
        .named(|read: &WithSpec<ServiceResource>| read.resource.spec.name.clone())
        .while_unsettled(|read| services::unsettled(&read.resource))
        .watching(service_watch(organisation, project, service), cx)
    })
}

/// Reads the service afresh when someone opens a dialog to choose an app target.
pub(crate) fn service_for_app_tile(
    organisation: Id,
    project: Id,
    service: Id,
    cx: &mut App,
) -> Entity<Live<WithSpec<ServiceResource>>> {
    cx.new(|cx| {
        let mut live = Live::call(
            move |client| {
                client.get_service(organisation, project, service, GetServiceOptions::default())
            },
            decode,
            |_| false,
            cx,
        )
        .described(errors::describe_services);
        live.once = true;
        live
    })
}

fn service_watch(organisation: Id, project: Id, service: Id) -> Filter {
    Filter::project((organisation, project), &["service"], Some(service))
}

/// The active deployment and the earlier settings still kept by the API.
pub fn service_versions(
    place: super::Place,
    cx: &mut App,
) -> Entity<Live<canaveral_sdk::types::ServiceVersions>> {
    cx.new(|cx| {
        let (organisation, project, id) = place;
        Live::resource(
            move |client| client.list_service_versions(organisation, project, id),
            |value| serde_json::from_value(value).ok(),
            cx,
        )
        .described(errors::describe_service_history)
        .while_seen()
        .watch_interval(SERVICE_CONTEXT_INTERVAL)
        .watching(service_watch(organisation, project, id), cx)
    })
}

/// What each copy of a service used during the last hour: `getServiceMetrics`.
/// After the first read, only what is new is asked for. The API gives it to an
/// admin of the project.
pub fn service_usage(
    organisation: Id,
    project: Id,
    service: Id,
    generation: u64,
    cx: &mut App,
) -> Entity<Live<Usage>> {
    let known = Arc::new(Mutex::new((None::<SharedReads>, Usage::default())));
    let read: SharedRead<Usage> = Arc::new(move |client| {
        let known = known.clone();
        let client = client.clone();
        let scope = client.scope().clone();
        let since = {
            let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
            let (scope_of_usage, used) = &mut *known;
            if scope_of_usage
                .as_ref()
                .is_none_or(|previous| !previous.same_session(&scope))
            {
                *scope_of_usage = Some(scope.clone());
                *used = Usage::default();
            }
            used.since()
        };
        let options = GetServiceMetricsOptions {
            step: Some(usage::STEP),
            since,
        };
        Box::pin(async move {
            let response = client
                .service_metrics((organisation, project, service), generation, options)
                .await?;
            let answer = serde_json::from_value::<ServiceMetrics>(response.data)
                .map_err(|_| invalid(response.status))?;
            let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
            let (scope_of_usage, used) = &mut *known;
            let mut discarded = Usage::default();
            let used = if scope_of_usage
                .as_ref()
                .is_some_and(|current| current.same_session(&scope))
            {
                used
            } else {
                &mut discarded
            };
            used.add(answer);
            Ok(used.clone())
        })
    });
    // A node measures once in each step.
    let every = Duration::from_secs(usage::STEP.into());
    cx.new(|cx| {
        Live::shared(read, |_| false, cx)
            .described(errors::describe_service_use)
            .every(every)
            .while_seen()
    })
}

/// One service with what each copy wrote before it last stopped:
/// `getService` with `output=last_exit`. The installation asks the nodes for
/// it, and gives it only to an admin of the project.
pub fn service_last_exit(
    organisation: Id,
    project: Id,
    service: Id,
    cx: &mut App,
) -> Entity<Live<ServiceResource>> {
    let read: SharedRead<ServiceResource> = Arc::new(move |client| {
        let client = client.clone();
        Box::pin(async move {
            let call = client.get_service(
                organisation,
                project,
                service,
                GetServiceOptions {
                    output: Some(GetServiceOutput::LastExit),
                },
            );
            let response = client.last_exit(call).await?;
            decode(response.data).ok_or_else(|| invalid(response.status))
        })
    });
    cx.new(|cx| {
        Live::shared(read, |_| false, cx)
            .described(errors::describe_service_output)
            .watch_interval(SERVICE_CONTEXT_INTERVAL)
            .watching(service_watch(organisation, project, service), cx)
    })
}

/// The virtual machines of a project: `listVms`, every page, shared.
pub fn vms(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<VmResource>>> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_vms(organisation, project, page),
        Filter::project((organisation, project), &["vm"], None),
        |items| items.iter().any(vm_unsettled),
        cx,
    )
}

/// The virtual machines of a project, if a screen has read them.
pub fn known_vms(organisation: Id, project: Id, cx: &App) -> Option<Entity<Live<Vec<VmResource>>>> {
    known_project_list(organisation, project, cx)
}

/// One virtual machine: `getVm`.
pub fn vm(
    organisation: Id,
    project: Id,
    vm: Id,
    cx: &mut App,
) -> Entity<Live<WithSpec<VmResource>>> {
    named_one(
        move |client| client.get_vm(organisation, project, vm),
        |read: &WithSpec<VmResource>| read.resource.spec.name.clone(),
        Filter::project((organisation, project), &["vm"], Some(vm)),
        |read| vm_unsettled(&read.resource),
        cx,
    )
}

fn vm_unsettled(vm: &VmResource) -> bool {
    vm.state == PermanentState::Deleting
        || vm
            .replica_steps
            .iter()
            .flatten()
            .any(|step| matches!(step.remote_placement, RemotePlacementStep::Pending(_)))
        || vm.observed.iter().any(|report| {
            report.generation == vm.generation && report.state == PermanentReplicaState::Starting
        })
}

/// Reads the virtual machines of a project again.
pub fn reload_vms(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<VmResource>(organisation, project, cx);
}

/// The routes of a project: `listRoutes`, every page, shared.
pub fn routes(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<RouteResource>>> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_routes(organisation, project, page),
        Filter::project((organisation, project), &["route"], None),
        |items| {
            items
                .iter()
                .any(|route| route.state == PermanentState::Deleting)
        },
        cx,
    )
}

/// The volumes of a project: `listVolumes`, every page, shared.
pub fn volumes(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<VolumeResource>>> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_volumes(organisation, project, page),
        Filter::project((organisation, project), &["volume"], None),
        |items| items.iter().any(volume_model::unsettled),
        cx,
    )
}

/// The secrets of a project by name, without their values: `listSecrets`, every
/// page, shared. Only an admin of the project may read it.
pub fn secrets(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<SecretResource>>> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_secrets(organisation, project, page),
        Filter::project((organisation, project), &["secret"], None),
        |_| false,
        cx,
    )
}

/// Reads the secrets of a project again, also on its canvas.
pub fn reload_secrets(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<SecretResource>(organisation, project, cx);
    project_canvas::reload_things(organisation, project, cx);
}

/// Reads the volumes of a project again.
pub fn reload_volumes(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<VolumeResource>(organisation, project, cx);
}

/// One route: `getRoute`.
pub fn route(
    organisation: Id,
    project: Id,
    route: Id,
    cx: &mut App,
) -> Entity<Live<WithSpec<RouteResource>>> {
    named_one(
        move |client| client.get_route(organisation, project, route),
        |read: &WithSpec<RouteResource>| route_words::detail_title(&read.resource),
        route_watch(organisation, project, route),
        |read| read.resource.state == PermanentState::Deleting,
        cx,
    )
}

/// The hostname claim of an HTTPS route, its proof and its certificate:
/// `getHostname`. A route without a claim reads as `None`, which is empty.
pub fn hostname(
    organisation: Id,
    project: Id,
    route: Id,
    cx: &mut App,
) -> Entity<Live<Option<HostnameStatus>>> {
    let read: SharedRead<Option<HostnameStatus>> = Arc::new(move |client| {
        let call = client.get_hostname(organisation, project, route);
        let client = client.clone();
        Box::pin(async move {
            match client.get(call).await {
                Ok(response) => {
                    let status = response.status;
                    serde_json::from_value(response.data)
                        .map(Some)
                        .map_err(|_| invalid(status))
                }
                Err(error) if error.code() == Some(&ErrorCode::NotFound) => Ok(None),
                Err(error) => Err(error),
            }
        })
    });
    cx.new(|cx| {
        Live::shared(read, Option::is_none, cx)
            .while_unsettled(|status| status.as_ref().is_some_and(ingress::hostname_unsettled))
            .watching(route_watch(organisation, project, route), cx)
    })
}

/// The TCP publication of a route: `getIngressPublication`.
pub fn publication(
    organisation: Id,
    project: Id,
    route: Id,
    cx: &mut App,
) -> Entity<Live<IngressStatus>> {
    cx.new(|cx| {
        Live::resource(
            move |client| client.get_ingress_publication(organisation, project, route),
            decode,
            cx,
        )
        .while_unsettled(ingress::publication_unsettled)
        .watching(route_watch(organisation, project, route), cx)
    })
}

fn route_watch(organisation: Id, project: Id, route: Id) -> Filter {
    Filter::project((organisation, project), &["route"], Some(route))
}

/// How many ephemeral requests wait in the installation, for an operator:
/// `getEphemeralQueue`.
pub fn ephemeral_queue(cx: &mut App) -> Entity<Live<EphemeralQueue>> {
    one(|client| client.get_ephemeral_queue(), cx)
}

/// Reads the routes of a project again.
pub fn reload_routes(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<RouteResource>(organisation, project, cx);
}

/// The ephemeral requests of a project: `listEphemeral`, every page, shared.
pub fn ephemeral_requests(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Vec<EphemeralRequest>>> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_ephemeral(organisation, project, page),
        Filter::project((organisation, project), &["ephemeral"], None),
        |_| false,
        cx,
    )
}

/// Reads the ephemeral requests of a project again.
pub fn reload_ephemeral_requests(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<EphemeralRequest>(organisation, project, cx);
}

/// One ephemeral request: `getEphemeral`.
pub fn ephemeral_request(
    organisation: Id,
    project: Id,
    request: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralRequest>> {
    cx.new(|cx| {
        Live::call(
            move |client| client.get_ephemeral(organisation, project, request),
            decode::<EphemeralRequest>,
            |_| false,
            cx,
        )
        .named(|request: &EphemeralRequest| request.spec.image.clone())
    })
}

/// What holds an ephemeral request back, if anything: `explainEphemeral`.
pub fn ephemeral_placement(
    organisation: Id,
    project: Id,
    request: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralPlacement>> {
    one(
        move |client| client.explain_ephemeral(organisation, project, request),
        cx,
    )
}

/// The ephemeral policy of a project, for its owner:
/// `getProjectEphemeralPolicy`.
pub fn project_ephemeral_policy(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralPolicy>> {
    one(
        move |client| client.get_project_ephemeral_policy(organisation, project),
        cx,
    )
}

/// The ephemeral policy of an organisation, for its owner:
/// `getOrganisationEphemeralPolicy`.
pub fn organisation_ephemeral_policy(
    organisation: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralPolicy>> {
    one(
        move |client| client.get_organisation_ephemeral_policy(organisation),
        cx,
    )
}

/// The ceiling that an operator sets on an organisation's ephemeral policy:
/// `getOrganisationEphemeralCeiling`.
pub fn organisation_ephemeral_ceiling(
    organisation: Id,
    cx: &mut App,
) -> Entity<Live<EphemeralPolicy>> {
    one(
        move |client| client.get_organisation_ephemeral_ceiling(organisation),
        cx,
    )
}

type DatabaseList = Live<Vec<DatabaseResource>>;

/// The managed databases of a project: `listDatabases`, every page, shared.
pub fn databases(organisation: Id, project: Id, cx: &mut App) -> Entity<DatabaseList> {
    project_list(
        organisation,
        project,
        move |client, page| client.list_databases(organisation, project, page),
        Filter::project((organisation, project), &["database"], None),
        |items| {
            items.iter().any(|database| {
                database
                    .status
                    .as_ref()
                    .is_some_and(|status| status.phase == DatabaseStatusPhase::Deleting)
            })
        },
        cx,
    )
}

/// Reads the databases of a project again.
pub fn reload_databases(organisation: Id, project: Id, cx: &mut App) {
    let read = known_project_list::<DatabaseResource>(organisation, project, cx);
    if let Some(read) = read {
        read.update(cx, |read, cx| read.recheck(cx));
    }
}

/// The services of a project, by name, with those that are being removed, which
/// still hold their volumes: `listServices`, every page, shared.
pub fn services(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Vec<ServiceName>>> {
    shared_project_list(
        organisation,
        project,
        |cx| {
            cx.new(|cx| {
                let read: SharedRead<Vec<ServiceName>> = Arc::new(move |client| {
                    let client = client.clone();
                    Box::pin(async move {
                        let pages = client
                            .list(move |client, page| {
                                client.list_services(organisation, project, page)
                            })
                            .await?;
                        let mut services = Vec::new();
                        for item in pages.items {
                            match item.get("state").and_then(Value::as_str) {
                                Some("desired") => services
                                    .push(ServiceName::decode(item).ok_or_else(|| invalid(200))?),
                                // One that cannot be read must not hide the rest.
                                Some("deleting") => services
                                    .extend(ServiceName::decode(item).map(ServiceName::leave)),
                                _ => return Err(invalid(200)),
                            }
                        }
                        // Compare names across all pages before building either the picker or the rows.
                        ServiceName::disambiguate(&mut services);
                        Ok(services)
                    })
                });
                Live::shared(read, Vec::is_empty, cx).watching(
                    Filter::project((organisation, project), &["service"], None),
                    cx,
                )
            })
        },
        cx,
    )
}

/// Reads the services of a project again, for every screen that lists them.
pub fn reload_services(organisation: Id, project: Id, cx: &mut App) {
    reload_project_list::<ServiceResource>(organisation, project, cx);
    reload_project_list::<ServiceName>(organisation, project, cx);
}
