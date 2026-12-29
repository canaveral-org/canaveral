//! Menus in the window surround.

use gpui_kit::{
    div, App, ClickEvent, Context, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};

use super::{bars, kit, LiveState, ProjectChoice, Route, Shell, State};
use crate::{
    kit::menu::{Menu, MenuEntry},
    model::text::{self, frame},
};

impl Shell {
    pub(super) fn cluster(
        &self,
        narrow: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let session = self.session.read(cx);
        let title = session.title();
        let title = if title.is_empty() {
            frame::CLUSTER
        } else {
            title
        };
        let (tone, state) = self.connection_mark(cx);
        let notice = session
            .state()
            .me()
            .is_none()
            .then(|| self.session_status(cx));
        let name = SharedString::from(frame::cluster(title, state));
        let mark = div()
            .id("cluster-mark")
            .test_support()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(kit::points(16.))
            .child(kit::mark::mark(tone, 10.));
        let button = bars::frame_button(
            "cluster-menu",
            name.clone(),
            &self.cluster,
            cx.listener(|shell, event, window, cx| shell.open_cluster(event, window, cx)),
            cx,
        )
        .aria_expanded(self.menu_from(&self.cluster));
        let button = if narrow {
            bars::rail_tip(
                button.size(kit::points(32.)).justify_center().child(mark),
                name,
                &self.cluster,
                window,
                cx,
            )
        } else {
            button
                .w(kit::points(192.))
                .pl(gpui_kit::px(8. * kit::text_size::scale(cx) - 1.))
                .pr(kit::points(7.))
                .gap(kit::points(16.))
                .child(mark)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(kit::points(13.))
                        .child(
                            div()
                                .truncate()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(title.to_owned()),
                        )
                        .child(
                            div()
                                .id(if notice.is_some() {
                                    "session"
                                } else {
                                    "cluster-state"
                                })
                                .test_support()
                                .role(Role::Label)
                                .aria_label(notice.unwrap_or_else(|| state.into()))
                                .truncate()
                                .text_size(kit::points(11.))
                                .child(state),
                        ),
                )
                .child(bars::frame_icon(kit::Icon::ChevronDown, 14., cx))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(kit::points(48.))
            .relative()
            .children((!narrow).then(|| bars::bar_edge(cx).bottom_0()))
            .pt(kit::points(if narrow { 16. } else { 0. }))
            .pl(kit::points(8.))
            .child(bars::reveal_control(button))
    }

    pub(super) fn person_button(
        &self,
        narrow: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let me = self.session.read(cx).state().me();
        let (name, mark) = match me {
            Some(me) => {
                let name = &me.account.display_name;
                (
                    name.as_str(),
                    bars::initials(initials(name), cx).into_any_element(),
                )
            }
            None => (
                frame::ACCOUNT,
                bars::rail_icon("initials", kit::Symbol::Account, cx).into_any_element(),
            ),
        };
        let label = SharedString::from(me.map_or_else(|| name.into(), |_| frame::account(name)));
        let button = bars::frame_button(
            "person-menu",
            label.clone(),
            &self.person_menu,
            cx.listener(|shell, event, window, cx| shell.open_person(event, window, cx)),
            cx,
        )
        .aria_expanded(self.menu_from(&self.person_menu))
        .aria_description(self.session_status(cx));
        let button = if narrow {
            bars::rail_tip(
                button.size(kit::points(32.)).justify_center().child(mark),
                label,
                &self.person_menu,
                window,
                cx,
            )
        } else {
            let leading = if me.is_some() { 4. } else { 8. };
            let gap = if me.is_some() { 12. } else { 16. };
            button
                .w(kit::points(192.))
                .pl(gpui_kit::px(leading * kit::text_size::scale(cx) - 1.))
                .pr(kit::points(7.))
                .gap(kit::points(gap))
                .child(mark)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(kit::points(13.))
                        .child(name.to_owned()),
                )
                .child(bars::frame_icon(kit::Icon::Ellipsis, 16., cx))
        };
        bars::reveal_control(button)
    }

    pub(super) fn project_button(
        &self,
        organisation: super::Id,
        project: super::Id,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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
        let button = bars::frame_button(
            "project-menu",
            frame::project(&name).into(),
            &self.project_menu,
            cx.listener(move |shell, event, window, cx| {
                shell.open_project(organisation, project, event, window, cx)
            }),
            cx,
        )
        .aria_expanded(self.menu_from(&self.project_menu))
        .flex_shrink(1.)
        .min_w_0()
        .gap_2()
        .ml(gpui_kit::px(-1.))
        .text_size(kit::points(14.))
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .child(
            div()
                .id("project-name")
                .test_support()
                .truncate()
                .child(if is_canvas {
                    div()
                        .id("screen-title")
                        .test_support()
                        .role(Role::Heading)
                        .aria_level(1)
                        .aria_label(name.clone())
                        .truncate()
                        .child(name)
                        .into_any_element()
                } else {
                    div().child(name).into_any_element()
                }),
        )
        .child(bars::frame_icon(kit::Icon::ChevronDown, 14., cx));
        bars::reveal_control(button)
    }

    fn menu_from(&self, focus: &FocusHandle) -> bool {
        self.frame_menu_from.as_ref() == Some(focus) && self.frame_menu.is_some()
    }

    fn open_cluster(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let busy = session.attempt().is_sending() || session.is_reconnecting();
        let (entries, choices): (Vec<_>, Vec<_>) = session
            .profiles()
            .iter()
            .map(|row| {
                let name = row
                    .current
                    .then_some(session.state().me())
                    .flatten()
                    .map(|me| me.account.display_name.as_str());
                let label = frame::profile(row.title(), text::profile_state(row), name);
                let reason = if row.current {
                    Some(text::IN_USE)
                } else {
                    busy.then_some(frame::WAIT)
                };
                (entry(label, reason), Choice::Connection(row.name.clone()))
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
            event.position(),
            window,
            cx,
        );
    }

    fn open_person(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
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
            event.position(),
            window,
            cx,
        );
    }

    fn open_project(
        &mut self,
        organisation: super::Id,
        project: super::Id,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let choice = ProjectChoice::shared(cx);
        choice.update(cx, |choice, cx| {
            choice.choose_organisation(organisation, cx)
        });
        let at = event.position();
        self.show_projects(organisation, project, at, window, cx);
        if matches!(Self::project_read(&choice, cx), Some(LiveState::Loading)) {
            self.project_choices = Some(cx.observe_in(
                &choice,
                window,
                move |shell, choice, window, cx| {
                    if !shell.menu_from(&shell.project_menu) {
                        shell.project_choices = None;
                    } else if !matches!(Self::project_read(&choice, cx), Some(LiveState::Loading)) {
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
        at: gpui_kit::Point<gpui_kit::Pixels>,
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
        self.open_frame_menu(
            frame::ALL_PROJECTS,
            self.project_menu.clone(),
            vec![entries, vec![entry(frame::ALL_PROJECTS, None)]],
            choices
                .into_iter()
                .chain([Choice::Route(Route::Projects)])
                .collect(),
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
        sections: Vec<Vec<MenuEntry>>,
        choices: Vec<Choice>,
        mut at: gpui_kit::Point<gpui_kit::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if kit::has_dialog(window, cx) {
            return;
        }
        let restore_on_choose = restore.clone();
        self.project_choices = None;
        at.y += gpui_kit::px(4.);
        self.frame_menu_from = Some(restore.clone());
        self.frame_menu = Some(Menu::open(
            label,
            sections,
            at,
            move |shell, index, window, cx| {
                shell.frame_menu = None;
                shell.project_choices = None;
                window.focus(&restore_on_choose, cx);
                if let Some(choice) = choices.get(index) {
                    shell.frame_choice(choice, window, cx);
                }
                cx.notify();
            },
            move |shell, window, cx| {
                if shell.frame_menu.take().is_some() {
                    shell.project_choices = None;
                    window.focus(&restore, cx);
                    cx.notify();
                }
            },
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

fn entry(label: impl Into<String>, unavailable: Option<&str>) -> MenuEntry {
    MenuEntry {
        label: label.into(),
        unavailable: unavailable.map(str::to_owned),
        danger: false,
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
