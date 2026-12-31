//! The settings of the cluster, of one machine or of one project, each with
//! its explanation, the value in use, where that comes from and how to go
//! back. Everything here is drawn from the list that the API returns: a new
//! setting shows up without a change to this file.

use std::rc::Rc;

use canaveral_sdk::types::{
    NodeBudgets, Setting, SettingChange, SettingPatch, SettingTakesEffect, SettingValue,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, IntoElement, ParentElement as _,
    Render, ScrollHandle, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, Live, Session, live},
    kit::{self, Symbol},
    model::{
        errors::Wording,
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
        let note = [setting.name.clone(), setting.explanation.clone()];
        let note = note
            .into_iter()
            .chain(
                words::fields(setting, place)
                    .into_iter()
                    .map(|(name, value)| format!("{name}: {value}.")),
            )
            .collect();
        let form = Form {
            note,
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

    fn details(&self, setting: &Setting, window: &mut Window, cx: &mut App) {
        let explanation = setting.explanation.clone();
        let fields = words::fields(setting, self.place);
        let details = cx.new(|_| Details {
            explanation,
            fields,
        });
        kit::open_dialog_with_footer(
            setting.name.clone(),
            details.into(),
            |_| true,
            |_| None,
            Some(ScrollHandle::new()),
            window,
            cx,
        );
    }

    fn row(&self, setting: &Setting, can_change: bool, cx: &Context<Self>) -> kit::SettingRow {
        let id = |part: &str| ElementId::Name(format!("{part}-{}", setting.key).into());
        let action =
            |part: &str, label, call: fn(&mut Self, &Setting, &mut Window, &mut Context<Self>)| {
                let about = setting.clone();
                let this = cx.weak_entity();
                kit::RowAction {
                    id: id(part),
                    label,
                    name: words::action(label, setting),
                    unavailable: None,
                    invoke: Rc::new(move |window, cx| {
                        let _ = this.update(cx, |this, cx| call(this, &about, window, cx));
                    }),
                }
            };
        let budget = match &setting.value {
            SettingValue::NodeBudgets(budgets) => Some(budgets),
            _ => None,
        };
        let value = budget.map_or_else(
            || words::value(&setting.value, &setting.unit),
            |_| "Budget details".into(),
        );
        let details = setting.clone();
        let screen = cx.weak_entity();
        let open = kit::detail_link(
            id("details"),
            value,
            Rc::new(move |window, cx| {
                let _ = screen.update(cx, |this, cx| this.details(&details, window, cx));
            }),
        );
        let mut notes = vec![
            setting.explanation.clone(),
            words::source(setting, self.place),
        ];
        if setting.takes_effect == SettingTakesEffect::NotUsedYet {
            notes.push(words::NOT_USED_YET.into());
        }
        let mut row = kit::SettingRow::with_value(id("setting"), setting.name.clone(), open)
            .note(notes.join(" · "));
        if can_change && !settings::entries(setting, self.place).is_empty() {
            let change = action("change", words::CHANGE, Self::change);
            row = row.action(change.id, change.label, change.invoke);
        }
        if can_change && settings::is_chosen(setting, self.place) {
            row = row.other_actions(vec![action("reset", words::reset(self.place), Self::reset)]);
        }
        if let Some(budget) = budget {
            let totals = crate::model::text::nodes::budget_totals(budget)
                .into_iter()
                .map(|(name, amount)| kit::SettingRow::new(name, name, amount))
                .collect();
            row = row.below(
                kit::column("setting-budget", kit::Gap::Related)
                    .children(budget_sections(budget, cx))
                    .child(kit::setting_rows(
                        "budget-totals",
                        "Budget totals",
                        totals,
                        cx,
                    )),
            );
        }
        row
    }

    fn list(&self, reads: &Reads, cx: &mut Context<Self>) -> AnyElement {
        let can_change = self.can_change(reads, cx);
        let live = reads.settings.clone();
        // A copy, because drawing the rows needs the context too.
        let state = reads.settings.read(cx).state().clone();
        let loaded = state.loaded().map(|settings| {
            let rows: Vec<_> = settings
                .items
                .iter()
                .map(|setting| self.row(setting, can_change, cx))
                .collect();
            (rows, settings.unknown)
        });
        kit::live(
            "adjustable-data",
            &state,
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into()],
            },
            move |_, _, cx| live.update(cx, |live, cx| live.try_again(cx)),
            |_| {
                let (rows, unknown) = loaded.unwrap_or_default();
                kit::column("settings-content", kit::Gap::Group)
                    .child(kit::paragraphs(
                        "adjustable-intro",
                        vec![words::intro(self.place).into()],
                        cx,
                    ))
                    .child(if rows.is_empty() && unknown == 0 {
                        kit::quiet_line("settings-empty", words::EMPTY, cx).into_any_element()
                    } else {
                        kit::setting_rows("settings", words::SECTION, rows, cx).into_any_element()
                    })
                    .children(
                        (unknown > 0)
                            .then(|| kit::page_note("unknown", vec![words::unknown(unknown)], cx)),
                    )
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
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |changes| {
                let rows = changes
                    .iter()
                    .enumerate()
                    .map(|(index, change)| match change {
                        Some(change) => kit::Item::new(
                            index,
                            Symbol::Logs,
                            words::change(change, known),
                            String::new(),
                        )
                        .at(change.changed_at),
                        None => kit::Item::new(
                            index,
                            Symbol::Logs,
                            words::UNREADABLE_CHANGE.into(),
                            String::new(),
                        ),
                    })
                    .collect();
                kit::items("setting-changes", words::HISTORY, rows, cx).into_any_element()
            },
            cx,
        );
        Some(kit::wide_section("setting-history", words::HISTORY, list, cx).into_any_element())
    }
}

pub(super) fn budget_sections(budgets: &NodeBudgets, cx: &App) -> Vec<AnyElement> {
    crate::model::text::nodes::default_budgets(budgets)
        .into_iter()
        .map(|(name, amounts)| {
            let rows = amounts
                .into_iter()
                .map(|(name, amount)| kit::SettingRow::new(name, name, amount))
                .collect();
            kit::wide_section(name, name, kit::setting_rows("amounts", name, rows, cx), cx)
                .into_any_element()
        })
        .collect()
}

struct Details {
    explanation: String,
    fields: Vec<(&'static str, String)>,
}

impl Render for Details {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        kit::column("setting-details", kit::Gap::Group)
            .child(kit::paragraphs(
                "explanation",
                vec![self.explanation.clone()],
                cx,
            ))
            .child(kit::setting_rows(
                "values",
                "Setting limits",
                self.fields
                    .iter()
                    .map(|(name, value)| kit::SettingRow::new(*name, *name, value.clone()))
                    .collect(),
                cx,
            ))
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
        let list = if self.place == SettingsPlace::Cluster {
            list
        } else {
            kit::wide_section("adjustable", words::SECTION, list, cx).into_any_element()
        };
        kit::page("settings-page")
            .child(list)
            .children(history)
            .into_any_element()
    }
}
