//! The way to a first or another cluster: the choice between creating one and
//! connecting to one, and the form for a connection link.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement as _, Render, Subscription,
    Window, prelude::FluentBuilder as _,
};

use crate::{
    api::Session,
    kit::{self, ButtonKind, ButtonState, Field, Gap, Symbol},
    model::{
        look::Kind,
        session::{LinkKind, LinkReview},
        text::start as text,
    },
};

/// What the person chose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Choice,
    Create,
    Link,
    /// The cluster on this computer, at the address of the command line tool.
    ThisComputer,
}

pub struct StartView {
    session: Entity<Session>,
    page: Page,
    link: Field,
    name: Field,
    /// The person agreed to the link in review, and it is being saved.
    accepting: bool,
    _subscriptions: Vec<Subscription>,
}

impl StartView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let link = Field::new("connection-link", text::LINK, false, window, cx);
        let name = Field::new("cluster-name", text::CLUSTER_NAME, false, window, cx);
        let mut reviewed = false;
        let mut current = session.read(cx).profile().map(str::to_owned);
        let subscriptions = vec![
            link.on_submit(window, cx, |this: &mut Self, _, cx| this.read_link(cx)),
            name.on_submit(window, cx, |this: &mut Self, _, cx| this.accept(cx)),
            cx.observe_in(&session, window, move |this, session, window, cx| {
                let session = session.read(cx);
                let review = session.link_review().cloned();
                let sending = session.attempt().is_sending();
                // Another cluster is in use: the form is done.
                let profile = session.profile().map(str::to_owned);
                if current != profile {
                    // Going to this computer's cluster can be that change.
                    let going = this.page == Page::ThisComputer && session.stands_here();
                    if current.is_some() && !going {
                        this.close(window, cx);
                    }
                    current = profile;
                }
                // So it is when the link led to the cluster in use.
                if this.accepting && !sending {
                    this.accepting = false;
                    if review.is_none() {
                        this.close(window, cx);
                    }
                }
                if let Some(review) = review.as_ref().filter(|_| !reviewed) {
                    this.name.set(&review.name, window, cx);
                    if review.kind == LinkKind::New {
                        this.name.focus(window, cx);
                    }
                }
                reviewed = review.is_some();
                cx.notify();
            }),
        ];
        Self {
            session,
            page: Page::Choice,
            link,
            name,
            accepting: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn page(&self) -> Page {
        self.page
    }

    /// The pasted link, and the person's own name for its cluster.
    pub fn fields(&self) -> [Field; 2] {
        [self.link.clone(), self.name.clone()]
    }

    pub(super) fn go(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.session.update(cx, |session, cx| session.drop_link(cx));
        match page {
            Page::Link => self.link.focus_and_reveal(window, cx),
            Page::ThisComputer => self
                .session
                .update(cx, |session, cx| session.choose_this_computer(cx)),
            Page::Choice | Page::Create => {}
        }
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Choice;
        self.link.clear(window, cx);
        self.name.clear(window, cx);
    }

    fn read_link(&mut self, cx: &mut Context<Self>) {
        let link = self.link.value(cx);
        self.session
            .update(cx, |session, cx| session.read_link(link, cx));
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        let name = self.name.value(cx);
        self.accepting = true;
        self.session
            .update(cx, |session, cx| session.accept_link(name, cx));
    }

    fn to(
        &self,
        id: &'static str,
        label: &'static str,
        page: Page,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        kit::button_of(
            id,
            label,
            ButtonKind::Usual,
            ButtonState::available(
                !self.session.read(cx).attempt().is_sending(),
                "Wait for the connection request to finish.",
            ),
            cx.listener(move |this, _, window, cx| this.go(page, window, cx)),
        )
        .into_any_element()
    }

    /// A way to a cluster, on a card that is one button.
    fn way(
        &self,
        way: &text::Way,
        symbol: Symbol,
        page: Page,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        let sending = self.session.read(cx).attempt().is_sending();
        let open: kit::OnSelect = Rc::new(move |window, cx| {
            let _ = this.update(cx, |this, cx| this.go(page, window, cx));
        });
        let content = vec![
            kit::card_head(symbol, way.title, way.detail, cx).into_any_element(),
            kit::card_text("about", way.about, cx).into_any_element(),
        ];
        let open = (!sending).then_some(open);
        kit::card(way.id, way.title, open, content).into_any_element()
    }

    /// The cards of the ways to another cluster, which come after those of
    /// the saved ones. The cluster on this computer is next to the saved ones,
    /// and last for someone who has no cluster yet.
    pub fn ways(&self, first: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut ways = vec![
            self.way(&text::TO_CREATE, Symbol::Cluster, Page::Create, cx),
            self.way(
                &text::TO_CONNECT,
                Symbol::Kind(Kind::Address),
                Page::Link,
                cx,
            ),
        ];
        if self.offers_this_computer(cx) {
            let here = Symbol::Kind(Kind::Vm);
            let card = self.way(&text::TO_THIS_COMPUTER, here, Page::ThisComputer, cx);
            ways.insert(if first { ways.len() } else { 0 }, card);
        }
        ways
    }

    fn offers_this_computer(&self, cx: &App) -> bool {
        self.page != Page::ThisComputer && self.session.read(cx).offers_this_computer()
    }

    /// What someone sees who has no cluster yet.
    fn choice(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let [title, about] = text::INTRO;
        let intro = if kit::is_low(window, cx) {
            kit::paragraphs("start-intro", vec![title.into(), about.into()], cx).into_any_element()
        } else {
            kit::empty("start-intro", Symbol::Cluster, title, about, None, cx).into_any_element()
        };
        kit::column("getting-started", Gap::Group)
            .child(intro)
            .child(kit::grid(
                "start-choices",
                text::CHOICES,
                self.ways(true, cx),
                kit::GridSize::Standard,
            ))
            .into_any_element()
    }

    /// One step on a card of its own.
    fn step(
        &self,
        id: &'static str,
        way: &text::Way,
        symbol: Symbol,
        content: impl IntoElement,
        cx: &App,
    ) -> AnyElement {
        let content = vec![
            kit::card_head(symbol, way.title, way.detail, cx).into_any_element(),
            content.into_any_element(),
        ];
        kit::form_width(kit::card(id, way.title, None, content)).into_any_element()
    }

    fn create(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut actions = Vec::new();
        if self.offers_this_computer(cx) {
            actions.push(self.to("this-computer", text::THIS_COMPUTER, Page::ThisComputer, cx));
        }
        actions.push(self.to("connect-cluster", text::CONNECT, Page::Link, cx));
        actions.push(self.to("start-back", text::BACK, Page::Choice, cx));
        let content = kit::column("create-cluster", Gap::Group)
            .child(kit::paragraphs("create-steps", text::create_steps(), cx))
            .child(kit::row("create-actions", actions));
        self.step("create", &text::TO_CREATE, Symbol::Cluster, content, cx)
    }

    fn link_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let sending = session.attempt().is_sending();
        let content = match session.link_review().cloned() {
            None => kit::column("connection-link", Gap::Related)
                .child(kit::paragraphs("link-intro", text::link_intro(), cx))
                .child(self.link.render(cx))
                .child(kit::row(
                    "link-actions",
                    vec![
                        kit::button_of(
                            "read-link",
                            if sending {
                                text::LOOKING
                            } else {
                                text::CONTINUE
                            },
                            ButtonKind::Usual,
                            if sending {
                                ButtonState::Busy
                            } else {
                                ButtonState::Ready
                            },
                            cx.listener(|this, _, _, cx| this.read_link(cx)),
                        )
                        .into_any_element(),
                        self.to("start-back", text::BACK, Page::Choice, cx),
                    ],
                ))
                .into_any_element(),
            Some(review) => self.review(&review, sending, cx).into_any_element(),
        };
        let symbol = Symbol::Kind(Kind::Address);
        self.step("link", &text::TO_CONNECT, symbol, content, cx)
    }

    fn review(
        &self,
        review: &LinkReview,
        sending: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let accept = match review.kind {
            LinkKind::New => text::SAVE,
            LinkKind::Saved { .. } => text::OPEN,
            LinkKind::Moved { .. } => text::REPLACE,
        };
        kit::column("review-connection", Gap::Related)
            .child(kit::card_head(
                Symbol::Cluster,
                review.title().to_owned(),
                review.address.clone(),
                cx,
            ))
            .child(kit::paragraphs("link-review", text::review(review), cx))
            .child(kit::announcement(
                "link-review-said",
                text::review(review).join(" "),
            ))
            .when(review.kind == LinkKind::New, |this| {
                this.child(self.name.render(cx))
            })
            .child(kit::row(
                "review-actions",
                vec![
                    kit::button_of(
                        "accept-link",
                        accept,
                        ButtonKind::Usual,
                        if sending {
                            ButtonState::Busy
                        } else {
                            ButtonState::Ready
                        },
                        cx.listener(|this, _, _, cx| this.accept(cx)),
                    )
                    .into_any_element(),
                    self.to("start-back", text::BACK, Page::Link, cx),
                ],
            ))
    }
}

impl Render for StartView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.page {
            Page::Choice | Page::ThisComputer => self.choice(window, cx),
            Page::Create => self.create(cx),
            Page::Link => self.link_form(cx),
        }
    }
}
