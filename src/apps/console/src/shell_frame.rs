//! Menus in the window surround.

use gpui_kit::{AnyElement, App, Bounds, Context, FocusHandle, IntoElement, Pixels, Window};

use super::{bars, kit, LiveState, ProjectChoice, Route, Shell, State};
use crate::{
    kit::menu::{FrameEntry, FrameMenu},
    model::text::{self, frame},
};

impl Shell {
    pub(super) fn cluster(
        &self,
        narrow: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = self.session.read(cx);
        let full = session.title();
        let local = full == crate::model::session::THIS_COMPUTER
            || session
                .profiles()
                .iter()
                .any(|row| row.current && row.this_computer);
        let title = if local {
            frame::LOCAL
        } else if full.is_empty() {
            frame::CLUSTER
        } else {
            full
        };
        let (tone, state) = self.connection_mark(cx);
        let notice = session
            .state()
            .me()
            .is_none()
            .then(|| self.session_status(cx));
        bars::cluster_button(
            bars::ClusterControl {
                title,
                full,
                tone,
                state,
                notice,
                narrow,
                expanded: self.menu_from(&self.cluster),
            },
            &self.cluster,
            window,
            cx.listener(|shell, anchor, window, cx| shell.open_cluster(anchor, window, cx)),
            cx,
        )
        .into_any_element()
    }

    pub(super) fn person_button(
        &self,
        narrow: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let me = self.session.read(cx).state().me().map(|me| {
            let name = me.account.display_name.as_str();
            (name, initials(name))
        });
        bars::account_button(
            bars::AccountControl {
                me,
                narrow,
                selected: self.route().area() == Route::Account.area(),
                expanded: self.menu_from(&self.person_menu),
                notice: self.session_status(cx),
            },
            &self.person_menu,
            window,
            cx.listener(|shell, anchor, window, cx| shell.open_person(anchor, window, cx)),
            cx,
        )
        .into_any_element()
    }

    pub(super) fn project_button(
        &self,
        organisation: super::Id,
        project: super::Id,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let route = Route::ProjectCanvas(organisation, project);
        // A list can still know the old name after this project denied access.
        let name = match self.route() {
            Route::ProjectCanvas(..) | Route::Project(..) => self.screens.name(self.route(), cx),
            _ => self.screens.name(route, cx).or_else(|| {
                self.project_items(organisation, cx)
                    .into_iter()
                    .find(|item| item.project == project)
                    .map(|item| item.name)
            }),
        }
        .unwrap_or_else(|| route.title().to_owned());
        let is_canvas = matches!(self.route(), Route::ProjectCanvas(..));
        bars::project_button(
            name,
            is_canvas,
            self.menu_from(&self.project_menu),
            &self.project_menu,
            window,
            cx.listener(move |shell, anchor, window, cx| {
                shell.open_project(organisation, project, anchor, window, cx)
            }),
            cx,
        )
        .into_any_element()
    }

    fn menu_from(&self, focus: &FocusHandle) -> bool {
        self.frame_menu_from.as_ref() == Some(focus) && self.frame_menu.is_some()
    }

    fn toggle_frame_menu(
        &mut self,
        button: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.menu_from(button) {
            return false;
        }
        self.frame_menu = None;
        self.menu_refresh = None;
        window.focus(button, cx);
        cx.notify();
        true
    }

    fn open_cluster(
        &mut self,
        button: &Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.toggle_frame_menu(&self.cluster.clone(), window, cx) {
            return;
        }
        self.menu_refresh = None;
        self.show_cluster(*button, window, cx);
        let button = *button;
        self.menu_refresh =
            Some(
                cx.observe_in(&self.session, window, move |shell, _, window, cx| {
                    if shell.menu_from(&shell.cluster) {
                        shell.show_cluster(button, window, cx);
                    }
                }),
            );
    }

    fn show_cluster(
        &mut self,
        button: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session.read(cx);
        let busy = session.attempt().is_sending() || session.is_reconnecting();
        let (entries, choices): (Vec<_>, Vec<_>) = session
            .profiles()
            .iter()
            .map(|row| {
                let status = if row.current {
                    self.connection_mark(cx).1
                } else if row.signed_in {
                    frame::SAVED_SIGN_IN
                } else {
                    frame::SIGNED_OUT
                };
                let title = if row.this_computer {
                    frame::LOCAL
                } else {
                    row.title()
                };
                let detail = (title != row.title()).then(|| row.title().to_owned());
                (
                    FrameEntry {
                        profile: Some(row.name.clone()),
                        title: title.into(),
                        status: Some(status),
                        detail,
                        unavailable: row.current || busy,
                    },
                    Choice::Connection(row.name.clone()),
                )
            })
            .unzip();
        let mut actions = Vec::new();
        if session.uses_profiles() {
            actions.push((
                entry(frame::CONNECT_ANOTHER, busy.then_some(frame::WAIT)),
                Choice::Connect,
            ));
        }
        actions.push((
            entry(frame::MANAGE_CONNECTIONS, None),
            Choice::Route(Route::Connection),
        ));
        let (action_entries, action_choices): (Vec<_>, Vec<_>) = actions.into_iter().unzip();
        self.open_frame_menu(
            frame::CLUSTER,
            self.cluster.clone(),
            vec![entries, action_entries],
            choices.into_iter().chain(action_choices).collect(),
            button,
            window,
            cx,
        );
    }

    fn open_person(
        &mut self,
        button: &Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.toggle_frame_menu(&self.person_menu.clone(), window, cx) {
            return;
        }
        self.menu_refresh = None;
        let session = self.session.read(cx);
        let mut choices = vec![
            (entry(frame::ACCOUNT, None), Choice::Route(Route::Account)),
            (
                entry(Route::Appearance.title(), None),
                Choice::Route(Route::Appearance),
            ),
        ];
        if session.state().me().is_some() {
            choices.push((
                entry(
                    text::SIGN_OUT,
                    session.attempt().is_sending().then_some(frame::WAIT),
                ),
                Choice::SignOut,
            ));
        } else {
            choices.push((
                entry(frame::MANAGE_CONNECTIONS, None),
                Choice::Route(Route::Connection),
            ));
        }
        let (entries, choices) = choices.into_iter().unzip();
        self.open_frame_menu(
            frame::ACCOUNT,
            self.person_menu.clone(),
            vec![entries],
            choices,
            *button,
            window,
            cx,
        );
    }

    fn open_project(
        &mut self,
        organisation: super::Id,
        project: super::Id,
        button: &Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.toggle_frame_menu(&self.project_menu.clone(), window, cx) {
            return;
        }
        let choice = ProjectChoice::shared(cx);
        choice.update(cx, |choice, cx| {
            choice.choose_organisation(organisation, cx)
        });
        self.menu_refresh = None;
        let at = *button;
        self.show_projects(organisation, project, at, window, cx);
        if matches!(Self::project_read(&choice, cx), Some(LiveState::Loading)) {
            let epoch = self.session.read(cx).epoch();
            self.menu_refresh = Some(cx.observe_in(
                &choice,
                window,
                move |shell, choice, window, cx| {
                    if !shell.menu_from(&shell.project_menu)
                        || shell.session.read(cx).epoch() != epoch
                        || choice.read(cx).organisation() != Some(organisation)
                    {
                        shell.menu_refresh = None;
                    } else if !matches!(Self::project_read(&choice, cx), Some(LiveState::Loading)) {
                        shell.menu_refresh = None;
                        shell.show_projects(organisation, project, at, window, cx);
                    }
                },
            ));
        }
    }

    fn project_read<'a>(
        choice: &gpui_kit::Entity<ProjectChoice>,
        cx: &'a App,
    ) -> Option<&'a LiveState<Vec<canaveral_sdk::types::Project>>> {
        Some(choice.read(cx).projects()?.read(cx).state())
    }

    fn show_projects(
        &mut self,
        organisation: super::Id,
        project: super::Id,
        at: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mut entries, mut choices): (Vec<_>, Vec<_>) = self
            .project_items(organisation, cx)
            .into_iter()
            .filter(|item| item.project != project)
            .map(|item| {
                (
                    entry(item.name, None),
                    Choice::Route(Route::ProjectCanvas(organisation, item.project)),
                )
            })
            .unzip();
        let status =
            match ProjectChoice::existing(cx).and_then(|choice| Self::project_read(choice, cx)) {
                Some(LiveState::Loading) => Some(frame::PROJECTS_LOADING),
                Some(LiveState::Failed(_)) => Some(frame::PROJECTS_FAILED),
                _ => None,
            };
        if let Some(status) = status {
            entries.push(entry(status, Some("")));
            choices.push(Choice::Unavailable);
        }
        let may_choose_projects = self.audience.may_visit(Route::Projects);
        let mut sections = Vec::new();
        if entries.is_empty() && !may_choose_projects {
            entries.push(entry(frame::NO_OTHER_PROJECTS, Some("")));
            choices.push(Choice::Unavailable);
        }
        sections.push(entries);
        if may_choose_projects {
            sections.push(vec![entry(frame::ALL_PROJECTS, None)]);
            choices.push(Choice::Route(Route::Projects));
        }
        self.open_frame_menu(
            if may_choose_projects {
                frame::ALL_PROJECTS
            } else {
                frame::PROJECT_MENU
            },
            self.project_menu.clone(),
            sections,
            choices,
            at,
            window,
            cx,
        );
    }

    fn project_items(&self, organisation: super::Id, cx: &App) -> Vec<ProjectItem> {
        let Some(choice) = ProjectChoice::existing(cx).map(|choice| choice.read(cx)) else {
            return Vec::new();
        };
        if choice.organisation() != Some(organisation) {
            return Vec::new();
        }
        let Some(live) = choice
            .projects()
            .map(|live| live.read(cx))
            .filter(|live| live.for_current_session(cx))
        else {
            return Vec::new();
        };
        match live.state() {
            LiveState::Loaded(items) => items
                .iter()
                .map(|project| ProjectItem {
                    project: project.id,
                    name: project.name.clone(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_frame_menu(
        &mut self,
        label: &'static str,
        restore: FocusHandle,
        sections: Vec<Vec<FrameEntry>>,
        choices: Vec<Choice>,
        at: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if kit::has_dialog(window, cx) {
            return;
        }
        let restore_on_choose = restore.clone();
        let shell = cx.weak_entity();
        let close_shell = shell.clone();
        let above = restore == self.person_menu;
        let pinned = restore == self.project_menu && self.audience.may_visit(Route::Projects);
        let choose = std::rc::Rc::new(move |index, window: &mut Window, cx: &mut App| {
            let _ = shell.update(cx, |shell, cx| {
                shell.frame_menu = None;
                shell.menu_refresh = None;
                window.focus(&restore_on_choose, cx);
                if let Some(choice) = choices.get(index) {
                    shell.frame_choice(choice, window, cx);
                }
                cx.notify();
            });
        });
        if self.menu_from(&restore) {
            if let Some(menu) = &self.frame_menu {
                menu.update(cx, |menu, cx| {
                    menu.replace_entries(label, sections, pinned, choose, cx)
                });
            }
            return;
        }
        self.frame_menu_from = Some(restore.clone());
        self.frame_menu = Some(FrameMenu::open(
            label,
            sections,
            pinned,
            at,
            above,
            choose,
            std::rc::Rc::new(move |window, cx| {
                let _ = close_shell.update(cx, |shell, cx| {
                    if shell.frame_menu.take().is_some() {
                        shell.menu_refresh = None;
                        window.focus(&restore, cx);
                        cx.notify();
                    }
                });
            }),
            window,
            cx,
        ));
        cx.notify();
    }

    fn frame_choice(&mut self, choice: &Choice, window: &mut Window, cx: &mut Context<Self>) {
        match choice {
            Choice::Route(route) => self.go_to(*route, window, cx),
            Choice::Connection(name) => {
                let session = self.session.read(cx);
                if session.attempt().is_sending()
                    || session.is_reconnecting()
                    || !session
                        .profiles()
                        .iter()
                        .any(|row| &row.name == name && !row.current)
                {
                    return;
                }
                self.go_to(Route::Connection, window, cx);
                self.leads_home = true;
                self.session
                    .update(cx, |session, cx| session.choose_profile(name, cx));
            }
            Choice::Connect => {
                self.go_to(Route::Connection, window, cx);
                self.connection()
                    .update(cx, |screen, cx| screen.connect_another(window, cx));
            }
            Choice::SignOut => self.sign_out(window, cx),
            Choice::Unavailable => {}
        }
    }

    pub(super) fn sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        if session.attempt().is_sending() || !matches!(session.state(), State::SignedIn(_)) {
            return;
        }
        self.go_to(Route::Connection, window, cx);
        self.session.update(cx, |session, cx| session.sign_out(cx));
    }
}

struct ProjectItem {
    project: super::Id,
    name: String,
}

enum Choice {
    Route(Route),
    Connection(String),
    Connect,
    SignOut,
    Unavailable,
}

fn entry(label: impl Into<String>, unavailable: Option<&'static str>) -> FrameEntry {
    FrameEntry {
        profile: None,
        title: label.into(),
        status: unavailable.filter(|reason| !reason.is_empty()),
        detail: None,
        unavailable: unavailable.is_some(),
    }
}

fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .take(2)
        .collect()
}
