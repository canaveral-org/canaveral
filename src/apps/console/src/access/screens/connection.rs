//! The Connection screen: the saved clusters on their cards, with the ways to
//! another one after them. The card of the cluster in use holds its sign-in
//! and setting up an account.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window, prelude::FluentBuilder as _,
};

use crate::{
    api::Session,
    kit::{self, ButtonKind, ButtonState, Field, Gap, Symbol},
    model::{
        errors::Wording,
        forms,
        look::{Kind, Tone},
        session::{self as model, Attempt, ProfileRow},
        text,
    },
    screens::start::{Page, StartView},
    update::panel::UpdatePanel,
};

pub struct ConnectionScreen {
    session: Entity<Session>,
    /// The choice of a first or another cluster.
    start: Entity<StartView>,
    account_id: Field,
    password: Field,
    profile_name: Field,
    address: Field,
    ca_certificate: Field,
    credential: Field,
    display_name: Field,
    new_password: Field,
    repeated: Field,
    /// What a form refused before sending anything. The next attempt clears it.
    refused: Option<Wording>,
    /// Whether the form for a new profile is open.
    adding: bool,
    /// Whether the form for a new account is open.
    setting_up: bool,
    /// The person agreed that signing in replaces the saved cluster whose
    /// profile a setting points elsewhere.
    replacing: bool,
    /// The profile whose removal waits for the person to confirm it.
    removing: Option<String>,
    /// The profile and the address that the forms were filled in for.
    used: Option<(String, String)>,
    /// Whether the sign-in form gets the focus once it is there: the person
    /// chose its cluster.
    to_sign_in: bool,
    this_app: Entity<UpdatePanel>,
    _subscriptions: Vec<Subscription>,
}

/// The profile in use and its address, once they are known.
fn in_use(session: &Session) -> Option<(String, String)> {
    let profile = session.profile()?;
    Some((profile.to_owned(), session.address().to_owned()))
}

impl ConnectionScreen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let field = |id, label, secret, window: &mut Window, cx: &mut Context<Self>| {
            Field::new(id, label, secret, window, cx)
        };
        let account_id = field("account-id", text::ACCOUNT_ID, false, window, cx);
        let password = field("password", text::PASSWORD, true, window, cx);
        let profile_name = field("profile-name", text::PROFILE_NAME, false, window, cx);
        let address = field("address", text::ADDRESS, false, window, cx);
        let ca_certificate = field(
            "ca-certificate",
            text::CA_CERTIFICATE_FILE,
            false,
            window,
            cx,
        );
        let credential = field("setup-credential", text::SETUP_CREDENTIAL, true, window, cx);
        let display_name = field("display-name", text::DISPLAY_NAME, false, window, cx);
        let new_password = field("new-password", text::NEW_PASSWORD, true, window, cx);
        let repeated = field("repeated-password", text::REPEAT_PASSWORD, true, window, cx);
        // Enter submits the form that the field is in.
        let mut subscriptions = vec![cx.observe_in(&session, window, |this, _, window, cx| {
            this.session_changed(window, cx);
        })];
        for field in [&account_id, &password] {
            subscriptions
                .push(field.on_submit(window, cx, |this, window, cx| this.sign_in(window, cx)));
        }
        for field in [&profile_name, &address, &ca_certificate] {
            subscriptions.push(field.on_submit(window, cx, |this, _, cx| this.add_profile(cx)));
        }
        for field in [&credential, &display_name, &new_password, &repeated] {
            subscriptions
                .push(field.on_submit(window, cx, |this, window, cx| this.set_up(window, cx)));
        }
        let start = cx.new(|cx| StartView::new(window, cx));
        let mut page = Page::Choice;
        subscriptions.push(
            cx.observe_in(&start, window, move |this, start, window, cx| {
                let now = start.read(cx).page();
                if page != now {
                    // What a form refused says nothing about the next page.
                    this.refused = None;
                    // The form for an address by hand is done. What was typed there
                    // stays for when it opens again.
                    this.adding &= !matches!(now, Page::Create | Page::Link);
                    this.to_sign_in |= now == Page::ThisComputer;
                    page = now;
                }
                this.focus_sign_in(window, cx);
                cx.notify();
            }),
        );
        // The session can have been read before this screen was there.
        let used = in_use(session.read(cx));
        Self {
            session,
            start,
            account_id,
            password,
            profile_name,
            address,
            ca_certificate,
            credential,
            display_name,
            new_password,
            repeated,
            refused: None,
            adding: false,
            setting_up: false,
            replacing: false,
            removing: None,
            used,
            to_sign_in: false,
            this_app: cx.new(UpdatePanel::new),
            _subscriptions: subscriptions,
        }
    }

    /// The pasted link, and the person's own name for its cluster.
    pub fn link_fields(&self, cx: &App) -> [Field; 2] {
        self.start.read(cx).fields()
    }

    /// The account ID and password of the sign-in form.
    pub fn sign_in_fields(&self) -> [Field; 2] {
        [self.account_id.clone(), self.password.clone()]
    }

    /// The new profile's name, address and certificate authority.
    pub fn profile_fields(&self) -> [Field; 3] {
        [
            self.profile_name.clone(),
            self.address.clone(),
            self.ca_certificate.clone(),
        ]
    }

    /// The setup credential, name, password and its repetition.
    pub fn setup_fields(&self) -> [Field; 4] {
        [
            self.credential.clone(),
            self.display_name.clone(),
            self.new_password.clone(),
            self.repeated.clone(),
        ]
    }

    fn session_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let used = in_use(session);
        let signed_in = session.state().me().is_some();
        // A new profile was saved and is in use: its form is done.
        if self.adding
            && !session.attempt().is_sending()
            && session.profile() == Some(self.profile_name.value(cx).trim())
        {
            self.adding = false;
        }
        if self.used != used {
            // What was typed for one cluster never goes to another.
            for field in self.sign_in_fields().iter().chain(&self.setup_fields()) {
                field.clear(window, cx);
            }
            self.refused = None;
            self.setting_up = false;
            self.replacing = false;
            self.removing = None;
            self.to_sign_in = self.used.is_some();
            self.used = used;
        }
        if signed_in {
            // The next account set up here is another person's.
            self.display_name.clear(window, cx);
            self.setting_up = false;
            self.to_sign_in = false;
        }
        self.focus_sign_in(window, cx);
        cx.notify();
    }

    /// Whether the cluster in use has a card: it was chosen or is saved.
    fn has_place(&self, cx: &App) -> bool {
        !self.session.read(cx).needs_a_cluster() || self.start.read(cx).page() == Page::ThisComputer
    }

    fn focus_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.to_sign_in && self.session.read(cx).state().can_sign_in() {
            self.to_sign_in = false;
            if self.has_place(cx) {
                self.account_id.focus(window, cx);
            }
        }
    }

    /// Signs in with the account ID and password in the form. The password is
    /// cleared at once, whatever happens next.
    pub fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let account_id = forms::account_id(&self.account_id.value(cx));
        let password = self.password.value(cx);
        self.password.clear(window, cx);
        self.refused = None;
        match account_id {
            Ok(account_id) => self.session.update(cx, |session, cx| {
                session.sign_in(account_id, password, cx);
            }),
            Err(wording) => self.refused = Some(wording),
        }
        cx.notify();
    }

    fn add_profile(&mut self, cx: &mut Context<Self>) {
        let [name, address, ca_certificate] = self.profile_fields().map(|field| field.value(cx));
        self.refused = None;
        self.session.update(cx, |session, cx| {
            session.add_profile(name, address, ca_certificate, cx);
        });
        cx.notify();
    }

    /// Sets up an account with the setup form. Its secrets are cleared at
    /// once, whatever happens next.
    pub fn set_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let [credential, display_name, password, repeated] =
            self.setup_fields().map(|field| field.value(cx));
        for field in [&self.credential, &self.new_password, &self.repeated] {
            field.clear(window, cx);
        }
        self.refused = None;
        match forms::new_account(&display_name, &password, &repeated) {
            Ok(()) => self.session.update(cx, |session, cx| {
                session.set_up(credential, display_name, password, cx);
            }),
            Err(wording) => self.refused = Some(wording),
        }
        cx.notify();
    }

    fn problem(&self, cx: &App) -> Option<Wording> {
        self.refused
            .clone()
            .or_else(|| match self.session.read(cx).attempt() {
                Attempt::Failed(wording) => Some(wording.clone()),
                _ => None,
            })
    }

    fn sign_in_form(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let form = kit::column("sign-in-fields", Gap::Related)
            .child(self.account_id.render(cx))
            .child(self.password.render(cx))
            .child(kit::button_of(
                "sign-in",
                if sending {
                    text::SIGNING_IN
                } else {
                    text::SIGN_IN
                },
                ButtonKind::Main,
                if sending {
                    ButtonState::Busy
                } else {
                    ButtonState::Ready
                },
                cx.listener(|this, _, window, cx| this.sign_in(window, cx)),
            ));
        let title = text::sign_in_to(self.session.read(cx).title());
        kit::wide_section("sign-in-form", title, form, cx).into_any_element()
    }

    /// The saved clusters, the one in use if it is not saved, and the ways to
    /// another one.
    fn clusters(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let rows = session.profiles().to_vec();
        let uses_profiles = session.uses_profiles();
        let open = self.has_place(cx) && session.state().me().is_none();
        let mut cards = Vec::new();
        if self.has_place(cx) && !rows.iter().any(|row| row.current) {
            cards.push(self.unsaved_card(sending, cx));
        }
        for (index, row) in rows.iter().enumerate() {
            cards.push(self.profile_card(index, row, sending, cx));
        }
        if uses_profiles {
            let ways = self.start.update(cx, |start, cx| start.ways(false, cx));
            cards.extend(ways);
        }
        // A form makes its card much taller than the others.
        if open || self.removing.is_some() {
            kit::grid(
                "clusters",
                text::PROFILES_SECTION,
                cards,
                kit::GridSize::Forms,
            )
            .into_any_element()
        } else {
            kit::grid(
                "clusters",
                text::PROFILES_SECTION,
                cards,
                kit::GridSize::Standard,
            )
            .into_any_element()
        }
    }

    pub(crate) fn connect_another(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.read(cx).attempt().is_sending() {
            return;
        }
        self.adding = false;
        self.setting_up = false;
        self.removing = None;
        self.start
            .update(cx, |start, cx| start.go(Page::Link, window, cx));
        cx.notify();
    }

    fn add_by_hand(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.read(cx).attempt().is_sending() {
            return;
        }
        self.adding = true;
        self.setting_up = false;
        self.removing = None;
        self.profile_name.focus_and_reveal(window, cx);
        cx.notify();
    }

    /// Saving a cluster by its address, for someone without a link.
    fn by_hand(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        if !self.adding {
            return kit::button_of(
                "add-profile",
                text::ADD_PROFILE,
                ButtonKind::Usual,
                ButtonState::Ready,
                cx.listener(|this, _, window, cx| this.add_by_hand(window, cx)),
            )
            .into_any_element();
        }
        let form = kit::column("add-connection", Gap::Related)
            .children(self.profile_fields().map(|field| field.render(cx)))
            .child(kit::row(
                "add-actions",
                vec![
                    kit::button_of(
                        "save-profile",
                        text::SAVE_PROFILE,
                        ButtonKind::Usual,
                        if sending {
                            ButtonState::Busy
                        } else {
                            ButtonState::Ready
                        },
                        cx.listener(|this, _, _, cx| this.add_profile(cx)),
                    )
                    .into_any_element(),
                    kit::button_of(
                        "cancel-profile",
                        text::CANCEL,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(|this, _, _, cx| {
                            this.adding = false;
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                ],
            ));
        kit::section("by-hand", text::ADD_PROFILE, form, cx).into_any_element()
    }

    /// The cluster in use while nothing is saved for it here.
    fn unsaved_card(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let title = session.title().to_owned();
        let address = match session.address() {
            "" => text::ADDRESS_LOST.to_owned(),
            address => address.to_owned(),
        };
        let signed_in = session.state().me().is_some();
        let name = format!("{title}, {address}");
        let mut content =
            vec![kit::card_head(Symbol::Cluster, title, address, cx).into_any_element()];
        if signed_in {
            content.push(kit::status("state", Tone::Active, text::IN_USE, cx).into_any_element());
        } else {
            content.extend(self.way_in(sending, cx));
        }
        kit::card("place", name, None, content).into_any_element()
    }

    /// What the card of the cluster in use holds while nobody is signed in to
    /// it: why, and the way in.
    fn way_in(&self, sending: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let session = self.session.read(cx);
        let state = session.state().clone();
        let said = text::connection(&state, session.title(), session.profile());
        let can_sign_in = state.can_sign_in();
        // Changes by the command line tool are noticed where profiles are.
        let can_retry = state.can_retry() && !(can_sign_in && session.uses_profiles());
        let said = if can_sign_in {
            kit::card_text("connection", said.join(" "), cx).into_any_element()
        } else {
            kit::paragraphs("connection", said, cx).into_any_element()
        };
        let mut content = vec![said];
        let replaced = session
            .replaced()
            .filter(|_| can_sign_in && !self.replacing);
        if let Some(replaced) = replaced {
            let said = text::replaced(replaced);
            content.push(kit::paragraphs("replaced", said, cx).into_any_element());
            content.push(
                kit::button_of(
                    "replace-saved",
                    text::REPLACE_SAVED,
                    ButtonKind::Usual,
                    ButtonState::available(!sending, "Wait for the connection request to finish."),
                    cx.listener(|this, _, window, cx| {
                        this.replacing = true;
                        this.account_id.focus(window, cx);
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
        } else if can_sign_in && self.setting_up {
            content.push(self.setup_form(sending, cx));
        } else if can_sign_in {
            content.push(self.sign_in_form(sending, cx));
            // Someone whose session ended has an account.
            if state != model::Session::Expired {
                content.push(
                    kit::button_of(
                        "open-setup",
                        text::SETUP_SECTION,
                        ButtonKind::Usual,
                        ButtonState::available(
                            !sending,
                            "Wait for the connection request to finish.",
                        ),
                        cx.listener(|this, _, window, cx| {
                            this.setting_up = true;
                            this.adding = false;
                            this.removing = None;
                            this.credential.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                );
            }
        }
        if can_retry {
            content.push(
                kit::button_of(
                    "try-again",
                    text::TRY_AGAIN,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, _, cx| {
                        this.session
                            .update(cx, |session, cx| session.retry_connection(cx));
                    }),
                )
                .into_any_element(),
            );
        }
        content
    }

    /// A saved cluster: where it is, whether the person is signed in to it, and
    /// what can be done with it here.
    fn profile_card(
        &self,
        index: usize,
        row: &ProfileRow,
        sending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let signed_in = self.session.read(cx).state().me().is_some();
        let this = cx.entity().downgrade();
        let removing = row.name.clone();
        let remove: kit::OnSelect = Rc::new(move |_, cx| {
            let _ = this.update(cx, |this, cx| {
                this.removing = Some(removing.clone());
                // One question or form at a time, so there is one Cancel.
                this.adding = false;
                this.setting_up = false;
                cx.notify();
            });
        });
        let head = kit::line("profile-heading", Gap::Small)
            .items_start()
            .justify_between()
            .child(kit::card_head(
                Symbol::Cluster,
                row.title().to_owned(),
                row.address.clone(),
                cx,
            ))
            .child(kit::more(
                ("more", index),
                text::more_about(row.title()),
                !sending,
                vec![(text::REMOVE_FROM_HERE.into(), remove)],
            ));
        let mut content = vec![head.into_any_element()];
        if self.removing.as_ref() == Some(&row.name) {
            content.push(self.confirm(row, sending, cx));
        } else if row.current && !signed_in {
            content.extend(self.way_in(sending, cx));
        } else {
            let tone = if row.signed_in {
                Tone::Active
            } else {
                Tone::Idle
            };
            content
                .push(kit::status("state", tone, text::profile_state(row), cx).into_any_element());
        }
        if !row.current && self.removing.as_ref() != Some(&row.name) {
            let name = row.name.clone();
            content.push(
                kit::button_of(
                    ("use", index),
                    text::USE,
                    ButtonKind::Main,
                    ButtonState::available(!sending, "Wait for the connection request to finish."),
                    cx.listener(move |this, _, _, cx| {
                        this.removing = None;
                        this.session
                            .update(cx, |session, cx| session.choose_profile(&name, cx));
                    }),
                )
                .named(text::use_profile(row.title()))
                .into_any_element(),
            );
        }
        kit::card(("profile", index), text::profile_row(row), None, content).into_any_element()
    }

    /// The question before a cluster is removed, on its card.
    fn confirm(&self, row: &ProfileRow, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let name = row.name.clone();
        kit::column("remove-connection", Gap::Related)
            .child(kit::paragraphs("confirm", text::confirm_removal(row), cx))
            .child(kit::announcement(
                "confirm-said",
                text::confirm_removal(row).join(" "),
            ))
            .child(kit::row(
                "confirm-actions",
                vec![
                    kit::button_of(
                        "confirm-remove",
                        text::REMOVE,
                        ButtonKind::Usual,
                        if sending {
                            ButtonState::Busy
                        } else {
                            ButtonState::Ready
                        },
                        cx.listener(move |this, _, _, cx| {
                            this.removing = None;
                            this.session
                                .update(cx, |session, cx| session.remove_profile(&name, cx));
                        }),
                    )
                    .named(text::remove_profile(row.title()))
                    .into_any_element(),
                    kit::button_of(
                        "cancel-remove",
                        text::CANCEL,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(|this, _, _, cx| {
                            this.removing = None;
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                ],
            ))
            .into_any_element()
    }

    /// Making a link to the cluster in use.
    fn invite(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let content = match self.session.read(cx).made_link() {
            None => kit::column("create-connection-link", Gap::Related)
                .child(kit::paragraphs(
                    "invite-intro",
                    text::start::invite_intro(),
                    cx,
                ))
                .child(kit::button_of(
                    "make-link",
                    if sending {
                        text::start::MAKING_LINK
                    } else {
                        text::start::MAKE_LINK
                    },
                    ButtonKind::Usual,
                    if sending {
                        ButtonState::Busy
                    } else {
                        ButtonState::Ready
                    },
                    cx.listener(|this, _, _, cx| {
                        this.session.update(cx, |session, cx| session.make_link(cx));
                    }),
                )),
            Some(link) => {
                let said = text::start::made_link(&link.name);
                let link = link.link.clone();
                kit::column("connection-link-result", Gap::Related)
                    .child(kit::paragraphs("made-link", said.clone(), cx))
                    .child(kit::announcement("made-link-said", said.join(" ")))
                    .child(kit::button_of(
                        "copy-link",
                        text::start::COPY_LINK,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        move |_, _, cx| kit::copy(&link, cx),
                    ))
            }
        };
        let head = kit::card_head(
            Symbol::Kind(Kind::Address),
            text::start::INVITE_SECTION,
            text::start::INVITE_DETAIL,
            cx,
        );
        let content = vec![head.into_any_element(), content.into_any_element()];
        kit::form_width(kit::card(
            "invite",
            text::start::INVITE_SECTION,
            None,
            content,
        ))
        .into_any_element()
    }

    fn setup_form(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let form = kit::column("setup-fields", Gap::Related)
            .child(kit::paragraphs(
                "setup-intro",
                vec![text::SETUP_INTRO.into()],
                cx,
            ))
            .children(self.setup_fields().map(|field| field.render(cx)))
            .child(kit::row(
                "setup-actions",
                vec![
                    kit::button_of(
                        "set-up",
                        text::SET_UP,
                        ButtonKind::Main,
                        if sending {
                            ButtonState::Busy
                        } else {
                            ButtonState::Ready
                        },
                        cx.listener(|this, _, window, cx| this.set_up(window, cx)),
                    )
                    .into_any_element(),
                    kit::button_of(
                        "cancel-setup",
                        text::CANCEL,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(|this, _, _, cx| {
                            this.setting_up = false;
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                ],
            ));
        kit::wide_section("setup", text::SETUP_SECTION, form, cx).into_any_element()
    }

    /// Who is signed in to which cluster, with signing out and a link for
    /// someone else.
    fn signed_in(&self, sending: bool, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let said = text::connection(session.state(), session.title(), session.profile());
        let difference = session
            .compatibility()
            .map(text::compatibility::difference)
            .unwrap_or_default();
        kit::page("signed-in-connection")
            .child(kit::paragraphs("connection", said, cx))
            .when(!difference.is_empty(), |this| {
                this.child(kit::paragraphs("other-version", difference, cx))
            })
            .child(kit::button_of(
                "sign-out",
                if sending {
                    text::SIGNING_OUT
                } else {
                    text::SIGN_OUT
                },
                ButtonKind::Usual,
                ButtonState::available(!sending, "Wait for the connection request to finish."),
                cx.listener(|this, _, _, cx| {
                    this.session.update(cx, |session, cx| session.sign_out(cx));
                }),
            ))
            .child(self.invite(sending, cx))
            .into_any_element()
    }
}

impl Render for ConnectionScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let sending = session.attempt().is_sending();
        let signed_in = session.state().me().is_some();
        let uses_profiles = session.uses_profiles();
        let new_account = session.new_account();
        // Which cluster it will be is not known before the first reading.
        let starting =
            *session.state() == model::Session::Connecting && session.profile().is_none();
        let first = session.profiles().is_empty() && !self.has_place(cx);
        let page = self.start.read(cx).page();
        let problem = self.problem(cx);
        let problem = problem.map(|wording| kit::problem("problem", &wording, cx));
        let screen = kit::page("connection-settings").children(problem);
        if starting {
            let connecting = vec![text::CONNECTING.into()];
            return screen.child(kit::paragraphs("connection", connecting, cx));
        }
        let step = matches!(page, Page::Create | Page::Link);
        let adding = uses_profiles && self.adding;
        if step || (first && !adding) {
            return screen
                .child(self.start.clone())
                .when(!step, |this| this.child(self.this_app.clone()));
        }
        screen
            .when_some(new_account, |this, account_id| {
                this.child(kit::paragraphs(
                    "new-account",
                    text::new_account(&account_id),
                    cx,
                ))
            })
            .when(signed_in, |this| this.child(self.signed_in(sending, cx)))
            .child(self.clusters(sending, cx))
            .when(uses_profiles, |this| this.child(self.by_hand(sending, cx)))
            .child(self.this_app.clone())
    }
}
