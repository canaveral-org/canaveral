//! Variables and names of secrets. The text view is made from the same
//! references as the rows and never asks for a secret's value.

use std::rc::Rc;

use canaveral_sdk::types::{DatabaseResource, SecretResource, ServiceResource};
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, Role, StatefulInteractiveElement as _,
};

use super::{model::text as words, view::said, ServicePanel};
use crate::{
    kit::{self, detail_panel, ButtonKind, ButtonState},
    model::{live::LiveState, look::Kind},
};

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

fn database_value(database: &DatabaseResource, service: &ServiceResource) -> Option<String> {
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
    status.or(folder).map(str::to_owned)
}

fn database_summary(database: &DatabaseResource, service: &ServiceResource) -> String {
    let name = words::from_database(&database.spec.name);
    match database_value(database, service) {
        Some(value) => words::variable_text(&name, &value),
        None => name,
    }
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
                    kit::column(("environment", index), kit::Gap::None)
                        .children(
                            (containers.len() > 1).then(|| kit::card_title(container.name.clone())),
                        )
                        .children(environment.iter().enumerate().map(|(index, variable)| {
                            let name = variable.name.clone();
                            let value = variable.value.clone();
                            let item = format!("Copy {name}");
                            let menu = kit::more(
                                ("variable-menu", index),
                                format!("Actions for {name}"),
                                true,
                                vec![(
                                    item,
                                    Rc::new(move |_, cx| {
                                        kit::copy(&value, cx);
                                        kit::announce("Copied to the clipboard.", cx);
                                    }),
                                )],
                            );
                            detail_panel::detail_value(
                                ("variable", index).into(),
                                variable.name.clone(),
                                Some(variable.value.clone()),
                                None,
                                Some(menu.into_any_element()),
                                cx,
                            )
                        })),
                )
            })
            .collect::<Vec<_>>();
        let has_rows = !rows.is_empty();
        let copied = text(service, secrets, databases);
        let change_view = kit::button_of(
            "variables-view",
            if self.as_text {
                words::VARIABLES_TABLE
            } else {
                words::VARIABLES_TEXT
            },
            ButtonKind::Quiet,
            ButtonState::Ready,
            cx.listener(|this, _, _, cx| {
                this.as_text = !this.as_text;
                cx.notify();
            }),
        );
        let editing = self.edit_action(
            "edit-variables",
            "Add",
            service,
            |this, window, cx| {
                this.service
                    .update(cx, |service, cx| service.edit_as_json(window, cx));
            },
            cx,
        );
        let mut actions = vec![change_view.into_any_element()];
        if !copied.is_empty() {
            let value = copied.clone();
            actions.push(
                kit::button_of(
                    "copy-variables",
                    "Copy",
                    ButtonKind::Quiet,
                    ButtonState::Ready,
                    move |_, _, cx| {
                        kit::copy(&value, cx);
                        kit::announce("Copied to the clipboard.", cx);
                    },
                )
                .named(Some(words::VARIABLES_COPY.into()))
                .into_any_element(),
            );
        }
        actions.push(editing);
        let values = if self.as_text && !copied.is_empty() {
            kit::SelectableCode {
                id: "variable-text",
                name: words::VARIABLES,
                text: copied,
            }
            .into_any_element()
        } else {
            kit::column("variable-rows", kit::Gap::Small)
                .role(Role::List)
                .aria_label(words::VARIABLES)
                .children(rows)
                .children((!has_rows).then(|| said("no-variables", words::VARIABLES_EMPTY)))
                .into_any_element()
        };
        let attached: Vec<_> = databases
            .iter()
            .filter(|database| database.service_id == Some(service.id))
            .enumerate()
            .map(|(i, db)| {
                detail_panel::detail_value(
                    ("database", i).into(),
                    words::from_database(&db.spec.name),
                    database_value(db, service),
                    Some(kit::Symbol::Kind(Kind::Database)),
                    None,
                    cx,
                )
                .into_any_element()
            })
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
        let db = kit::column("database-rows", kit::Gap::Small)
            .role(Role::List)
            .aria_label(words::DATABASES)
            .children(attached)
            .children(status.map(|status| said("database-status", status)))
            .children(failure);
        kit::column("variables-pane", kit::Gap::Group)
            .child(detail_panel::detail_section(
                "environment-variables",
                words::VARIABLES,
                actions,
                values,
            ))
            .children(self.secrets(service, cx))
            .child(detail_panel::detail_section(
                "connected-databases",
                words::DATABASES,
                Vec::new(),
                db,
            ))
            .into_any_element()
    }
}
