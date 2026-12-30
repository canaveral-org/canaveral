//! Variables and names of secrets. The text view is made from the same
//! references as the rows and never asks for a secret's value.

use canaveral_sdk::types::{DatabaseResource, SecretResource, ServiceResource};
use gpui_kit::{
    div, AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _,
};

use super::{model::text as words, view::said, ServicePanel};
use crate::{kit, model::live::LiveState};

fn text(
    service: &ServiceResource,
    secrets: &[SecretResource],
    databases: &[DatabaseResource],
) -> String {
    let containers = &service.spec.workload.config.containers;
    let mut lines = Vec::new();
    for container in containers {
        if containers.len() > 1 {
            lines.push(words::text_comment(&container.name));
        }
        lines.extend(
            container
                .environment
                .iter()
                .flatten()
                .map(|variable| words::variable_text(&variable.name, &variable.value)),
        );
        for reference in &container.secrets {
            let name = secrets
                .iter()
                .find(|secret| secret.id == reference.id)
                .map_or_else(
                    || words::SECRET_UNREAD.into(),
                    |secret| words::secret_text(&secret.name),
                );
            lines.push(words::text_comment(&name));
        }
    }
    lines.extend(
        databases
            .iter()
            .filter(|database| database.service_id == Some(service.id))
            .map(|database| words::text_comment(&database_summary(database, service))),
    );
    lines.join("\n")
}

fn database_summary(database: &DatabaseResource, service: &ServiceResource) -> String {
    let name = words::from_database(&database.spec.name);
    let status = database
        .status
        .as_ref()
        .and_then(|status| status.address.as_deref());
    let folder = service
        .spec
        .workload
        .config
        .containers
        .iter()
        .flat_map(|container| &container.volumes)
        .find(|volume| volume.id == database.id)
        .and_then(|volume| volume.destination.as_deref());
    status
        .or(folder)
        .map_or_else(|| name.clone(), |value| words::variable_text(&name, value))
}

impl ServicePanel {
    pub(super) fn variables(&self, service: &ServiceResource, cx: &Context<Self>) -> AnyElement {
        let containers = &service.spec.workload.config.containers;
        let secrets = self.secrets.read(cx).state().items().unwrap_or_default();
        let db_live = self
            .databases
            .as_ref()
            .map(|(databases, _)| databases.read(cx));
        let databases = db_live
            .and_then(|db| db.state().items())
            .unwrap_or_default();
        let rows = containers
            .iter()
            .enumerate()
            .filter_map(|(index, container)| {
                let environment = container
                    .environment
                    .as_deref()
                    .filter(|vars| !vars.is_empty())?;
                Some(
                    div()
                        .id(("environment", index))
                        .flex()
                        .flex_col()
                        .gap(kit::points(8.))
                        .children((containers.len() > 1).then(|| {
                            said("container", container.name.clone())
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        }))
                        .children(environment.iter().enumerate().map(|(index, variable)| {
                            div()
                                .id(("variable", index))
                                .role(Role::ListItem)
                                .flex()
                                .flex_wrap()
                                .gap_x(kit::points(12.))
                                .py(kit::points(4.))
                                .border_b_1()
                                .border_color(super::view::hsla(kit::palette(cx).edge))
                                .child(
                                    said("name", variable.name.clone())
                                        .font_family(kit::theme::mono(cx)),
                                )
                                .child(
                                    said("value", variable.value.clone())
                                        .text_color(kit::colors(cx).quiet),
                                )
                        })),
                )
            })
            .collect::<Vec<_>>();
        let has_rows = !rows.is_empty();
        let copied = text(service, secrets, databases);
        let change_view = kit::action(
            "variables-view",
            if self.as_text {
                words::VARIABLES_TABLE
            } else {
                words::VARIABLES_TEXT
            },
            None,
            true,
            cx.listener(|this, _, _, cx| {
                this.as_text = !this.as_text;
                cx.notify();
            }),
        );
        let editing = self.edit_action(
            "edit-variables",
            crate::model::text::permanent::EDIT_JSON,
            service,
            |this, window, cx| {
                this.service
                    .update(cx, |service, cx| service.edit_as_json(window, cx));
            },
            cx,
        );
        let actions =
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(kit::points(8.))
                .child(change_view)
                .children((self.as_text && !copied.is_empty()).then(|| {
                    kit::copy_button("copy-variables", copied.clone(), words::VARIABLES_COPY)
                }))
                .child(editing);
        let values = if self.as_text && !copied.is_empty() {
            kit::SelectableCode {
                id: "variable-text",
                name: words::VARIABLES,
                text: copied,
            }
            .into_any_element()
        } else {
            div()
                .id("variable-rows")
                .role(Role::List)
                .aria_label(words::VARIABLES)
                .flex()
                .flex_col()
                .gap(kit::points(8.))
                .children(rows)
                .children((!has_rows).then(|| said("no-variables", words::VARIABLES_EMPTY)))
                .into_any_element()
        };
        let attached: Vec<_> = databases
            .iter()
            .filter(|database| database.service_id == Some(service.id))
            .enumerate()
            .map(|(i, db)| said(("database", i), database_summary(db, service)))
            .collect();
        let status = match db_live.map(|db| db.state()) {
            None | Some(LiveState::Loading) => Some(words::DATABASE_LOADING),
            Some(LiveState::Loaded(_) | LiveState::Empty) if attached.is_empty() => {
                Some(words::DATABASE_NONE)
            }
            _ => None,
        };
        let failure = db_live
            .filter(|db| matches!(db.state(), LiveState::Failed(_)))
            .map(|_| {
                self.unread(
                    "database-unread",
                    words::DATABASE_UNREAD,
                    |this, cx| {
                        if let Some((db, _)) = &this.databases {
                            db.update(cx, |db, cx| db.reload(cx));
                        }
                    },
                    cx,
                )
            });
        let db = div()
            .flex()
            .flex_col()
            .gap_2()
            .children(attached)
            .children(status.map(|status| said("database-status", status)))
            .children(failure);
        div()
            .flex()
            .flex_col()
            .gap(kit::points(16.))
            .child(actions)
            .child(values)
            .children(self.secrets(service, cx))
            .child(kit::wide_section(
                "connected-databases",
                words::DATABASES,
                db,
                cx,
            ))
            .into_any_element()
    }
}
