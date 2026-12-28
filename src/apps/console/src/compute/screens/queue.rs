//! The queue of ephemeral requests. An operator sees how many requests wait
//! in the installation; everyone chooses an organisation and a project and
//! sees its requests as cards, the ones that are over apart, and the policies
//! that bound them, read only: the project's for its admin, the organisation's
//! for an owner of it and the organisation's ceiling for an operator.

use std::rc::Rc;

use canaveral_sdk::types::{
    EphemeralPolicy, EphemeralQueue, EphemeralRequest, EphemeralState, Id, OrganisationRole,
};
use gpui_kit::{
    div, AnyElement, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window,
};

use crate::{
    api::{live, Live, Session},
    kit::{self, OnSelect, Symbol},
    model::{look::Kind, route::Route, text::queue as words},
};

use super::{scope::ProjectChoice, Navigate};

/// What is read for the project chosen.
struct Chosen {
    key: (Id, Id),
    requests: Entity<Live<Vec<EphemeralRequest>>>,
    project_policy: Entity<Live<EphemeralPolicy>>,
    /// For an owner of the organisation.
    organisation_policy: Option<Entity<Live<EphemeralPolicy>>>,
    /// For an operator.
    ceiling: Option<Entity<Live<EphemeralPolicy>>>,
    _observing: Vec<Subscription>,
}

pub struct QueueScreen {
    session: Entity<Session>,
    choice: Entity<ProjectChoice>,
    /// How many requests wait in the installation, for an operator.
    queue: Option<(Entity<Live<EphemeralQueue>>, Subscription)>,
    chosen: Option<Chosen>,
    navigate: Navigate,
    _observing: [Subscription; 2],
}

impl QueueScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let choice = ProjectChoice::shared(cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |this, _, cx| {
                    this.follow(cx);
                    cx.notify();
                }),
                cx.observe(&choice, |this, _, cx| this.follow(cx)),
            ],
            session,
            choice,
            queue: None,
            chosen: None,
            navigate,
        };
        this.follow(cx);
        this
    }

    pub fn choice(&self) -> &Entity<ProjectChoice> {
        &self.choice
    }

    /// How many requests wait in the installation, once an operator is
    /// signed in.
    pub fn queue(&self) -> Option<&Entity<Live<EphemeralQueue>>> {
        self.queue.as_ref().map(|(queue, _)| queue)
    }

    /// The requests of the project chosen.
    pub fn requests(&self) -> Option<&Entity<Live<Vec<EphemeralRequest>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.requests)
    }

    fn operator(&self, cx: &App) -> bool {
        self.session
            .read(cx)
            .state()
            .me()
            .is_some_and(|me| me.account.operator)
    }

    fn owns(&self, organisation: Id, cx: &App) -> bool {
        self.session.read(cx).state().me().is_some_and(|me| {
            me.memberships.iter().any(|membership| {
                membership.organisation_id == organisation
                    && membership.role == OrganisationRole::Owner
            })
        })
    }

    /// Reads what the signed-in account may see: the installation's queue
    /// once an operator is signed in, and what belongs to the project chosen
    /// once it changes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.operator(cx) && self.queue.is_none() {
            let queue = live::ephemeral_queue(cx);
            let observing = cx.observe(&queue, |_, _, cx| cx.notify());
            self.queue = Some((queue, observing));
        }
        // What may be read of a project depends on who asks, so nothing is
        // chosen until that is known.
        if self.session.read(cx).state().me().is_none() {
            return;
        }
        let chosen = self.choice.read(cx).chosen();
        if chosen == self.chosen.as_ref().map(|chosen| chosen.key) {
            return;
        }
        self.chosen = chosen.map(|key @ (organisation, project)| {
            let requests = live::ephemeral_requests(organisation, project, cx);
            let project_policy = live::project_ephemeral_policy(organisation, project, cx);
            let organisation_policy = self
                .owns(organisation, cx)
                .then(|| live::organisation_ephemeral_policy(organisation, cx));
            let ceiling = self
                .operator(cx)
                .then(|| live::organisation_ephemeral_ceiling(organisation, cx));
            let mut observing = vec![
                cx.observe(&requests, |_, _, cx| cx.notify()),
                cx.observe(&project_policy, |_, _, cx| cx.notify()),
            ];
            for policy in organisation_policy.iter().chain(&ceiling) {
                observing.push(cx.observe(policy, |_, _, cx| cx.notify()));
            }
            Chosen {
                key,
                requests,
                project_policy,
                organisation_policy,
                ceiling,
                _observing: observing,
            }
        });
        cx.notify();
    }

    /// How many requests wait in the whole installation, for an operator.
    /// Nobody else can read it.
    fn installation(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (queue, _) = self.queue.as_ref().filter(|_| self.operator(cx))?;
        let reload = queue.clone();
        let content = kit::live(
            "queue-data",
            queue.read(cx).state(),
            kit::LiveText {
                loading: words::QUEUE_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |queue| {
                kit::paragraphs("waiting", vec![words::waiting(queue.waiting)], cx)
                    .into_any_element()
            },
            cx,
        );
        Some(content.into_any_element())
    }

    fn list(&self, chosen: &Chosen, cx: &mut Context<Self>) -> AnyElement {
        let (organisation, project) = chosen.key;
        let reload = chosen.requests.clone();
        let navigate = self.navigate.clone();
        kit::live(
            "requests-data",
            chosen.requests.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into(), words::EMPTY_THEN.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |requests| {
                let (over, open): (Vec<_>, Vec<_>) =
                    requests.iter().partition(|request| words::is_over(request));
                let cards = |requests: Vec<&EphemeralRequest>| {
                    let cards = requests.into_iter().map(|request| {
                        let navigate = navigate.clone();
                        let to = Route::Ephemeral(organisation, project, request.id);
                        card(
                            request,
                            Rc::new(move |window, cx| navigate(to, window, cx)),
                            cx,
                        )
                    });
                    cards.collect::<Vec<_>>()
                };
                let earlier = (!over.is_empty()).then(|| {
                    let cards = kit::cards("earlier-requests", words::EARLIER, cards(over));
                    kit::wide_section("earlier", words::EARLIER, cards, cx)
                });
                let open = if open.is_empty() {
                    let nothing = vec![words::NOTHING_NOW.into()];
                    kit::paragraphs("nothing-now", nothing, cx).into_any_element()
                } else {
                    kit::cards("requests", words::LIST, cards(open)).into_any_element()
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(open)
                    .children(earlier)
                    .into_any_element()
            },
            cx,
        )
        .into_any_element()
    }

    /// What bounds the requests, one card for each policy that they may read.
    fn policies(&self, chosen: &Chosen, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let requests = chosen.requests.read(cx).state();
        let requests = requests.has_answered().then(|| {
            let requests = requests.loaded().map_or(&[][..], Vec::as_slice);
            let waits = |request: &&EphemeralRequest| request.state == EphemeralState::Waiting;
            requests.iter().filter(waits).count()
        });
        let policies = [
            (
                "project-policy",
                words::PROJECT_POLICY,
                Some(&chosen.project_policy),
            ),
            (
                "organisation-policy",
                words::ORGANISATION_POLICY,
                chosen.organisation_policy.as_ref(),
            ),
            ("ceiling", words::CEILING, chosen.ceiling.as_ref()),
        ];
        let mut cards = Vec::new();
        for (id, title, policy) in policies {
            let Some(policy) = policy else {
                continue;
            };
            // How many wait is known of this project alone.
            let is_project = title == words::PROJECT_POLICY;
            let reload = policy.clone();
            let limits = kit::live(
                "policy-data",
                policy.read(cx).state(),
                kit::LiveText {
                    loading: words::POLICY_LOADING,
                    empty: Vec::new(),
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                |policy| limits(policy, is_project.then_some(requests), cx),
                cx,
            )
            .into_any_element();
            let loaded = policy.read(cx).state().loaded().map(words::policy);
            let all = loaded.map(|all| {
                let all = kit::fields("policy-fields", all, cx);
                // Each card keeps whether its own details are open.
                let name = words::technical(title);
                let all = kit::named_technical(id, name, all, window, cx);
                all.into_any_element()
            });
            let head = kit::spoken("title", title, kit::card_title(title));
            let parts = [head.into_any_element(), limits];
            let parts = parts.into_iter().chain(all).collect();
            cards.push(
                kit::card(
                    ElementId::Name(format!("{id}-card").into()),
                    title,
                    None,
                    parts,
                )
                .into_any_element(),
            );
        }
        let content = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(kit::uneven_cards("limits", words::POLICY_SECTION, cards))
            .child(kit::card_text(
                "policy-read-only",
                words::POLICY_READ_ONLY,
                cx,
            ));
        kit::wide_section("policies", words::POLICY_SECTION, content, cx).into_any_element()
    }
}

/// A request by its image, how large it is, how it does and for how long. One
/// that is over has no size any more.
fn card(request: &EphemeralRequest, open: OnSelect, cx: &App) -> AnyElement {
    let (tone, state) = words::standing(request);
    let id = |part: &str| ElementId::Name(format!("{part}-{}", request.id).into());
    let kind = words::kind(&request.spec.kind);
    let head = kit::card_head(Symbol::Kind(Kind::Vm), request.spec.image.clone(), kind, cx);
    let sizes = (!words::is_over(request))
        .then(|| kit::facts(words::sizes(&request.spec.resources), cx).into_any_element());
    let state = div()
        .flex()
        .flex_wrap()
        .justify_between()
        .gap_x_3()
        .gap_y_1()
        .child(kit::status(id("state"), tone, state, cx).wraps())
        // Large text needs more than one line for it.
        .children(words::until(request).map(|until| div().min_w_0().child(kit::quiet(until, cx))));
    let parts = [head.into_any_element()]
        .into_iter()
        .chain(sizes)
        .chain([state.into_any_element()]);
    kit::card(
        id("open"),
        words::card_name(request),
        Some(open),
        parts.collect(),
    )
    .into_any_element()
}

/// What a policy allows. `waiting` is of a project: how many of its requests
/// wait, once that is known.
fn limits(policy: &EphemeralPolicy, waiting: Option<Option<usize>>, cx: &App) -> AnyElement {
    let meter = waiting.map(|waiting| {
        let (value, share) = words::waiting_now(policy, waiting);
        let color = kit::kind_color(Kind::Vm, cx);
        kit::meter("waiting-now", words::WAITING_NOW, value, share, color, cx)
    });
    let at_once = words::at_once(policy, waiting.is_none());
    let said = words::said(&at_once);
    div()
        .flex()
        .flex_col()
        .gap_4()
        .children(meter)
        .child(kit::spoken("at-once", said, kit::facts(at_once, cx)))
        .child(kit::card_text("each", words::each(policy), cx))
        .into_any_element()
}

impl Render for QueueScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let installation = self.installation(cx);
        let chosen = self.chosen.take();
        let project = chosen.as_ref().map(|chosen| {
            let list = self.list(chosen, cx);
            let policies = self.policies(chosen, window, cx);
            (list, policies)
        });
        self.chosen = chosen;
        let mut content = div()
            .flex()
            .flex_col()
            .gap_6()
            .children(installation)
            .children(ProjectChoice::instead(&self.choice, cx));
        if let Some((list, policies)) = project {
            content = content.child(list).child(policies);
        }
        content.into_any_element()
    }
}
