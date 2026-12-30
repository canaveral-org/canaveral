//! Current and earlier deployments, with trouble placed ahead of the history.

use std::rc::Rc;

use canaveral_sdk::types::{
    PermanentManager, PermanentState, ServiceResource, ServiceSpec, ServiceVersion,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, IntoElement, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Window,
};

use super::{
    model::{deployments, facts::Where, text as words},
    view::said,
    ServicePanel, Tab,
};
use crate::{
    kit::{self, detail_panel, ButtonKind, ButtonState},
    model::{
        format,
        live::LiveState,
        look::Tone,
        services::{Copy, CopyState},
        text::{services as list_words, TRY_AGAIN},
    },
};

impl ServicePanel {
    pub(super) fn trouble(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let (tone, summary) = deployments::trouble(service, copies)?;
        let nodes = self.service.read(cx).nodes(cx);
        let details = copies
            .iter()
            .filter(|copy| copy.stopped || copy.state != CopyState::Healthy)
            .map(|copy| {
                let machine = copy.node.map(|node| words::place(Where::Node(node), nodes));
                let stopped = copy
                    .stopped
                    .then(|| words::stopped_at(copy.replica, copy.exits, machine.as_deref()));
                let steps = deployments::steps(service, copy.replica);
                let name = list_words::error_of(&[copy.replica]);
                kit::column(("trouble-copy", copy.replica as usize), kit::Gap::Small)
                    .children(stopped.as_ref().map(|what| said("stopped", what.clone())))
                    .children((!steps.is_empty()).then(|| {
                        let steps = steps
                            .iter()
                            .map(words::step)
                            .collect::<Vec<_>>()
                            .join(" · ");
                        let title = if stopped.is_some() {
                            steps
                        } else {
                            format!("{name}: {steps}")
                        };
                        kit::quiet_line("steps", title, cx)
                    }))
            });
        let content = kit::column("trouble-detail", kit::Gap::Small)
            .child(kit::status("trouble-state", tone, summary, cx).wraps())
            .children(details)
            .children(self.last_error(copies, cx))
            .children(self.conditions(service, copies, cx))
            .child(self.view_logs("trouble-logs", cx));
        Some(
            self.surface("trouble", cx)
                .role(Role::Group)
                .aria_label(words::TROUBLE)
                .child(kit::card_title(words::TROUBLE))
                .child(content)
                .into_any_element(),
        )
    }

    pub(super) fn view_logs(&self, id: &'static str, cx: &Context<Self>) -> AnyElement {
        kit::button_of(
            id,
            words::VIEW_LOGS,
            ButtonKind::Usual,
            ButtonState::Ready,
            cx.listener(|this, _, window, cx| {
                window.focus(&this.tabs[Tab::Logs as usize], cx);
                this.activate(Tab::Logs, window, cx);
            }),
        )
        .named(Some(words::VIEW_TROUBLE_LOGS.into()))
        .into_any_element()
    }

    pub(super) fn active_version(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let metadata = self
            .history
            .as_ref()
            .map(|read| &read.versions)
            .filter(|versions| versions.generation == service.generation);
        let detail = words::deployment_saved(
            metadata.and_then(|versions| versions.changed_at),
            metadata.and_then(|versions| versions.changed_by.as_ref()),
            format::now(),
        );
        let (tone, summary, _) = list_words::standing_with(service, copies.to_vec());
        let has_check = service
            .spec
            .workload
            .config
            .containers
            .iter()
            .any(|container| container.health_check.as_ref().is_some_and(Option::is_some));
        let summary = if tone == Tone::Active && has_check {
            "All copies pass their health check".into()
        } else {
            summary
        };
        let row = detail_panel::VersionRow {
            id: "active-version".into(),
            badge: words::ACTIVE,
            name: words::deployment_names(&service.spec),
            detail,
            actions: vec![
                detail_panel::version_action(
                    "active-logs",
                    words::VIEW_LOGS,
                    tone,
                    cx.listener(|this, _, window, cx| {
                        window.focus(&this.tabs[Tab::Logs as usize], cx);
                        this.activate(Tab::Logs, window, cx);
                    }),
                    cx,
                )
                .into_any_element(),
                version_menu(service.generation, &service.spec),
            ],
            warning: None,
        };
        let copies = self.copy_rows(service, copies, cx);
        let health = detail_panel::detail_fold(
            "deployment-health",
            summary,
            Some(tone),
            false,
            copies,
            window,
            cx,
        );
        detail_panel::version_card(row, Some(tone), Some(health.into_any_element()), cx)
            .into_any_element()
    }

    pub(super) fn history(
        &self,
        service: &ServiceResource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let versions = self.versions.read(cx);
        let problem = match versions.state() {
            LiveState::Failed(problem) => Some((
                format!("{} {}", problem.what, problem.then),
                kit::action(
                    "retry-history",
                    TRY_AGAIN,
                    None,
                    true,
                    cx.listener(|this, _, _, cx| {
                        this.versions.update(cx, |live, cx| live.reload(cx));
                    }),
                ),
            )),
            _ => None,
        };
        let mut content =
            kit::column("versions", kit::Gap::Small).children(problem.map(|(problem, retry)| {
                kit::column("history-retry", kit::Gap::Small)
                    .child(said("history-problem", problem))
                    .child(retry)
            }));
        if let Some(read) = &self.history {
            let earlier = deployments::earlier(&read.versions);
            if earlier.is_empty() {
                content = content.child(said("empty-history", words::HISTORY_EMPTY));
            }
            if versions.state().loaded().is_none() {
                content = content.child(said("old-history", words::last_history_read(read.at)));
            }
            let rows = earlier
                .iter()
                .map(|version| self.earlier_version(service, version, cx));
            content = content.children(rows);
        } else if versions.state().is_loading() {
            content = content.child(said("reading-history", words::HISTORY_LOADING));
        }
        detail_panel::detail_fold(
            "history",
            words::HISTORY.into(),
            None,
            true,
            content,
            window,
            cx,
        )
        .into_any_element()
    }

    fn earlier_version(
        &self,
        service: &ServiceResource,
        version: &ServiceVersion,
        cx: &Context<Self>,
    ) -> AnyElement {
        let generation = version.generation;
        let known = self
            .service
            .read(cx)
            .service()
            .read(cx)
            .state()
            .loaded()
            .is_some();
        let versions = self.versions.read(cx).state().loaded();
        let owner = match &service.managed_by {
            PermanentManager::Direct(_) => None,
            manager => Some(crate::model::text::permanent::manager(manager)),
        };
        let why = deployments::unavailable(version, service)
            .map(str::to_owned)
            .or_else(|| owner.map(words::rollback_managed))
            .or_else(|| self.change_unavailable.map(str::to_owned))
            .or_else(|| {
                (!self.may_change_now(cx))
                    .then(|| crate::model::errors::SERVICE_CHANGE_FOR_ADMINS.what.into())
            })
            .or_else(|| (service.state == PermanentState::Deleting).then(|| words::REMOVING.into()))
            .or_else(|| {
                (!known || versions.is_none_or(|v| v.generation != service.generation))
                    .then(|| words::ROLLBACK_REFRESH.into())
            });
        let earlier = version.clone();
        let state = why.as_deref().map_or(ButtonState::Ready, ButtonState::Off);
        let action = kit::button_of(
            ("roll-back", generation as usize),
            words::ROLLBACK,
            ButtonKind::Quiet,
            state,
            cx.listener(move |this, _, window: &mut Window, cx| {
                let versions = this.versions.clone();
                let refresh = Rc::new(move |cx: &mut gpui_kit::App| {
                    versions.update(cx, |live, cx| live.reload(cx));
                });
                let panel = cx.weak_entity();
                let may_change = Rc::new(move |cx: &gpui_kit::App| {
                    panel
                        .upgrade()
                        .is_some_and(|panel| panel.read(cx).may_change_now(cx))
                });
                this.service.update(cx, |service, cx| {
                    service.roll_back(earlier.clone(), refresh, may_change, window, cx)
                });
            }),
        );
        let action = action
            .quiet_text(cx)
            .named(words::rollback_label(generation, why.as_deref()))
            .into_any_element();
        let mut name = words::deployment_names(&version.spec);
        let replicas = version.spec.workload.config.replicas;
        if replicas != service.spec.workload.config.replicas {
            name.push_str(&format!(", {}", list_words::count(replicas as usize)));
        }
        let card = detail_panel::version_card(
            detail_panel::VersionRow {
                id: ("earlier-version", generation as usize).into(),
                badge: if version.was_ready {
                    words::REPLACED
                } else {
                    words::NEVER_WORKED
                },
                name,
                detail: words::deployment_saved(
                    version.changed_at,
                    version.changed_by.as_ref(),
                    format::now(),
                ),
                actions: vec![action, version_menu(generation, &version.spec)],
                warning: why.clone(),
            },
            None,
            None,
            cx,
        );
        kit::column(("version", generation as usize), kit::Gap::Small)
            .child(card)
            .children((why.as_deref() == Some(words::ROLLBACK_REFRESH)).then(|| {
                kit::button_of(
                    ("refresh-deployments", generation as usize),
                    words::REFRESH_DEPLOYMENTS,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, _, cx| {
                        this.versions.update(cx, |live, cx| live.reload(cx));
                    }),
                )
            }))
            .into_any_element()
    }
}

/// Keep exact images and the generation available without cluttering the row.
fn version_menu(generation: u64, spec: &ServiceSpec) -> AnyElement {
    let title = words::version(generation);
    let menu = format!("{title} details");
    let images = words::deployment_images(spec);
    kit::more(
        ("version-menu", generation as usize),
        menu.clone(),
        true,
        vec![(
            menu,
            Rc::new(move |window, cx| {
                let details = cx.new(|_| VersionDetails {
                    title: title.clone(),
                    images: images.clone(),
                });
                kit::open_dialog("Deployment details", details.into(), true, window, cx);
            }),
        )],
    )
    .into_any_element()
}

struct VersionDetails {
    title: String,
    images: String,
}

impl Render for VersionDetails {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        kit::column("version-detail", kit::Gap::Small)
            .child(kit::card_title(self.title.clone()))
            .child(said("version-images", self.images.clone()))
    }
}
