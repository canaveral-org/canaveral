//! Shares the SDK's watches across the readers of each visible scope.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use canaveral_sdk::{WatchEvent, WatchScope, WatchSubject, types::Id};
use gpui_kit::{
    App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global, Subscription, Task,
    WeakEntity,
};
use tokio::sync::mpsc;

use super::{Session, shared_reads};
use crate::{bridge, model::session};

const BATCH: usize = 4;
const BETWEEN_BATCHES: Duration = Duration::from_millis(100);
const MAX_WATCHES: usize = 8;
const WAIT_FOR_CHECKPOINT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum Scope {
    Installation,
    Organisation(Id),
    Project(Id, Id),
}

impl Scope {
    fn covers(self, other: Self) -> bool {
        match (self, other) {
            (Self::Organisation(org), Self::Project(other, _)) => org == other,
            _ => self == other,
        }
    }

    fn sdk(self) -> WatchScope {
        match self {
            Self::Installation => WatchScope::Installation,
            Self::Organisation(organisation_id) => WatchScope::Organisation { organisation_id },
            Self::Project(organisation_id, project_id) => WatchScope::Project {
                organisation_id,
                project_id,
            },
        }
    }

    fn includes(self, subject: &WatchSubject) -> bool {
        let organisation = match self {
            Self::Installation => return true,
            Self::Organisation(organisation) | Self::Project(organisation, _) => organisation,
        };
        if subject.organisation_id.is_some_and(|id| id != organisation) {
            return false;
        }
        match self {
            Self::Project(_, project) => subject.project_id.is_none_or(|id| id == project),
            _ => true,
        }
    }
}

pub(super) struct Filter {
    pub scope: Scope,
    pub kinds: &'static [&'static str],
    pub id: Option<Id>,
}

impl Filter {
    pub(super) fn project(
        (organisation, project): (Id, Id),
        kinds: &'static [&'static str],
        id: Option<Id>,
    ) -> Self {
        Self {
            scope: Scope::Project(organisation, project),
            kinds,
            id,
        }
    }

    fn within(&self, scope: Scope) -> bool {
        !self.kinds.is_empty() && scope.covers(self.scope)
    }

    fn matches(&self, subject: &WatchSubject) -> bool {
        self.scope.includes(subject)
            && self.kinds.contains(&subject.kind.as_str())
            && self.id.is_none_or(|id| id == subject.id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Follow {
    Screen(Option<Scope>),
    Overview(Option<Scope>),
    /// The map of the machines starts as an overview does, and shows what is
    /// in use now. Nobody reports that, so it keeps its own pace.
    Map(Option<Scope>),
    Directory,
}

impl Follow {
    fn for_filter(self, filter: &Filter, totals: bool, session: &Session) -> Option<Scope> {
        let scope = if totals {
            filter.scope
        } else {
            match self {
                Self::Screen(scope) | Self::Overview(scope) | Self::Map(scope) => scope?,
                // A directory can use one organisation stream for all the projects it shows.
                Self::Directory => match filter.scope {
                    Scope::Project(organisation, _) => Scope::Organisation(organisation),
                    scope => scope,
                },
            }
        };
        if filter.scope == Scope::Installation && filter.within(Scope::Installation) {
            return session
                .state()
                .me()
                .is_some_and(|me| me.account.operator)
                .then_some(Scope::Installation);
        }
        if !filter.within(scope) {
            return None;
        }
        if let Scope::Project(organisation, _) = scope {
            if session.state().me().is_some_and(|me| {
                totals && me.account.operator
                    || me
                        .memberships
                        .iter()
                        .any(|member| member.organisation_id == organisation)
            }) {
                return Some(Scope::Organisation(organisation));
            }
        }
        Some(scope)
    }

    fn uses_checkpoint(self) -> bool {
        matches!(self, Self::Overview(_) | Self::Map(_) | Self::Directory)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Status {
    pub visible: bool,
    pub live: bool,
    pub surface_live: bool,
    pub overview_only: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Reason {
    Report,
    Relist,
}

pub(super) type Update = Rc<dyn Fn(Status, Option<Reason>, &mut App)>;

struct Reader {
    filters: Vec<Filter>,
    totals: bool,
    update: Update,
    pending: Option<Reason>,
    status: Status,
    sent: Option<Status>,
}

impl Reader {
    fn listens(&self, scope: Scope, subject: Option<&WatchSubject>) -> bool {
        self.filters.iter().any(|filter| {
            filter.within(scope) && subject.is_none_or(|subject| filter.matches(subject))
        })
    }
}

struct Stream {
    live: bool,
    had_live: bool,
    _task: Task<()>,
}

#[derive(PartialEq, Eq)]
struct Surface {
    follow: Follow,
    reads: HashSet<EntityId>,
}

struct Followers {
    session: Entity<Session>,
    sign_in: Option<(Id, u64)>,
    access: shared_reads::SharedReads,
    surfaces: HashMap<u64, Surface>,
    readers: HashMap<EntityId, Reader>,
    streams: HashMap<Scope, Stream>,
    starting: HashSet<Scope>,
    fallback: Option<Task<()>>,
    batch: Option<Task<()>>,
    _session: Subscription,
}

struct Shared(Entity<Followers>);

impl Global for Shared {}

pub(super) struct Guard {
    pub id: u64,
    followers: WeakEntity<Followers>,
    app: AsyncApp,
}

impl Guard {
    pub(super) fn new(cx: &mut App) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            followers: shared(cx).downgrade(),
            app: cx.to_async(),
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let id = self.id;
        let followers = self.followers.clone();
        self.app
            .spawn(async move |cx| {
                let _ = followers.update(cx, |this, cx| this.hide(id, cx));
            })
            .detach();
    }
}

fn shared(cx: &mut App) -> Entity<Followers> {
    if let Some(Shared(followers)) = cx.try_global::<Shared>() {
        return followers.clone();
    }
    let followers = cx.new(|cx| {
        let session = Session::global(cx);
        Followers {
            sign_in: session.read(cx).confirmed_sign_in(),
            access: session.read(cx).shared_reads.clone(),
            _session: cx.observe(&session, |this: &mut Followers, _, cx| this.sync(cx)),
            session,
            surfaces: HashMap::new(),
            readers: HashMap::new(),
            streams: HashMap::new(),
            starting: HashSet::new(),
            fallback: None,
            batch: None,
        }
    });
    cx.set_global(Shared(followers.clone()));
    followers
}

pub(super) fn shown(id: u64, follow: Follow, reads: HashSet<EntityId>, cx: &mut App) {
    shared(cx).update(cx, |this, cx| {
        let surface = Surface { follow, reads };
        if this.surfaces.get(&id) != Some(&surface) {
            this.surfaces.insert(id, surface);
            this.sync(cx);
        }
    });
}

pub(super) fn register(owner: EntityId, update: Update, cx: &mut App) {
    shared(cx).update(cx, |this, cx| {
        this.readers.insert(
            owner,
            Reader {
                filters: Vec::new(),
                totals: false,
                update,
                pending: None,
                status: Status::default(),
                sent: Some(Status::default()),
            },
        );
        this.sync(cx);
    });
}

pub(super) fn watch(owner: EntityId, filter: Filter, cx: &mut App) {
    shared(cx).update(cx, |this, cx| {
        let reader = this.readers.get_mut(&owner).expect("a registered read");
        reader.filters = vec![filter];
        this.sync(cx);
    });
}

pub(super) fn watch_totals(owner: EntityId, projects: Vec<Scope>, cx: &mut App) {
    shared(cx).update(cx, |this, cx| {
        let Some(reader) = this.readers.get_mut(&owner) else {
            return;
        };
        if reader
            .filters
            .iter()
            .map(|filter| filter.scope)
            .eq(projects.iter().copied())
        {
            return;
        }
        reader.totals = true;
        reader.filters = projects
            .into_iter()
            .map(|scope| Filter {
                scope,
                kinds: &[
                    "project",
                    "project_member",
                    "service",
                    "route",
                    "vm",
                    "volume",
                ],
                id: None,
            })
            .collect();
        this.sync(cx);
    });
}

pub(super) fn release(owner: EntityId, cx: &mut App) {
    if let Some(Shared(followers)) = cx.try_global::<Shared>() {
        followers.clone().update(cx, |this, cx| {
            this.readers.remove(&owner);
            this.sync(cx);
        });
    }
}

pub(super) fn checkpoint(cx: &mut App) {
    if let Some(Shared(followers)) = cx.try_global::<Shared>() {
        followers.clone().update(cx, |this, cx| {
            if !this.starting.is_empty() {
                this.sync(cx);
            }
        });
    }
}

impl Followers {
    fn hide(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.surfaces.remove(&id).is_some() {
            self.sync(cx);
        }
    }

    fn check_sign_in(&mut self, cx: &App) {
        let session = self.session.read(cx);
        let sign_in = session.confirmed_sign_in();
        if sign_in != self.sign_in || !self.access.same_session(&session.shared_reads) {
            self.sign_in = sign_in;
            self.access = session.shared_reads.clone();
            self.streams.clear();
            self.starting.clear();
            self.fallback = None;
            self.batch = None;
            for reader in self.readers.values_mut() {
                reader.pending = None;
            }
        }
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        self.sync_streams(false, cx);
    }

    fn sync_streams(&mut self, allow_fallback: bool, cx: &mut Context<Self>) {
        self.check_sign_in(cx);
        let session = self.session.read(cx);
        if session.epoch().is_none() {
            self.streams.clear();
            self.starting.clear();
            self.fallback = None;
            self.status(cx);
            return;
        }
        let shared_reads = session.shared_reads.clone();
        let mut scopes = BTreeMap::<Scope, Follow>::new();
        for surface in self.surfaces.values() {
            for id in &surface.reads {
                let Some(reader) = self.readers.get(id) else {
                    continue;
                };
                for scope in reader
                    .filters
                    .iter()
                    .filter_map(|filter| surface.follow.for_filter(filter, reader.totals, session))
                {
                    let follow = scopes.entry(scope).or_insert(surface.follow);
                    if *follow == Follow::Directory {
                        *follow = surface.follow;
                    }
                }
            }
        }
        let mut ordered: Vec<_> = scopes.into_iter().collect();
        ordered.sort_by_key(|(scope, follow)| {
            (
                *follow == Follow::Directory,
                !self.streams.contains_key(scope),
                *scope,
            )
        });
        ordered.truncate(MAX_WATCHES);
        let selected: HashSet<_> = ordered.iter().map(|(scope, _)| *scope).collect();
        self.streams.retain(|scope, _| selected.contains(scope));
        self.starting.clear();
        if let Some((client, sign_in)) = session.client.clone().zip(self.sign_in) {
            for (scope, follow) in ordered {
                if self.streams.contains_key(&scope) {
                    continue;
                }
                let cursor = follow
                    .uses_checkpoint()
                    .then(|| shared_reads.checkpoint(scope))
                    .flatten();
                if follow.uses_checkpoint() && cursor.is_none() && !allow_fallback {
                    self.starting.insert(scope);
                } else {
                    let stream = Self::start(client.clone(), scope, sign_in, cursor, cx);
                    self.streams.insert(scope, stream);
                }
            }
        }
        if self.starting.is_empty() {
            self.fallback = None;
        } else if self.fallback.is_none() {
            self.fallback = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(WAIT_FOR_CHECKPOINT).await;
                let _ = this.update(cx, |this, cx| this.sync_streams(true, cx));
            }));
        }
        self.status(cx);
    }

    fn start(
        client: canaveral_sdk::CanaveralClient,
        scope: Scope,
        sign_in: (Id, u64),
        cursor: Option<String>,
        cx: &mut Context<Self>,
    ) -> Stream {
        let (send, mut receive) = mpsc::channel(32);
        let follow = bridge::listen(cx, async move {
            let mut stream = client.watch_resources(scope.sdk(), cursor);
            while let Some(event) = stream.next().await {
                if send.send(event).await.is_err() {
                    break;
                }
            }
        });
        let task = cx.spawn(async move |this, cx| {
            while let Some(event) = receive.recv().await {
                let keep = this.update(cx, |this, cx| {
                    if this.session.read(cx).confirmed_sign_in() != Some(sign_in) {
                        return false;
                    }
                    this.event(scope, event.ok(), cx)
                });
                if !matches!(keep, Ok(true)) {
                    return;
                }
            }
            follow.await;
        });
        Stream {
            live: false,
            had_live: false,
            _task: task,
        }
    }

    fn event(&mut self, scope: Scope, event: Option<WatchEvent>, cx: &mut Context<Self>) -> bool {
        let Some(stream) = self.streams.get_mut(&scope) else {
            return false;
        };
        let relist = matches!(event, Some(WatchEvent::Relist))
            || matches!(event, Some(WatchEvent::Live)) && stream.had_live && !stream.live;
        match event {
            Some(WatchEvent::Live) => {
                stream.live = true;
                stream.had_live = true;
            }
            Some(WatchEvent::Reconnecting | WatchEvent::AccessLost) | None => stream.live = false,
            Some(WatchEvent::Relist) => {}
            Some(WatchEvent::Message(message)) => {
                if let Some(subject) = message.subject {
                    self.session.read(cx).shared_reads.reported(&subject);
                    for reader in self.readers.values_mut() {
                        if reader.listens(scope, Some(&subject)) {
                            reader.pending.get_or_insert(Reason::Report);
                        }
                    }
                }
            }
            Some(WatchEvent::SignedOut) => {
                self.session.update(cx, |session, cx| {
                    session.end_connection(session::Session::Expired, cx);
                });
                return false;
            }
        }
        if relist {
            self.session.read(cx).shared_reads.relist(scope);
            for reader in self.readers.values_mut() {
                if reader.listens(scope, None) {
                    reader.pending = Some(Reason::Relist);
                }
            }
        }
        self.status(cx);
        true
    }

    fn status(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let watching: HashSet<_> = self
            .surfaces
            .iter()
            .filter_map(|(id, surface)| {
                surface
                    .reads
                    .iter()
                    .any(|reader| {
                        self.readers.get(reader).is_some_and(|reader| {
                            reader.filters.iter().any(|filter| {
                                surface
                                    .follow
                                    .for_filter(filter, reader.totals, session)
                                    .and_then(|scope| self.streams.get(&scope))
                                    .is_some_and(|stream| stream.live)
                            })
                        })
                    })
                    .then_some(*id)
            })
            .collect();
        for (id, reader) in &mut self.readers {
            let mut status = Status::default();
            let mut overview_only = true;
            for (surface_id, surface) in self
                .surfaces
                .iter()
                .filter(|(_, surface)| surface.reads.contains(id))
            {
                status.visible = true;
                overview_only &= matches!(surface.follow, Follow::Overview(_));
                status.surface_live |= watching.contains(surface_id);
                let covered = |filter: &Filter| {
                    self.streams
                        .iter()
                        .any(|(scope, stream)| stream.live && filter.within(*scope))
                };
                status.live |= if reader.totals {
                    !reader.filters.is_empty() && reader.filters.iter().all(covered)
                } else {
                    reader.filters.iter().any(covered)
                };
            }
            status.overview_only = status.visible && overview_only;
            reader.status = status;
        }
        self.schedule(cx);
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        if self.batch.is_some() || !self.has_updates() {
            return;
        }
        self.batch = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(more) = this.update(cx, |this, cx| this.deliver(cx)) else {
                    break;
                };
                if !more {
                    break;
                }
                cx.background_executor().timer(BETWEEN_BATCHES).await;
            }
        }));
    }

    fn has_updates(&self) -> bool {
        self.readers.values().any(|reader| {
            reader.sent != Some(reader.status)
                || (reader.pending.is_some() && reader.status.visible)
        })
    }

    fn deliver(&mut self, cx: &mut Context<Self>) -> bool {
        // Only visible readers can start a request. Status changes can also
        // reach hidden readers, to pause their safety timers.
        let mut available = BATCH;
        for reader in self.readers.values_mut() {
            let refresh = if reader.status.visible && available > 0 {
                reader.pending.take()
            } else {
                None
            };
            if refresh.is_some() {
                available -= 1;
            }
            if refresh.is_some() || reader.sent != Some(reader.status) {
                reader.sent = Some(reader.status);
                let update = reader.update.clone();
                let status = reader.status;
                let sign_in = self.sign_in;
                cx.defer(move |cx| {
                    if Session::global(cx).read(cx).confirmed_sign_in() == sign_in {
                        update(status, refresh, cx);
                    }
                });
            }
        }
        let more = self.has_updates();
        if !more {
            self.batch = None;
        }
        more
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_reader_ignores_reports_from_its_neighbours() {
        let organisation = Id::from_u128(1);
        let project = Id::from_u128(2);
        let service = Id::from_u128(3);
        let filter = Filter {
            scope: Scope::Project(organisation, project),
            kinds: &["service"],
            id: Some(service),
        };
        let mut subject = WatchSubject {
            organisation_id: Some(organisation),
            project_id: Some(project),
            kind: "service".into(),
            id: service,
        };
        assert!(filter.matches(&subject));
        subject.project_id = Some(Id::from_u128(4));
        assert!(!filter.matches(&subject));
        subject.project_id = None;
        assert!(filter.matches(&subject));
        subject.id = Id::from_u128(5);
        assert!(!filter.matches(&subject));
    }

    #[test]
    fn an_organisation_watch_covers_only_its_own_projects() {
        let organisation = Id::from_u128(1);
        let project = Scope::Project(organisation, Id::from_u128(2));
        assert!(Scope::Organisation(organisation).covers(project));
        assert!(!Scope::Organisation(Id::from_u128(3)).covers(project));
        assert!(!project.covers(Scope::Organisation(organisation)));
    }

    #[test]
    fn an_installation_watch_only_covers_installation_reads() {
        let organisation = Id::from_u128(1);
        assert!(Scope::Installation.covers(Scope::Installation));
        assert!(!Scope::Installation.covers(Scope::Organisation(organisation)));
        assert!(!Scope::Installation.covers(Scope::Project(organisation, Id::from_u128(2))));
    }
}
