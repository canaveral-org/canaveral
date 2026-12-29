//! The passwords and keys of a service, and what can be done with them.

use std::rc::Rc;

use canaveral_sdk::types::{PermanentState, ServiceResource};
use gpui_kit::{
    div, AnyElement, App, ClickEvent, Context, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, StatefulInteractiveElement as _, Styled as _,
};

use super::{
    view::{row, said, Reload},
    ServicePanel,
};
use crate::{
    api::live,
    kit::{self, colors, Symbol},
    model::{
        live::LiveState,
        secrets::{self, Used},
        text::secrets as words,
    },
    screens,
};

impl ServicePanel {
    /// The secrets that the service reads. For someone who may not see those of
    /// the project, only how many there are.
    pub(super) fn secrets(
        &self,
        service: &ServiceResource,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let live = self.secrets.read(cx);
        let read = live.state().items();
        let services = self.services.read(cx).state().items().unwrap_or_default();
        let used = secrets::used(service, read.unwrap_or_default(), services);
        let quiet = |id: &'static str, text: String| {
            said(id, text)
                .text_size(kit::points(12.))
                .text_color(colors(cx).quiet)
                .into_any_element()
        };
        let part = |content: AnyElement| {
            kit::wide_section("secrets", words::SECTION, content, cx).into_any_element()
        };
        if live.refused() {
            let hidden = words::hidden(used.len());
            return (!used.is_empty()).then(|| part(quiet("hidden", hidden)));
        }
        let mut content = Vec::new();
        if used.is_empty() {
            // While they are read, or can't be, there is nothing to say yet.
            read?;
            content.push(quiet("none", words::NONE.into()));
        } else {
            let rows = used.iter().enumerate();
            let rows = rows.map(|(index, used)| self.secret(index, used, service, cx));
            content.push(self.listed("secret-rows", words::SECTION, rows.collect(), cx));
        }
        if matches!(live.state(), LiveState::Failed(_)) {
            let reload: Reload = |this, cx| this.secrets.update(cx, |live, cx| live.reload(cx));
            content.push(self.unread("secrets-unread", words::UNREAD, reload, cx));
        }
        if let Some(read) = read {
            content.push(self.add(service, secrets::offers(service, read), cx));
        }
        Some(part(
            div()
                .flex()
                .flex_col()
                .gap(kit::points(8.))
                .children(content)
                .into_any_element(),
        ))
    }

    /// One secret: its name, where the app reads it, and who else does.
    fn secret(
        &self,
        index: usize,
        used: &Used,
        service: &ServiceResource,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = colors(cx);
        let name = words::name(used).to_owned();
        let file = words::file(&name);
        let small = |id: &'static str, text: String| {
            said(id, text)
                .text_size(kit::points(12.))
                .text_color(colors.quiet)
        };
        let mut text = row(name.clone());
        let mut head = div()
            .flex()
            .items_center()
            .gap(kit::points(12.))
            .child(kit::symbol_tile(Symbol::Secret, cx));
        if used.known.is_some() {
            let shown = small("file", file.clone()).font_family(kit::theme::mono(cx));
            text = text.child(shown.truncate());
            let copy = kit::copy_button("copy-file", file, words::copy_file(&name));
            head = head
                .child(text.children(words::shared(used).map(|who| small("shared", who))))
                .child(copy);
        } else {
            head = head.child(text);
        }
        let actions = used.known.as_ref().map(|(_, version)| {
            let enabled = self.changes_secrets(service, cx);
            let (organisation, project, _) = self.place;
            let (place, version) = ((organisation, project, used.id), *version);
            let note = words::replacing(used);
            let replace = move |_: &ClickEvent, window: &mut gpui_kit::Window, cx: &mut App| {
                let reload = move |cx: &mut App| live::reload_secrets(organisation, project, cx);
                let (note, reload) = (note.clone(), Rc::new(reload));
                screens::secrets::replace(place, version, note, reload, window, cx);
            };
            let (container, id) = (used.container, used.id);
            let taken = name.clone();
            let take = cx.listener(move |this, _, window, cx| {
                this.service.update(cx, |service, cx| {
                    service.take_secret(container, (id, taken.clone()), window, cx);
                });
            });
            let label = |words| Some(words::named(words, &name));
            kit::row(
                "actions",
                vec![
                    kit::action(
                        "replace",
                        words::REPLACE,
                        label(words::REPLACE),
                        enabled,
                        replace,
                    )
                    .into_any_element(),
                    kit::action("take", words::TAKE, label(words::TAKE), enabled, take)
                        .into_any_element(),
                ],
            )
        });
        div()
            .id(ElementId::named_usize("secret", index))
            .role(Role::ListItem)
            .flex()
            .flex_col()
            .gap(kit::points(8.))
            .child(head)
            .children(actions)
            .into_any_element()
    }

    fn changes_secrets(&self, service: &ServiceResource, cx: &App) -> bool {
        self.change_unavailable.is_none()
            && self.service.read(cx).signed_in(cx)
            && service.state != PermanentState::Deleting
            && self.managed_on_canvas(service).is_none()
    }

    /// The buttons that give the service one more, or why there are none.
    fn add(
        &self,
        service: &ServiceResource,
        offers: Vec<(canaveral_sdk::types::Id, String)>,
        cx: &Context<Self>,
    ) -> AnyElement {
        if secrets::readers(service).is_empty() {
            let several = service.spec.workload.config.containers.len() > 1;
            return said("full", words::full(several))
                .text_size(kit::points(12.))
                .text_color(colors(cx).quiet)
                .into_any_element();
        }
        let enabled = self.changes_secrets(service, cx);
        let create = cx.listener(|this, _, window, cx| {
            let (organisation, project, _) = this.place;
            let service = this.service.downgrade();
            let made: screens::secrets::Made = Box::new(move |id, name, window, cx| {
                let _ = service.update(cx, |service, cx| {
                    service.give_new_secret((id, name), window, cx);
                });
            });
            screens::secrets::create((organisation, project), made, window, cx);
        });
        let mut actions =
            vec![kit::action("new-secret", words::NEW, None, enabled, create).into_any_element()];
        if !offers.is_empty() {
            let give = cx.listener(move |this, _, window, cx| {
                let offers = offers.clone();
                this.service
                    .update(cx, |service, cx| service.give_secret(offers, window, cx));
            });
            actions.push(
                kit::action("use-secret", words::USE, None, enabled, give).into_any_element(),
            );
        }
        kit::row("add-secret", actions).into_any_element()
    }
}
