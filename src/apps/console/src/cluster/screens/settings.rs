//! The settings of the cluster, of one machine or of one project, each with
//! its explanation, the value in use, where that comes from and how to go
//! back. Everything here is drawn from the list that the API returns: a new
//! setting shows up without a change to this file.

use canaveral_sdk::types::{Setting, SettingChange, SettingPatch};
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, App, Context, ElementId, Entity, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, Session},
    kit::{self, ListRow},
    model::{
        errors::Wording,
        format,
        settings::{self, Settings, SettingsPlace},
        text::{installation, settings as words},
    },
};

use super::change_dialog::{self, Change, ChangeDialog, FieldSpec, Form, Values};

/// The reads, made once someone who may see the settings has them on screen.
struct Reads {
    settings: Entity<Live<Settings>>,
    /// Of the cluster or a project. The history of a machine is in that of
    /// the cluster.
    changes: Option<Entity<Live<Vec<Option<SettingChange>>>>>,
    _observing: Vec<Subscription>,
}

pub struct SettingsScreen {
    session: Entity<Session>,
    place: SettingsPlace,
    reads: Option<Reads>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _session: Subscription,
}

impl SettingsScreen {
    pub fn new(place: SettingsPlace, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let observing = cx.observe(&session, |_, _, cx| cx.notify());
        Self {
            session,
            place,
            reads: None,
            dialog: None,
            _session: observing,
        }
    }

    /// Starts reading once someone is signed in: an operator, except for the
    /// settings of a project. A sign-in of someone else drops what was read.
    /// It runs when this is drawn, so that the part of a machine that is
    /// closed reads nothing.
    fn start(&mut self, cx: &mut Context<Self>) {
        let allowed = match self.session.read(cx).state().me() {
            Some(me) => me.account.operator || matches!(self.place, SettingsPlace::Project(..)),
            None => return,
        };
        if !allowed {
            self.reads = None;
            return;
        }
        if self.reads.is_some() {
            return;
        }
        let settings = live::settings(self.place, cx);
        let changes = match self.place {
            SettingsPlace::Cluster => Some(live::setting_changes(None, cx)),
            SettingsPlace::Machine(_) => None,
            SettingsPlace::Project(organisation, id) => {
                Some(live::setting_changes(Some((organisation, id)), cx))
            }
        };
        let mut observing = vec![cx.observe(&settings, |_, _, cx| cx.notify())];
        if let Some(changes) = &changes {
            observing.push(cx.observe(changes, |_, _, cx| cx.notify()));
        }
        self.reads = Some(Reads {
            settings,
            changes,
            _observing: observing,
        });
    }

    /// The dialog that changes a setting, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Whether this person may change a setting here. Who may read the
    /// history of a project may change its settings too. A history that failed
    /// in another way says nothing about that.
    fn can_change(&self, reads: &Reads, cx: &App) -> bool {
        match (self.place, &reads.changes) {
            (SettingsPlace::Project(..), Some(changes)) => {
                let changes = changes.read(cx);
                !changes.refused() && !changes.state().is_loading()
            }
            _ => true,
        }
    }

    /// Opens a dialog about `setting` that sends what `patch` makes of its
    /// form.
    fn open(
        &mut self,
        setting: &Setting,
        words: (&'static str, &'static str, &'static str),
        fields: Vec<FieldSpec>,
        patch: impl Fn(&Setting, &Values) -> Result<SettingPatch, Wording> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reads) = &self.reads else {
            return;
        };
        let Some(version) = reads
            .settings
            .read(cx)
            .state()
            .loaded()
            .map(|it| it.version)
        else {
            return;
        };
        let (live, changes) = (reads.settings.clone(), reads.changes.clone());
        let (place, about) = (self.place, setting.clone());
        let (title, intro, submit) = words;
        let form = Form {
            note: vec![
                setting.name.clone(),
                setting.explanation.clone(),
                format!("{}: {}.", words::ALLOWED, setting.allowed),
            ],
            ..Form::default()
        };
        let send = Box::new(move |values: &Values, cx: &mut App| {
            let (live, changes) = (live.clone(), changes.clone());
            let reload = move |cx: &mut App| {
                live.update(cx, |live, cx| live.reload(cx));
                if let Some(changes) = &changes {
                    changes.update(cx, |live, cx| live.reload(cx));
                }
            };
            api::change_setting(place, version, patch(&about, values)?, reload, cx)
        });
        let change = Change::new(title, intro, fields, submit, send);
        self.dialog = Some(change_dialog::open_versioned(change, form, window, cx).downgrade());
    }

    /// Opens the dialog that chooses a value for `setting`.
    pub fn change(&mut self, setting: &Setting, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.place;
        let fields = settings::entries(setting, place)
            .into_iter()
            .map(|(id, label, value, group)| match group {
                Some(group) => change_dialog::grouped_field(group, id, label, value),
                None => FieldSpec {
                    id,
                    label,
                    value,
                    kind: Default::default(),
                    secret: false,
                },
            })
            .collect();
        self.open(
            setting,
            (words::CHANGE_TITLE, words::change_intro(place), words::SAVE),
            fields,
            move |setting, values| settings::patch(setting, place, values),
            window,
            cx,
        );
    }

    /// Opens the dialog that goes back to the level above, and in the end to
    /// our default.
    pub fn reset(&mut self, setting: &Setting, window: &mut Window, cx: &mut Context<Self>) {
        let label = words::reset(self.place);
        self.open(
            setting,
            (label, words::reset_intro(self.place), label),
            Vec::new(),
            |setting, _| Ok(settings::reset(setting)),
            window,
            cx,
        );
    }

    fn card(&self, setting: &Setting, can_change: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = |part: &str| ElementId::Name(format!("{part}-{}", setting.key).into());
        let mut actions = Vec::new();
        if can_change && !settings::entries(setting, self.place).is_empty() {
            let about = setting.clone();
            actions.push(
                kit::action(
                    id("change"),
                    words::CHANGE,
                    Some(words::action(words::CHANGE, setting)),
                    true,
                    cx.listener(move |this, _, window, cx| this.change(&about, window, cx)),
                )
                .into_any_element(),
            );
        }
        if can_change && settings::is_chosen(setting, self.place) {
            let label = words::reset(self.place);
            let about = setting.clone();
            actions.push(
                kit::action(
                    id("reset"),
                    label,
                    Some(words::action(label, setting)),
                    true,
                    cx.listener(move |this, _, window, cx| this.reset(&about, window, cx)),
                )
                .into_any_element(),
            );
        }
        let mut parts = vec![
            kit::paragraphs(
                "about",
                vec![setting.name.clone(), setting.explanation.clone()],
                cx,
            )
            .into_any_element(),
            kit::fields("facts", words::fields(setting, self.place), cx).into_any_element(),
        ];
        if !actions.is_empty() {
            parts.push(kit::row("actions", actions).into_any_element());
        }
        kit::card(
            id("setting"),
            SharedString::from(setting.name.clone()),
            None,
            parts,
        )
        .into_any_element()
    }

    fn list(&self, reads: &Reads, cx: &mut Context<Self>) -> AnyElement {
        let can_change = self.can_change(reads, cx);
        let live = reads.settings.clone();
        // A copy, because drawing the cards needs the context too.
        let state = reads.settings.read(cx).state().clone();
        let loaded = state.loaded().map(|settings| {
            let cards: Vec<_> = settings
                .items
                .iter()
                .map(|setting| self.card(setting, can_change, cx))
                .collect();
            (cards, settings.unknown)
        });
        kit::live(
            "adjustable-data",
            &state,
            kit::LiveText {
                loading: words::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| live.update(cx, |live, cx| live.reload(cx)),
            |_| {
                let (cards, unknown) = loaded.unwrap_or_default();
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(kit::paragraphs(
                        "adjustable-intro",
                        vec![words::intro(self.place).into()],
                        cx,
                    ))
                    .children(cards)
                    .when(unknown > 0, |this| {
                        this.child(kit::note("unknown", vec![words::unknown(unknown)], cx))
                    })
                    .into_any_element()
            },
            cx,
        )
        .into_any_element()
    }

    /// Who changed what. Not for someone who may only read the settings.
    fn history(&self, reads: &Reads, cx: &App) -> Option<AnyElement> {
        let changes = reads.changes.as_ref()?;
        if changes.read(cx).refused() {
            return None;
        }
        let known = reads.settings.read(cx).state().loaded();
        let known = known.map_or(&[][..], |settings| &settings.items);
        let reload = changes.clone();
        let list = kit::live(
            "setting-changes-data",
            changes.read(cx).state(),
            kit::LiveText {
                loading: words::HISTORY_LOADING,
                empty: vec![words::HISTORY_EMPTY.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |changes| {
                let rows = changes
                    .iter()
                    .map(|change| {
                        let (main, beside) = match change {
                            Some(change) => (
                                words::change(change, known),
                                format::moment(change.changed_at),
                            ),
                            None => (words::UNREADABLE_CHANGE.into(), String::new()),
                        };
                        ListRow {
                            name: format!("{main}, {beside}"),
                            main,
                            beside,
                            current: false,
                            actions: Vec::new(),
                        }
                    })
                    .collect();
                kit::rows("setting-changes", words::HISTORY, rows, cx).into_any_element()
            },
            cx,
        );
        Some(kit::section("setting-history", words::HISTORY, list, cx).into_any_element())
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        self.start(cx);
        let Some(reads) = &self.reads else {
            return kit::paragraphs("operator-only", installation::operator_only(), cx)
                .into_any_element();
        };
        let list = self.list(reads, cx);
        let history = self.history(reads, cx);
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(kit::section("adjustable", words::SECTION, list, cx))
            .children(history)
            .into_any_element()
    }
}
