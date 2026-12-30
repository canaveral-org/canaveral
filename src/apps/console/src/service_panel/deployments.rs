//! Current and earlier deployments, with trouble placed ahead of the history.

use std::rc::Rc;

use canaveral_sdk::types::{
    PermanentManager, PermanentState, ServiceResource, ServiceSpec, ServiceVersion,
};
use gpui_kit::{
    div, AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, StatefulInteractiveElement as _, Styled as _, Window,
};

use super::{
    model::{deployments, facts::Where, text as words},
    view::said,
    ServicePanel, Tab,
};
use crate::{
    kit::{self, colors},
    model::{
        live::LiveState,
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
                div()
                    .id(("trouble-copy", copy.replica as usize))
                    .flex()
                    .flex_col()
                    .gap_1()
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
                        said("steps", title).text_color(colors(cx).quiet)
                    }))
            });
        let content = self
            .surface("trouble", cx)
            .role(Role::Group)
            .aria_label(words::TROUBLE)
            .py(kit::points(12.))
            .gap(kit::points(8.))
            .child(kit::status("trouble-state", tone, summary, cx).wraps())
            .children(details)
            .children(self.last_error(copies, cx))
            .children(self.conditions(service, copies, cx))
            .child(self.view_logs("trouble-logs", cx));
        Some(content.into_any_element())
    }

    pub(super) fn view_logs(&self, id: &'static str, cx: &Context<Self>) -> AnyElement {
        kit::action(
            id,
            words::VIEW_LOGS,
            None,
            true,
            cx.listener(|this, _, window, cx| {
                window.focus(&this.tabs[Tab::Logs as usize], cx);
                this.activate(Tab::Logs, window, cx);
            }),
        )
        .into_any_element()
    }

    pub(super) fn active_version(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        show_logs: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let metadata = self
            .history
            .as_ref()
            .map(|read| &read.versions)
            .filter(|versions| versions.generation == service.generation);
        let detail = words::deployment_saved(
            metadata.and_then(|versions| versions.changed_at),
            metadata.and_then(|versions| versions.changed_by.as_ref()),
        );
        self.surface("active-version", cx)
            .role(Role::Group)
            .aria_label(words::ACTIVE)
            .py(kit::points(12.))
            .gap(kit::points(12.))
            .child(said("active", words::ACTIVE).text_color(colors(cx).quiet))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap(kit::points(8.))
                    .child(self.version_image(&service.spec, service.generation, detail, cx))
                    .children(show_logs.then(|| self.view_logs("active-logs", cx))),
            )
            .child(self.glance(service, copies, false, cx))
            .into_any_element()
    }

    pub(super) fn version_image(
        &self,
        spec: &ServiceSpec,
        generation: u64,
        detail: String,
        cx: &Context<Self>,
    ) -> AnyElement {
        let images = words::deployment_images(spec);
        div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .min_w_0()
            .gap_1()
            .child(said("image", images).font_weight(FontWeight::SEMIBOLD))
            .child(said("version", words::version(generation)).text_color(colors(cx).quiet))
            .child(said("saved", detail).text_color(colors(cx).quiet))
            .into_any_element()
    }

    pub(super) fn history(&self, service: &ServiceResource, cx: &Context<Self>) -> AnyElement {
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
        let mut content = div()
            .flex()
            .flex_col()
            .gap(kit::points(8.))
            .children(problem.map(|(problem, retry)| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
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
        kit::wide_section("history", words::HISTORY, content, cx).into_any_element()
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
        let action = kit::action(
            ("roll-back", generation as usize),
            words::ROLLBACK,
            Some(words::rollback_label(generation, why.as_deref())),
            why.is_none(),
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
        self.surface("earlier-version", cx)
            .id(("earlier-version", generation as usize))
            .py(kit::points(12.))
            .gap(kit::points(4.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap(kit::points(8.))
                    .child(self.version_image(
                        &version.spec,
                        generation,
                        words::deployment_saved(version.changed_at, version.changed_by.as_ref()),
                        cx,
                    ))
                    .child(action),
            )
            .children((!version.was_ready).then(|| said("never-ready", words::NEVER_READY)))
            .children((why.as_deref() == Some(words::ROLLBACK_REFRESH)).then(|| {
                kit::action(
                    ("refresh-deployments", generation as usize),
                    words::REFRESH_DEPLOYMENTS,
                    None,
                    true,
                    cx.listener(|this, _, _, cx| {
                        this.versions.update(cx, |live, cx| live.reload(cx));
                    }),
                )
            }))
            .children(why.map(|why| said("rollback-refused", why).text_color(colors(cx).quiet)))
            .into_any_element()
    }
}
