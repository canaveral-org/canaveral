//! The way to a first or another cluster: the choice between creating one and
//! connecting to one, and the form for a connection link.

use std::rc::Rc;

use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, App, Context, Div, Entity, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window,
};

use crate::{
    api::Session,
    kit::{self, Field, Symbol},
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
    _subscriptions: Vec<Subscription>,
}

impl StartView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let link = Field::new("connection-link", text::LINK, false, window, cx);
        let name = Field::new("cluster-name", text::CLUSTER_NAME, false, window, cx);
        let mut reviewed = false;
        let mut current = None;
        let subscriptions = vec![
            link.on_submit(window, cx, |this: &mut Self, _, cx| this.read_link(cx)),
            name.on_submit(window, cx, |this: &mut Self, _, cx| this.accept(cx)),
            cx.observe_in(&session, window, move |this, session, window, cx| {
                let session = session.read(cx);
                let review = session.link_review().cloned();
                // Another cluster is in use: the form is done.
                let profile = session.profile().map(str::to_owned);
                if current != profile {
                    if current.is_some() {
                        this.close(window, cx);
                    }
                    current = profile;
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

    fn go(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.session.update(cx, |session, cx| session.drop_link(cx));
        if page == Page::Link {
            self.link.focus(window, cx);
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
        kit::action(
            id,
            label,
            None,
            !self.session.read(cx).attempt().is_sending(),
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
        kit::card(way.id, way.title, (!sending).then_some(open), content, cx).into_any_element()
    }

    fn choice(&self, first: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut ways = vec![
            self.way(&text::TO_CREATE, Symbol::Cluster, Page::Create, cx),
            self.way(
                &text::TO_CONNECT,
                Symbol::Kind(Kind::Address),
                Page::Link,
                cx,
            ),
        ];
        if first {
            let here = Symbol::Kind(Kind::Vm);
            ways.push(self.way(&text::TO_THIS_COMPUTER, here, Page::ThisComputer, cx));
        }
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(first, |this| {
                let [title, about] = text::INTRO;
                this.child(kit::empty(
                    "start-intro",
                    Symbol::Cluster,
                    title,
                    about,
                    None,
                    cx,
                ))
            })
            .child(kit::cards("start-choices", text::CHOICES, ways))
            .into_any_element()
    }

    /// One step on a card of its own.
    fn step(
        &self,
        id: &'static str,
        way: &text::Way,
        symbol: Symbol,
        content: Div,
        cx: &App,
    ) -> AnyElement {
        let content = vec![
            kit::card_head(symbol, way.title, way.detail, cx).into_any_element(),
            content.into_any_element(),
        ];
        div()
            .max_w_128()
            .child(kit::card(id, way.title, None, content, cx))
            .into_any_element()
    }

    fn create(&self, first: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut actions = Vec::new();
        if first {
            actions.push(self.to("this-computer", text::THIS_COMPUTER, Page::ThisComputer, cx));
        }
        actions.push(self.to("connect-cluster", text::CONNECT, Page::Link, cx));
        actions.push(self.to("start-back", text::BACK, Page::Choice, cx));
        let content = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(kit::paragraphs("create-steps", text::create_steps(), cx))
            .child(kit::row("create-actions", actions));
        self.step("create", &text::TO_CREATE, Symbol::Cluster, content, cx)
    }

    fn link_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let sending = session.attempt().is_sending();
        let content = match session.link_review().cloned() {
            None => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kit::paragraphs("link-intro", text::link_intro(), cx))
                .child(self.link.render(cx))
                .child(kit::row(
                    "link-actions",
                    vec![
                        kit::action(
                            "read-link",
                            if sending {
                                text::LOOKING
                            } else {
                                text::CONTINUE
                            },
                            None,
                            !sending,
                            cx.listener(|this, _, _, cx| this.read_link(cx)),
                        )
                        .into_any_element(),
                        self.to("start-back", text::BACK, Page::Choice, cx),
                    ],
                )),
            Some(review) => self.review(&review, sending, cx),
        };
        let symbol = Symbol::Kind(Kind::Address);
        self.step("link", &text::TO_CONNECT, symbol, content, cx)
    }

    fn review(&self, review: &LinkReview, sending: bool, cx: &mut Context<Self>) -> Div {
        let accept = match review.kind {
            LinkKind::New => text::SAVE,
            LinkKind::Saved { .. } => text::OPEN,
            LinkKind::Moved { .. } => text::REPLACE,
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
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
                    kit::action(
                        "accept-link",
                        accept,
                        None,
                        !sending,
                        cx.listener(|this, _, _, cx| this.accept(cx)),
                    )
                    .into_any_element(),
                    self.to("start-back", text::BACK, Page::Link, cx),
                ],
            ))
    }
}

impl Render for StartView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // On the page of this computer the person has chosen already.
        let first = self.page != Page::ThisComputer && self.session.read(cx).needs_a_cluster();
        match self.page {
            Page::Choice | Page::ThisComputer => self.choice(first, cx),
            Page::Create => self.create(first, cx),
            Page::Link => self.link_form(cx),
        }
    }
}
