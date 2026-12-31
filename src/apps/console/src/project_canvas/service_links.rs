//! A service can use another service's address through an ordinary setting.

use canaveral_sdk::types::{Id, ServiceResource};
use gpui_kit::{Context, Window};
use serde_json::{Value, json};

use super::{
    map::{Line, Thing},
    screen::ProjectCanvas,
    service_edits::ServiceEdit,
    text,
};
use crate::{
    canvas::ConnectionId,
    model::{errors, service_forms},
    screens::change_dialog::{self, Change, ChoiceSpec, FieldKind, FieldSpec, Form},
};

/// The project resolver answers service names in this zone. It still answers
/// the old zone for specs made before the change.
fn host_for(name: &str) -> String {
    format!("{name}.cvl")
}

pub(super) fn service_name(host: &str) -> Option<&str> {
    host.strip_suffix(".cvl")
        .or_else(|| host.strip_suffix(".cnv"))
}

/// Draw only saved settings that name a service we can see in this project.
pub(super) fn saved_lines<'a>(
    from: &'a ServiceResource,
    known: &'a [ServiceResource],
) -> impl Iterator<Item = Line> + 'a {
    from.spec
        .workload
        .config
        .containers
        .iter()
        .flat_map(|container| container.environment.iter().flatten())
        .filter_map(move |variable| {
            let name = service_name(&variable.value)?;
            let to = known
                .iter()
                .find(|to| to.id != from.id && to.spec.name == name)?;
            Some(Line {
                from: Thing::Service(from.id),
                to: Thing::Service(to.id),
            })
        })
}

#[derive(Clone)]
pub(super) struct LinkSetting {
    pub to: Id,
    pub container: String,
    pub variable: String,
    pub host: String,
    pub removes: bool,
    /// Kept only in memory. An existing setting could contain a credential.
    before: Option<String>,
}

impl LinkSetting {
    fn new(to: Id, container: String, variable: String, service: &str) -> Self {
        Self {
            to,
            container,
            variable,
            host: host_for(service),
            removes: false,
            before: None,
        }
    }

    pub(super) fn current<'a>(&self, spec: &'a Value) -> Option<&'a str> {
        let (_, container) = self.container(spec)?;
        container
            .get("environment")?
            .as_array()?
            .iter()
            .find(|var| var["name"] == self.variable)?
            .get("value")?
            .as_str()
    }

    fn container<'a>(&self, spec: &'a Value) -> Option<(usize, &'a Value)> {
        spec.pointer("/workload/config/containers")?
            .as_array()?
            .iter()
            .enumerate()
            .find(|(_, container)| container["name"] == self.container)
    }

    pub(super) fn same(&self, spec: &Value) -> bool {
        self.current(spec) == self.wanted()
    }

    pub(super) fn wanted(&self) -> Option<&str> {
        (!self.removes).then_some(self.host.as_str())
    }

    pub(super) fn conflicts(&self, spec: &Value) -> bool {
        self.container(spec).is_none() || self.current(spec) != self.before.as_deref()
    }

    pub(super) fn keep_mine(&mut self, spec: &Value) {
        self.before = self.current(spec).map(str::to_owned);
    }

    pub(super) fn apply(&self, spec: &mut Value) -> Option<()> {
        let (index, _) = self.container(spec)?;
        let container = spec.pointer_mut(&format!("/workload/config/containers/{index}"))?;
        let mut variables = container["environment"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        variables.retain(|var| var["name"] != self.variable);
        if let Some(host) = self.wanted() {
            variables.push(json!({ "name": self.variable, "value": host }));
        }
        container["environment"] = Value::Array(variables);
        Some(())
    }

    pub(super) fn line(&self, source: Id) -> Line {
        Line {
            from: Thing::Service(source),
            to: Thing::Service(self.to),
        }
    }

    pub(super) fn same_setting(&self, other: &Self) -> bool {
        self.container == other.container && self.variable == other.variable
    }

    pub(super) fn target_is(&self, service: &ServiceResource) -> bool {
        service.id == self.to && service_name(&self.host) == Some(&service.spec.name)
    }

    pub(super) fn write(&self) -> Option<Value> {
        // A recovered draft must compare against an empty setting. If a
        // previous value was accepted in conflict review, keep the draft in
        // memory until it is deployed or withdrawn.
        let expected = self.removes.then_some(self.host.as_str());
        (self.before.as_deref() == expected).then(|| {
            json!({
                "to": self.to, "container": self.container, "variable": self.variable,
                "host": self.host, "removes": self.removes,
            })
        })
    }

    pub(super) fn read(value: &Value) -> Option<Self> {
        let host = value["host"].as_str()?;
        service_name(host).filter(|name| service_forms::label(name))?;
        let variable = value["variable"].as_str()?.to_owned();
        if !valid_variable(&variable) {
            return None;
        }
        let removes = value["removes"].as_bool()?;
        Some(Self {
            to: value["to"].as_str()?.parse().ok()?,
            container: value["container"].as_str()?.to_owned(),
            variable,
            host: host.to_owned(),
            before: removes.then(|| host.to_owned()),
            removes,
        })
    }
}

fn valid_variable(name: &str) -> bool {
    let mut chars = name.bytes();
    name.len() <= 128
        && chars
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && chars.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

impl ProjectCanvas {
    pub(super) fn service_links_changed(&mut self, cx: &mut Context<Self>) {
        let removed = self
            .blocks()
            .map(|(blocks, view)| blocks.removed_service_lines(view.read(cx).canvas()));
        let mut edits = Vec::new();
        for line in removed.into_iter().flatten() {
            let Line {
                from: Thing::Service(from),
                to: Thing::Service(to),
            } = line
            else {
                continue;
            };
            let Some((source, target)) = self.service_of(from).zip(self.service_of(to)) else {
                continue;
            };
            let (organisation, project) = self.project_place();
            for container in &source.spec.workload.config.containers {
                for variable in container
                    .environment
                    .iter()
                    .flatten()
                    .filter(|variable| service_name(&variable.value) == Some(&target.spec.name))
                {
                    let setting = LinkSetting {
                        to,
                        container: container.name.clone(),
                        variable: variable.name.clone(),
                        host: variable.value.clone(),
                        before: Some(variable.value.clone()),
                        removes: true,
                    };
                    edits.push(ServiceEdit::link((organisation, project, from), setting));
                }
            }
        }
        self.reconcile_service_links(edits, cx);
    }

    pub(super) fn choose_service_setting(
        &mut self,
        connection: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let line = self.on_blocks(cx, |blocks, canvas| blocks.service_line(connection, canvas));
        let Some(Some(
            line @ Line {
                from: Thing::Service(from),
                to: Thing::Service(to),
            },
        )) = line
        else {
            return false;
        };
        self.on_blocks(cx, |blocks, canvas| {
            blocks.withdraw_binding(line, false, canvas);
        });
        let Some((source, target)) = self.service_of(from).zip(self.service_of(to)) else {
            crate::kit::announce(text::CREATE_SERVICES_FIRST, cx);
            return true;
        };
        if !self.can_change(cx) {
            return true;
        }
        let target = target.spec.name.clone();
        let names: Vec<_> = source
            .spec
            .workload
            .config
            .containers
            .iter()
            .map(|one| one.name.clone())
            .collect();
        if names.is_empty() {
            return true;
        }
        let (organisation, project) = self.project_place();
        let choice = ChoiceSpec {
            id: "container",
            name: text::CONTAINER,
            options: names
                .iter()
                .map(|name| (name.clone(), name.clone()))
                .collect(),
            selected: (names.len() == 1).then_some(0),
        };
        let form = Form {
            choices: if names.len() == 1 {
                Vec::new()
            } else {
                vec![choice]
            },
            note: vec![text::private_address_note(&host_for(&target))],
            ..Form::default()
        };
        let field = FieldSpec {
            id: "variable-name",
            label: text::ADDRESS_SETTING_NAME,
            kind: FieldKind::Line,
            secret: false,
            value: String::new(),
        };
        let change = Change::new(
            text::USE_SERVICE_ADDRESS,
            text::SERVICE_ADDRESS_WAITS,
            vec![field],
            text::ADD_TO_CHANGES,
            Box::new(move |values, cx| {
                let name = values.text[0].trim();
                if !valid_variable(name) {
                    return Err(errors::variable_name(name).at(0));
                }
                let index = if names.len() == 1 {
                    0
                } else {
                    values.choices[0].ok_or(errors::CHOICE_MISSING)?
                };
                let container = names.get(index).ok_or(errors::CHOICE_MISSING)?;
                let setting = LinkSetting::new(to, container.clone(), name.into(), &target);
                let edit = ServiceEdit::link((organisation, project, from), setting);
                if change_dialog::collect_canvas_service_edit(edit, cx) {
                    return Err(errors::NOTHING_CHANGED);
                }
                Err(errors::REOPEN_CHANGED)
            }),
        );
        change_dialog::open_form(change, form, None, window, cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_named_project_address_is_kept_as_a_local_link_draft() {
        let target = Id::from_u128(2);
        let mut link = LinkSetting::new(target, "main".into(), "API_HOST".into(), "api");
        let saved = link.write().unwrap();
        let restored = LinkSetting::read(&saved).unwrap();
        assert_eq!(restored.line(Id::from_u128(1)), link.line(Id::from_u128(1)));
        assert_eq!(restored.host, "api.cvl");
        let mut forged = saved;
        forged["host"] = json!("token-value");
        assert!(LinkSetting::read(&forged).is_none());
        let current = json!({
            "workload": { "config": { "containers": [{
                "name": "main",
                "environment": [{ "name": "API_HOST", "value": "a private previous value" }],
            }]}}
        });
        assert!(link.conflicts(&current));
        link.keep_mine(&current);
        assert!(link.write().is_none());
    }
}
