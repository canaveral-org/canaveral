//! Service panel edits recorded against the fields that the form read.

use canaveral_sdk::types::Id;
use serde_json::{json, Value};

use super::service_links::LinkSetting;

#[derive(Clone)]
pub(crate) struct ServiceEdit {
    pub place: (Id, Id, Id),
    fields: Vec<Field>,
    pub(super) link: Option<LinkSetting>,
}

#[derive(Clone)]
pub(crate) struct Field {
    path: String,
    before: Option<Value>,
    value: Option<Value>,
}

impl ServiceEdit {
    pub(crate) fn new(place: (Id, Id, Id), before: &Value, spec: &Value) -> Self {
        let mut fields = Vec::new();
        difference("", Some(before), Some(spec), &mut fields);
        Self {
            place,
            fields,
            link: None,
        }
    }

    pub(super) fn link(place: (Id, Id, Id), link: LinkSetting) -> Self {
        Self {
            place,
            fields: Vec::new(),
            link: Some(link),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.link.is_none()
    }

    pub(super) fn changes_workload(&self) -> bool {
        self.link.is_some()
            || self
                .fields
                .iter()
                .any(|field| field.path.starts_with("/workload/"))
    }

    pub(super) fn changes_stopped(&self) -> Option<bool> {
        self.fields
            .iter()
            .find(|field| field.path == "/workload/config/stopped")
            .map(|field| {
                field
                    .value
                    .as_ref()
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
    }

    pub(super) fn same(&self, spec: &Value) -> bool {
        self.link.as_ref().map_or_else(
            || {
                self.fields
                    .iter()
                    .all(|field| field.matches(spec, &field.value))
            },
            |link| link.same(spec),
        )
    }

    pub(super) fn conflicts(&self, spec: &Value) -> bool {
        self.link.as_ref().map_or_else(
            || {
                self.fields.iter().any(|field| {
                    !field.matches(spec, &field.before) && !field.matches(spec, &field.value)
                })
            },
            |link| link.conflicts(spec),
        )
    }

    pub(super) fn review_conflict(&self, spec: &Value) -> Option<String> {
        if let Some(link) = &self.link {
            return Some(super::text::address_setting_changed(&link.variable));
        }
        let mut notes = Vec::new();
        for field in &self.fields {
            if field.matches(spec, &field.before) || field.matches(spec, &field.value) {
                continue;
            }
            let current = spec.pointer(&field.path);
            let field_name = field.path.rsplit('/').next().unwrap_or_default();
            let describe = |value: Option<&Value>| match field_name {
                "internetAccess" => Some(if value.and_then(Value::as_bool) == Some(true) {
                    super::text::INTERNET_ALLOWED.to_owned()
                } else {
                    super::text::INTERNET_BLOCKED.to_owned()
                }),
                "stopped" => Some(if value.and_then(Value::as_bool) == Some(true) {
                    super::text::SERVICE_STOPPED.to_owned()
                } else {
                    super::text::SERVICE_RUNNING.to_owned()
                }),
                "replicas" => value
                    .and_then(Value::as_u64)
                    .map(super::text::desired_copies),
                _ => None,
            };
            if let Some((mine, theirs)) = describe(field.value.as_ref()).zip(describe(current)) {
                notes.push(super::text::changed_setting(&mine, &theirs));
            }
        }
        (!notes.is_empty()).then(|| notes.join(" "))
    }

    pub(super) fn keep_mine(&mut self, spec: &Value) {
        if let Some(link) = &mut self.link {
            link.keep_mine(spec);
        }
        for field in &mut self.fields {
            field.before = spec.pointer(&field.path).cloned();
        }
    }

    pub(super) fn apply(&self, spec: &mut Value) -> Option<()> {
        if let Some(link) = &self.link {
            return link.apply(spec);
        }
        for field in &self.fields {
            let (parent, name) = field.path.rsplit_once('/')?;
            let parent = spec.pointer_mut(parent)?;
            let name = name.replace("~1", "/").replace("~0", "~");
            let value = field.value.clone().unwrap_or(Value::Null);
            match parent {
                Value::Object(object) => {
                    object.insert(name, value);
                }
                Value::Array(values) => {
                    *values.get_mut(name.parse::<usize>().ok()?)? = value;
                }
                _ => return None,
            }
        }
        Some(())
    }

    pub(super) fn describes_variables(&self) -> bool {
        self.fields
            .iter()
            .any(|field| field.path.contains("/environment"))
    }

    /// Only typed numbers and switches may stay in the local draft file.
    /// Text fields can hold credentials, including values named as variables.
    pub(super) fn written(&self) -> Option<String> {
        let (organisation, project, service) = self.place;
        if let Some(link) = &self.link {
            let link = link.write()?;
            return Some(format!(
                "service-edit {}\n",
                json!({
                    "organisation": organisation, "project": project, "service": service,
                    "link": link,
                })
            ));
        }
        let fields: Vec<_> = self
            .fields
            .iter()
            .filter(|field| field.safe_to_keep())
            .map(
                |field| json!({ "path": field.path, "before": field.before, "value": field.value }),
            )
            .collect();
        (!fields.is_empty()).then(|| {
            format!(
                "service-edit {}\n",
                json!({
                    "organisation": organisation, "project": project, "service": service,
                    "fields": fields,
                })
            )
        })
    }

    pub(super) fn read(line: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(line.strip_prefix("service-edit ")?).ok()?;
        let id = |key| value.get(key)?.as_str()?.parse().ok();
        let place = (id("organisation")?, id("project")?, id("service")?);
        if let Some(link) = value.get("link").and_then(LinkSetting::read) {
            return Some(Self::link(place, link));
        }
        let fields: Vec<_> = value
            .get("fields")?
            .as_array()?
            .iter()
            .filter_map(|field| {
                let field = Field {
                    path: field.get("path")?.as_str()?.to_owned(),
                    before: field
                        .get("before")
                        .filter(|value| !value.is_null())
                        .cloned(),
                    value: field.get("value").filter(|value| !value.is_null()).cloned(),
                };
                field.safe_to_keep().then_some(field)
            })
            .collect();
        (!fields.is_empty()).then_some(Self {
            place,
            fields,
            link: None,
        })
    }

    /// Later forms decide a field again without editing the other waiting fields.
    pub(super) fn supersede(&self, before: &mut Self) {
        if self
            .link
            .as_ref()
            .zip(before.link.as_ref())
            .is_some_and(|(new, old)| new.same_setting(old))
        {
            before.link = None;
        }
        if self
            .link
            .as_ref()
            .zip(before.link.as_ref())
            .is_some_and(|(new, old)| {
                (new.container.as_str(), new.variable.as_str())
                    == (old.container.as_str(), old.variable.as_str())
            })
        {
            before.link = None;
        }
        before
            .fields
            .retain(|earlier| !self.fields.iter().any(|later| later.path == earlier.path));
    }
}

impl Field {
    fn safe_to_keep(&self) -> bool {
        let Some(tail) = self.path.strip_prefix("/workload/config/") else {
            return false;
        };
        let parts: Vec<_> = tail.split('/').collect();
        let values = self.before.iter().chain(&self.value);
        match parts.as_slice() {
            ["stopped" | "internetAccess"] => values.into_iter().all(Value::is_boolean),
            ["replicas"] => values.into_iter().all(Value::is_u64),
            ["containers", index, "resources", "cpuMillicores" | "memoryBytes" | "diskBytes" | "gpuMemoryBytes"]
                if index.parse::<usize>().is_ok() =>
            {
                values.into_iter().all(Value::is_u64)
            }
            _ => false,
        }
    }

    fn matches(&self, spec: &Value, value: &Option<Value>) -> bool {
        let present = |value: &Value| !value.is_null();
        spec.pointer(&self.path).filter(|value| present(value))
            == value.as_ref().filter(|value| present(value))
    }
}

fn difference(path: &str, before: Option<&Value>, value: Option<&Value>, fields: &mut Vec<Field>) {
    if before == value {
        return;
    }
    match (before, value) {
        (Some(Value::Object(before)), Some(Value::Object(value))) => {
            for name in before
                .keys()
                .chain(value.keys().filter(|name| !before.contains_key(*name)))
            {
                let part = name.replace('~', "~0").replace('/', "~1");
                difference(
                    &format!("{path}/{part}"),
                    before.get(name),
                    value.get(name),
                    fields,
                );
            }
        }
        (Some(Value::Array(before)), Some(Value::Array(value)))
            if before.len() == value.len()
                && before
                    .iter()
                    .zip(value)
                    .all(|(a, b)| a.get("name") == b.get("name")) =>
        {
            for (index, (a, b)) in before.iter().zip(value).enumerate() {
                difference(&format!("{path}/{index}"), Some(a), Some(b), fields);
            }
        }
        _ => fields.push(Field {
            path: path.into(),
            before: before.cloned(),
            value: value.cloned(),
        }),
    }
}

#[derive(Clone, Debug)]
pub(super) enum EditState {
    Draft,
    Sent,
    Reading,
    Failed(String),
    Conflict,
}

pub(super) struct EditDraft {
    pub edit: ServiceEdit,
    pub state: EditState,
}

impl EditDraft {
    pub fn busy(&self) -> bool {
        matches!(self.state, EditState::Sent | EditState::Reading)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_panel_draft_keeps_typed_settings_and_omits_variable_values() {
        let id = "46000000-0000-4000-8000-000000000001".parse().unwrap();
        let before = json!({
            "workload": { "config": {
                "replicas": 1,
                "containers": [{ "name": "main", "environment": [{ "name": "KEY", "value": "original-value" }] }]
            } }
        });
        let mut wanted = before.clone();
        wanted["workload"]["config"]["replicas"] = json!(2);
        wanted["workload"]["config"]["containers"][0]["environment"][0]["value"] =
            json!("waiting-value");
        let edit = ServiceEdit::new((id, id, id), &before, &wanted);
        let written = edit.written().unwrap();
        assert!(!written.contains("KEY"));
        assert!(!written.contains("original-value"));
        assert!(!written.contains("waiting-value"));
        let restored = ServiceEdit::read(written.trim_end()).unwrap();
        let mut applied = before.clone();
        restored.apply(&mut applied).unwrap();
        assert_eq!(applied["workload"]["config"]["replicas"], 2);
        assert_eq!(
            applied["workload"]["config"]["containers"],
            before["workload"]["config"]["containers"]
        );
        let mut changed = before;
        changed["workload"]["config"]["replicas"] = json!(4);
        assert!(restored.conflicts(&changed));
    }
}
