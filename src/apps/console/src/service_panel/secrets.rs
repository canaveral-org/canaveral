//! The passwords and keys of a service, and what can be done with them.

use std::rc::Rc;

use canaveral_sdk::types::ServiceResource;
use gpui_kit::{
    AnyElement, App, Context, ElementId, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, Window,
};

use super::{
    model::text as panel,
    view::{said, Reload},
    ServicePanel,
};
use crate::{
    api::live,
    kit::{self, colors, detail_panel, menu::MenuEntry, Symbol},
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
            detail_panel::detail_section("secrets", words::SECTION, Vec::new(), content)
                .into_any_element()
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
            content.push(
                kit::column("secret-rows", kit::Gap::None)
                    .role(Role::List)
                    .aria_label(words::SECTION)
                    .children(rows)
                    .into_any_element(),
            );
        }
        if matches!(live.state(), LiveState::Failed(_)) {
            let reload: Reload = |this, cx| this.secrets.update(cx, |live, cx| live.reload(cx));
            content.push(self.unread("secrets-unread", words::UNREAD, reload, cx));
        }
        if let Some(read) = read {
            content.push(self.add(service, secrets::offers(service, read), cx));
        }
        Some(part(
            kit::column("secret-content", kit::Gap::Small)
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
        let name = words::name(used).to_owned();
        let menu = used.known.as_ref().map(|(_, version)| {
            let why = self.edit_refusal(service, cx);
            let (organisation, project, _) = self.place;
            let (place, version) = ((organisation, project, used.id), *version);
            let note = words::replacing(used);
            let replace: kit::OnSelect = Rc::new(move |window, cx| {
                let reload = move |cx: &mut App| live::reload_secrets(organisation, project, cx);
                screens::secrets::replace(
                    place,
                    version,
                    note.clone(),
                    Rc::new(reload),
                    window,
                    cx,
                );
            });
            let (container, id) = (used.container, used.id);
            let taken = name.clone();
            let panel = cx.weak_entity();
            let take: kit::OnSelect = Rc::new(move |window: &mut Window, cx: &mut App| {
                let _ = panel.update(cx, |this, cx| {
                    this.service.update(cx, |service, cx| {
                        service.take_secret(container, (id, taken.clone()), window, cx);
                    });
                });
            });
            let file = words::file(&name);
            let copy: kit::OnSelect = Rc::new({
                let file = file.clone();
                move |_, cx| {
                    kit::copy(&file, cx);
                    kit::announce("Copied to the clipboard.", cx);
                }
            });
            let entry = |label, danger| MenuEntry {
                label: words::named(label, &name),
                unavailable: why.clone(),
                danger,
            };
            kit::menu::more_entries(
                ("secret-menu", index),
                format!("Actions for {name}"),
                true,
                vec![
                    (
                        MenuEntry {
                            label: format!("Copy {file}"),
                            unavailable: None,
                            danger: false,
                        },
                        copy,
                    ),
                    (entry(words::REPLACE, false), replace),
                    (entry(words::TAKE, true), take),
                ],
            )
            .into_any_element()
        });
        detail_panel::detail_value(
            ElementId::named_usize("secret", index),
            name,
            words::shared(used),
            Some(Symbol::Secret),
            menu,
            cx,
        )
        .into_any_element()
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
        let why = self.edit_refusal(service, cx);
        let enabled = why.is_none();
        let label = |action| why.as_deref().map(|why| panel::disabled(action, why));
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
            vec![
                kit::action("new-secret", words::NEW, label(words::NEW), enabled, create)
                    .into_any_element(),
            ];
        if !offers.is_empty() {
            let give = cx.listener(move |this, _, window, cx| {
                let offers = offers.clone();
                this.service
                    .update(cx, |service, cx| service.give_secret(offers, window, cx));
            });
            actions.push(
                kit::action("use-secret", words::USE, label(words::USE), enabled, give)
                    .into_any_element(),
            );
        }
        kit::row("add-secret", actions).into_any_element()
    }
}
