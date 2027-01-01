//! One project, reached from the Projects screen: its details, rename and
//! deletion, who has access to it and in which role, and its keys.

use std::rc::Rc;

use canaveral_sdk::types::{
    GrantCandidate, Id, KeyAction, Project, ProjectKey, ProjectMember, ProjectRole,
    ProjectRoleChange,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, IntoElement, ParentElement as _,
    Render, ScrollHandle, Subscription, TestSupportExt as _, WeakEntity, Window,
};

use crate::{
    api::{self, Live, Session, live},
    kit::{self, ButtonKind, ButtonState, Symbol},
    model::{
        errors::{self, Wording},
        format,
        route::Route,
        settings::SettingsPlace,
        text,
        text::projects as words,
    },
};

use super::{
    Navigate,
    change_dialog::{
        self, Change, ChangeDialog, CheckSpec, ChoiceSpec, Done, FieldSpec, Form, Values,
    },
    settings::SettingsScreen,
};

pub struct ProjectScreen {
    organisation: Id,
    id: Id,
    session: Entity<Session>,
    project: Entity<Live<Project>>,
    members: Entity<Live<Vec<ProjectMember>>>,
    candidates: Entity<Live<Vec<GrantCandidate>>>,
    history: Option<RoleHistory>,
    keys: Entity<Live<Vec<ProjectKey>>>,
    settings: Entity<SettingsScreen>,
    /// The key whose details are open.
    key: Option<(Id, Entity<Live<ProjectKey>>, Subscription)>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    scroll: ScrollHandle,
    _observing: [Subscription; 5],
}

struct RoleHistory {
    changes: Entity<Live<Vec<ProjectRoleChange>>>,
    _observing: Subscription,
}

/// Opens a dialog about one person's access.
type MemberDialog =
    fn(&mut ProjectScreen, &ProjectMember, &mut Window, &mut Context<ProjectScreen>);

impl ProjectScreen {
    pub fn new(organisation: Id, id: Id, navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let project = live::project(organisation, id, cx);
        let members = live::project_members(organisation, id, cx);
        let candidates = live::grant_candidates(organisation, id, cx);
        let keys = live::project_keys(organisation, id, cx);
        let place = SettingsPlace::Project(organisation, id);
        let settings = cx.new(|cx| SettingsScreen::new(place, cx));
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&project, |_, _, cx| cx.notify()),
                cx.observe(&members, |screen, _, cx| screen.members_updated(cx)),
                cx.observe(&candidates, |_, _, cx| cx.notify()),
                cx.observe(&keys, |_, _, cx| cx.notify()),
            ],
            organisation,
            id,
            session,
            project,
            members,
            candidates,
            history: None,
            settings,
            keys,
            key: None,
            navigate,
            dialog: None,
            scroll: ScrollHandle::new(),
        }
    }

    pub fn project(&self) -> &Entity<Live<Project>> {
        &self.project
    }

    pub fn members(&self) -> &Entity<Live<Vec<ProjectMember>>> {
        &self.members
    }

    /// What can differ in this project.
    pub fn settings(&self) -> &Entity<SettingsScreen> {
        &self.settings
    }

    pub fn keys(&self) -> &Entity<Live<Vec<ProjectKey>>> {
        &self.keys
    }

    /// The details of the key that are open.
    pub fn key(&self) -> Option<&Entity<Live<ProjectKey>>> {
        self.key.as_ref().map(|(_, key, _)| key)
    }

    /// The dialog that changes something, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    fn open(
        &mut self,
        change: Change,
        form: Form,
        on_done: Option<Done>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let dialog = change_dialog::open_form(change, form, on_done, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Reads the project again, and the list it is in.
    fn reload_project(&self) -> Rc<dyn Fn(&mut App)> {
        let (organisation, project) = (self.organisation, self.project.clone());
        Rc::new(move |cx| {
            project.update(cx, |live, cx| live.reload(cx));
            live::reload_projects(organisation, cx);
        })
    }

    fn members_updated(&mut self, cx: &mut Context<Self>) {
        if self.members.read(cx).state().has_answered() && self.history.is_none() {
            let changes = live::project_role_changes(self.organisation, self.id, cx);
            let observing = cx.observe(&changes, |_, _, cx| cx.notify());
            self.history = Some(RoleHistory {
                changes,
                _observing: observing,
            });
        }
        cx.notify();
    }

    /// Reads again who has access, and who can get it.
    fn reload_access(&self) -> Rc<dyn Fn(&mut App)> {
        let (members, candidates) = (self.members.clone(), self.candidates.clone());
        let history = self.history.as_ref().map(|history| history.changes.clone());
        Rc::new(move |cx| {
            members.update(cx, |live, cx| live.reload(cx));
            candidates.update(cx, |live, cx| live.reload(cx));
            if let Some(history) = &history {
                history.update(cx, |live, cx| live.reload(cx));
            }
        })
    }

    /// Reads the keys again.
    fn reload_keys(&self) -> Rc<dyn Fn(&mut App)> {
        let keys = self.keys.clone();
        Rc::new(move |cx| keys.update(cx, |live, cx| live.reload(cx)))
    }

    /// The project's version, once it has been read.
    fn version(&self, cx: &App) -> Option<(String, u64)> {
        let project = self.project.read(cx).state().loaded()?;
        Some((project.name.clone(), project.version))
    }

    /// Opens the dialog that renames the project.
    pub fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, version)) = self.version(cx) else {
            return;
        };
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_project());
        let change = Change::new(
            words::RENAME,
            words::RENAME_INTRO,
            vec![FieldSpec {
                id: "project-name",
                label: text::NAME,
                kind: Default::default(),
                secret: false,
                value: name,
            }],
            words::SAVE,
            Box::new(move |values, cx| {
                let reload = reload.clone();
                api::rename_project(
                    organisation,
                    id,
                    version,
                    &values.text[0],
                    move |cx| reload(cx),
                    cx,
                )
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that deletes the project. Once it is done, the
    /// Console goes back to the projects.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, version)) = self.version(cx) else {
            return;
        };
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_project());
        let navigate = self.navigate.clone();
        let mut form = Form::default();
        let change = Change {
            describe: errors::describe_project_deletion,
            ..Change::new(
                words::DELETE_TITLE,
                words::DELETE_INTRO,
                Vec::new(),
                words::DELETE_SUBMIT,
                Box::new(move |_, cx| {
                    let reload = reload.clone();
                    api::delete_project(organisation, id, version, move |cx| reload(cx), cx)
                }),
            )
            .losing_data(
                kit::Removal {
                    name,
                    lost: words::DELETE_LOST.into(),
                    kept: Some(words::DELETE_KEPT),
                },
                &mut form,
            )
        };
        let back: Done = Box::new(move |window, cx| navigate(Route::Projects, window, cx));
        self.open(change, form, Some(back), window, cx);
    }

    /// The members of the organisation who have no access yet, once they are
    /// read. The installation also offers people who have.
    fn without_access(&self, cx: &App) -> Option<Vec<GrantCandidate>> {
        let mut candidates = self.candidates.read(cx).state().loaded()?.clone();
        if let Some(members) = self.members.read(cx).state().loaded() {
            candidates.retain(|candidate| {
                !members
                    .iter()
                    .any(|member| member.organisation_member_id == candidate.membership_id)
            });
        }
        Some(candidates)
    }

    /// Opens the dialog that gives a member of the organisation access.
    pub fn grant(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(candidates) = self.without_access(cx) else {
            return;
        };
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_access());
        let ids: Vec<_> = candidates
            .iter()
            .map(|candidate| candidate.membership_id)
            .collect();
        let form = Form {
            choices: vec![
                ChoiceSpec {
                    id: "grant-candidate",
                    name: words::MEMBER,
                    options: candidates
                        .iter()
                        .map(|candidate| {
                            (
                                format!("candidate-{}", candidate.membership_id),
                                words::candidate(candidate),
                            )
                        })
                        .collect(),
                    selected: None,
                },
                role_choice(None),
            ],
            choice_help: Some(role_help),
            ..Form::default()
        };
        let change = Change::new(
            words::GRANT,
            words::ROLE_INTRO,
            Vec::new(),
            words::GRANT,
            Box::new(move |values, cx| {
                let member = values.choices[0]
                    .and_then(|index| ids.get(index).copied())
                    .ok_or(errors::CHOICE_MISSING)?;
                let role = chosen_role(values, 1)?;
                let reload = reload.clone();
                api::grant_access(organisation, id, member, role, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that changes someone's role in the project.
    pub fn change_role(
        &mut self,
        member: &ProjectMember,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_access());
        let (member_id, version) = (member.id, member.version);
        let current = words::ASSIGNABLE_ROLES
            .iter()
            .position(|role| *role == member.role);
        let change = Change {
            describe: errors::describe_project_access_change,
            ..Change::new(
                words::CHANGE_ROLE,
                words::ROLE_INTRO,
                Vec::new(),
                words::SAVE,
                Box::new(move |values, cx| {
                    let role = chosen_role(values, 0)?;
                    let reload = reload.clone();
                    api::change_access_role(
                        organisation,
                        id,
                        member_id,
                        version,
                        role,
                        move |cx| reload(cx),
                        cx,
                    )
                }),
            )
        };
        let form = Form {
            note: vec![member.display_name.clone()],
            choices: vec![role_choice(current)],
            choice_help: Some(role_help),
            ..Form::default()
        };
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that takes someone's access away.
    pub fn remove(&mut self, member: &ProjectMember, window: &mut Window, cx: &mut Context<Self>) {
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_access());
        let (member_id, version) = (member.id, member.version);
        let change = Change {
            describe: errors::describe_project_access_change,
            ..Change::new(
                words::REMOVE_TITLE,
                "",
                Vec::new(),
                words::REMOVE_SUBMIT,
                Box::new(move |_, cx| {
                    let reload = reload.clone();
                    api::remove_access(
                        organisation,
                        id,
                        member_id,
                        version,
                        move |cx| reload(cx),
                        cx,
                    )
                }),
            )
        };
        let form = Form {
            note: vec![member.display_name.clone()],
            ..Form::default()
        }
        .with_consequences(words::REMOVE_INTRO, words::REMOVE_KEPT);
        self.open(change, form, None, window, cx);
        change_dialog::destructive(&self.dialog, cx);
    }

    /// Opens the dialog that creates a key, which shows it once after the
    /// installation has registered it.
    pub fn new_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_keys());
        let form = Form {
            checks: (
                words::KEY_ACTIONS,
                words::ACTIONS
                    .iter()
                    .zip([
                        "key-may-read",
                        "key-may-use-ephemeral",
                        "key-may-write-permanent",
                        "key-may-connect",
                    ])
                    .map(|(action, id)| CheckSpec {
                        id: id.into(),
                        label: words::action(action).into(),
                        checked: false,
                    })
                    .collect(),
            ),
            ..Form::default()
        };
        let (send, shown) = change_dialog::revealing(words::KEY_SHOWN, move |values, cx| {
            let actions: Vec<KeyAction> = words::ACTIONS
                .iter()
                .zip(&values.checks)
                .filter(|(_, checked)| **checked)
                .map(|(action, _)| action.clone())
                .collect();
            if actions.is_empty() {
                return Err(errors::KEY_ACTION_MISSING);
            }
            let reload = reload.clone();
            api::create_key(
                organisation,
                id,
                &values.text[0],
                actions,
                move |cx| reload(cx),
                cx,
            )
        });
        let change = Change::new(
            words::NEW_KEY,
            words::NEW_KEY_INTRO,
            vec![FieldSpec {
                id: "key-name",
                label: words::KEY_NAME,
                kind: Default::default(),
                secret: false,
                value: String::new(),
            }],
            words::KEY_CREATE,
            send,
        );
        self.open(change, form, Some(shown), window, cx);
    }

    /// Opens the dialog that revokes a key, which says that programs using
    /// it stop working.
    pub fn revoke(&mut self, key: &ProjectKey, window: &mut Window, cx: &mut Context<Self>) {
        let (organisation, id, reload) = (self.organisation, self.id, self.reload_keys());
        let (key_id, version) = (key.id, key.version);
        let shown = self
            .key
            .as_ref()
            .filter(|(kept, ..)| *kept == key_id)
            .map(|(_, live, _)| live.clone());
        let change = Change::new(
            words::REVOKE_TITLE,
            "",
            Vec::new(),
            words::REVOKE_SUBMIT,
            Box::new(move |_, cx| {
                let (reload, shown) = (reload.clone(), shown.clone());
                api::revoke_key(
                    organisation,
                    id,
                    key_id,
                    version,
                    move |cx| {
                        reload(cx);
                        if let Some(shown) = &shown {
                            shown.update(cx, |live, cx| live.reload(cx));
                        }
                    },
                    cx,
                )
            }),
        );
        let form = Form::default().with_consequences(words::REVOKE_INTRO, words::REVOKE_KEPT);
        self.open(change, form, None, window, cx);
        change_dialog::takes_away(&self.dialog, key.name.clone(), cx);
    }

    /// Opens the details of a key, or closes them again: `getProjectKey`.
    pub fn show_key(&mut self, key: Id, cx: &mut Context<Self>) {
        if self.key.as_ref().is_some_and(|(kept, ..)| *kept == key) {
            self.key = None;
            cx.notify();
            return;
        }
        let live = live::project_key(self.organisation, self.id, key, cx);
        let observing = cx.observe(&live, |_, _, cx| cx.notify());
        self.key = Some((key, live, observing));
        cx.notify();
    }

    fn overview(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let project = self.project.clone();
        // Of how many it tells once they have been read.
        let members = self.members.read(cx).state().items().map(<[_]>::len);
        let keys = self.keys.read(cx).state().items().map(<[_]>::len);
        let counts = [(words::PEOPLE, members), (words::KEYS_SECTION, keys)];
        kit::live(
            "project-data",
            self.project.read(cx).state(),
            kit::LiveText {
                loading: words::PROJECT_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| project.update(cx, |live, cx| live.try_again(cx)),
            |project| {
                let made = text::made(project.created_at);
                let about = vec![
                    kit::spoken("made", made.clone(), kit::quiet(made, cx)).into_any_element(),
                ];
                let counts = counts.into_iter();
                let counts = counts.filter_map(|(name, count)| Some((name, count?.to_string())));
                let actions = vec![
                    kit::button_of(
                        "rename-project",
                        words::RENAME,
                        ButtonKind::Usual,
                        ButtonState::Ready,
                        cx.listener(|this, _, window, cx| this.rename(window, cx)),
                    )
                    .into_any_element(),
                ];
                kit::overview(
                    "project",
                    Symbol::Projects,
                    project.name.clone(),
                    about,
                    counts.collect(),
                    actions,
                    cx,
                )
                .into_any_element()
            },
            cx,
        )
        .into_any_element()
    }

    fn technical(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let project = self.project.read(cx).state().loaded()?;
        let fields = vec![
            (words::PROJECT_ID, project.id.to_string()),
            (
                words::ORGANISATION_ID,
                project.project.organisation_id.to_string(),
            ),
        ];
        let fields = kit::fields("project-fields", fields, cx);
        Some(kit::technical("project-technical", fields, window, cx).into_any_element())
    }

    fn access(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let members = self.members.clone();
        let this = cx.entity().downgrade();
        let list = kit::live(
            "grants-data",
            self.members.read(cx).state(),
            kit::LiveText {
                loading: words::GRANTS_LOADING,
                empty: vec![words::GRANTS_EMPTY.into()],
            },
            move |_, _, cx| members.update(cx, |live, cx| live.try_again(cx)),
            |members| {
                let cards = members
                    .iter()
                    .map(|member| {
                        let actions = vec![
                            member_action(
                                &this,
                                "grant-role",
                                words::CHANGE_ROLE,
                                words::change_role_name(member),
                                member,
                                Self::change_role,
                            ),
                            member_action(
                                &this,
                                "grant-remove",
                                words::REMOVE,
                                words::remove_name(member),
                                member,
                                Self::remove,
                            ),
                        ];
                        kit::Item::described(
                            ElementId::Name(format!("grant-{}", member.id).into()),
                            kit::Description::person(
                                member.display_name.clone(),
                                words::role(&member.role),
                            ),
                        )
                        .named(words::grant_row(member))
                        .actions(actions)
                    })
                    .collect();
                kit::items("grants", words::GRANTS_LIST, cards, cx).into_any_element()
            },
            cx,
        );
        let can_offer = self.without_access(cx).is_some_and(|left| !left.is_empty());
        if can_offer {
            let grant = kit::button_of(
                "grant-access",
                words::GRANT,
                ButtonKind::Usual,
                ButtonState::Ready,
                cx.listener(|this, _, window, cx| this.grant(window, cx)),
            );
            return kit::section_with("access", words::GRANTS_SECTION, grant, list, cx)
                .into_any_element();
        }

        let candidates = self.candidates.clone();
        let notice = kit::live(
            "candidates-data",
            self.candidates.read(cx).state(),
            kit::LiveText {
                loading: words::CANDIDATES_LOADING,
                empty: vec![words::CANDIDATES_EMPTY.into()],
            },
            move |_, _, cx| candidates.update(cx, |live, cx| live.try_again(cx)),
            |_| {
                kit::paragraphs("nobody-left", vec![words::CANDIDATES_EMPTY.into()], cx)
                    .into_any_element()
            },
            cx,
        );
        kit::wide_section(
            "access",
            words::GRANTS_SECTION,
            kit::column("access-content", kit::Gap::Related)
                .child(
                    kit::column("grant-candidates-notice", kit::Gap::None)
                        .test_support()
                        .child(notice),
                )
                .child(list),
            cx,
        )
        .test_support()
        .into_any_element()
    }

    fn role_history(&self, cx: &App) -> Option<gpui_kit::AnyElement> {
        if !self.members.read(cx).state().has_answered() {
            return None;
        }
        let changes = &self.history.as_ref()?.changes;
        let reload = changes.clone();
        let list = kit::live(
            "role-history-data",
            changes.read(cx).state(),
            kit::LiveText {
                loading: words::ROLE_HISTORY_LOADING,
                empty: vec![words::ROLE_HISTORY_EMPTY.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |changes| {
                let rows = changes
                    .iter()
                    .enumerate()
                    .map(|(index, change)| {
                        let main = words::role_change(change);
                        kit::Item::new(index, Symbol::Logs, main, String::new())
                            .at(change.changed_at)
                    })
                    .collect();
                kit::items("role-changes", words::ROLE_HISTORY, rows, cx).into_any_element()
            },
            cx,
        );
        Some(kit::section("role-history", words::ROLE_HISTORY, list, cx).into_any_element())
    }

    fn keys_section(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let keys = self.keys.clone();
        let list = kit::live(
            "keys-data",
            self.keys.read(cx).state(),
            kit::LiveText {
                loading: words::KEYS_LOADING,
                empty: vec![words::KEYS_EMPTY.into()],
            },
            move |_, _, cx| keys.update(cx, |live, cx| live.try_again(cx)),
            |keys| {
                let cards = keys.iter().map(|key| self.key_card(key, cx)).collect();
                kit::items("keys", words::KEYS_LIST, cards, cx).into_any_element()
            },
            cx,
        );
        let new = kit::button_of(
            "new-key",
            words::NEW_KEY,
            ButtonKind::Usual,
            ButtonState::Ready,
            cx.listener(|this, _, window, cx| this.new_key(window, cx)),
        );
        kit::section_with("keys-section", words::KEYS_SECTION, new, list, cx).into_any_element()
    }

    /// The card of one key: what it may do, and its details once they are asked
    /// for.
    fn key_card(&self, key: &ProjectKey, cx: &Context<Self>) -> kit::Item {
        let (id, revoked) = (key.id, key.clone());
        let open = self.key.as_ref().filter(|(open, ..)| *open == id);
        let allowed = if key.actions.is_empty() {
            words::KEY_ALLOWS_NOTHING.to_owned()
        } else {
            key.actions
                .iter()
                .map(words::action)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut parts = Vec::new();
        if let Some((_, live, _)) = open {
            let reload = live.clone();
            let details = kit::live(
                "key-data",
                live.read(cx).state(),
                kit::LiveText {
                    loading: words::KEY_LOADING,
                    empty: Vec::new(),
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
                |key| {
                    let details = vec![
                        // The top of the card has no room for a long one.
                        (text::NAME, key.name.clone()),
                        (text::CREATED, format::moment(key.created_at)),
                        (words::KEY_ID, key.id.to_string()),
                    ];
                    kit::fields("key-details", details, cx).into_any_element()
                },
                cx,
            );
            parts.push(details.into_any_element());
        }
        let label = if open.is_some() {
            text::HIDE_DETAILS
        } else {
            text::DETAILS
        };
        let screen = cx.weak_entity();
        let details = screen.clone();
        let actions = vec![
            kit::RowAction {
                id: ElementId::Name(format!("key-details-{id}").into()),
                label,
                name: words::key_details_name(key, open.is_some()),
                unavailable: None,
                invoke: Rc::new(move |_, cx| {
                    let _ = details.update(cx, |this, cx| this.show_key(id, cx));
                }),
            },
            kit::RowAction {
                id: ElementId::Name(format!("revoke-{id}").into()),
                label: words::REVOKE,
                name: words::revoke_name(key),
                unavailable: None,
                invoke: Rc::new(move |window, cx| {
                    let _ = screen.update(cx, |this, cx| this.revoke(&revoked, window, cx));
                }),
            },
        ];
        let detail = [text::made(key.created_at), allowed].join(" · ");
        kit::Item::new(
            ElementId::Name(format!("key-{id}").into()),
            Symbol::Key,
            key.name.clone(),
            detail,
        )
        .named(words::key_row(key))
        .actions(actions)
        .below(parts)
    }
}

/// The choice of a role in the project, with `current` chosen.
fn role_choice(current: Option<usize>) -> ChoiceSpec {
    ChoiceSpec {
        id: "project-role",
        name: words::ROLE,
        options: words::ASSIGNABLE_ROLES
            .iter()
            .map(|role| {
                (
                    format!("project-role-{}", role.as_str()),
                    words::role(role).to_owned(),
                )
            })
            .collect(),
        selected: current,
    }
}

/// Says what the role chosen last, the form's last choice, lets someone do.
fn role_help(choices: &[ChoiceSpec], cx: &App) -> Option<AnyElement> {
    let role = words::ASSIGNABLE_ROLES.get(choices.last()?.selected?)?;
    let allows = words::role_allows(role)?;
    Some(kit::paragraphs("role-allows", vec![allows.into()], cx).into_any_element())
}

fn chosen_role(values: &Values, choice: usize) -> Result<ProjectRole, Wording> {
    values.choices[choice]
        .and_then(|index| words::ASSIGNABLE_ROLES.get(index).cloned())
        .ok_or(errors::CHOICE_MISSING)
}

/// A button of a row of access that opens a dialog about it.
fn member_action(
    screen: &WeakEntity<ProjectScreen>,
    id: &str,
    label: &'static str,
    name: String,
    member: &ProjectMember,
    open: MemberDialog,
) -> kit::RowAction {
    let screen = screen.clone();
    let member = member.clone();
    kit::RowAction {
        id: ElementId::Name(format!("{id}-{}", member.id).into()),
        label,
        name,
        unavailable: None,
        invoke: Rc::new(move |window, cx| {
            let _ = screen.update(cx, |screen, cx| open(screen, &member, window, cx));
        }),
    }
}

impl Render for ProjectScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let name = kit::column("project-name-and-details", kit::Gap::Related)
            .child(self.overview(cx))
            .children(self.technical(window, cx));
        let people = kit::column("project-people", kit::Gap::Sections)
            .child(self.access(cx))
            .children(self.role_history(cx));
        let danger = kit::section(
            "project-danger",
            words::DANGER,
            kit::button_of(
                "delete-project",
                words::DELETE_TITLE,
                ButtonKind::Usual,
                ButtonState::available(
                    self.project.read(cx).state().loaded().is_some(),
                    "Project details are unavailable.",
                ),
                cx.listener(|this, _, window, cx| this.delete(window, cx)),
            ),
            cx,
        );
        kit::indexed_sections(
            words::SETTINGS_INDEX,
            vec![
                (text::NAME, name.into_any_element()),
                (words::PEOPLE, people.into_any_element()),
                (words::LIMITS, self.settings.clone().into_any_element()),
                (words::KEYS_SECTION, self.keys_section(cx)),
                (words::DANGER, danger.into_any_element()),
            ],
            &self.scroll,
            window,
            cx,
        )
        .into_any_element()
    }
}
