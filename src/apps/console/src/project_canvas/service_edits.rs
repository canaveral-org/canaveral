//! Service panel edits recorded against the fields that the form read.

use std::collections::BTreeSet;

use canaveral_sdk::types::Id;
use serde_json::{Value, json};

use super::{progress::Confirmation, service_links::LinkSetting};

#[derive(Clone)]
pub(crate) struct ServiceEdit {
    pub place: (Id, Id, Id),
    fields: Vec<Field>,
    pub(super) link: Option<LinkSetting>,
    missing_value: bool,
    missing_fields: BTreeSet<String>,
    reverted: BTreeSet<String>,
    link_reverted: bool,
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
            missing_value: false,
            missing_fields: BTreeSet::new(),
            reverted: BTreeSet::new(),
            link_reverted: false,
        }
    }

    pub(super) fn link(place: (Id, Id, Id), link: LinkSetting) -> Self {
        Self {
            place,
            fields: Vec::new(),
            link: Some(link),
            missing_value: false,
            missing_fields: BTreeSet::new(),
            reverted: BTreeSet::new(),
            link_reverted: false,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.link.is_none() && !self.incomplete()
    }

    pub(super) fn incomplete(&self) -> bool {
        self.missing_value || !self.missing_fields.is_empty()
    }

    pub(super) fn missing_reason(&self) -> Option<String> {
        if !self.incomplete() {
            return None;
        }
        let names: Vec<_> = self
            .missing_fields
            .iter()
            .filter_map(|path| variable_path(path))
            .map(|(container, name)| format!("{name} in {container}"))
            .collect();
        let need = super::text::VALUE_NOT_KEPT;
        Some(if names.is_empty() {
            need.into()
        } else {
            format!("{}: {need}", names.join(", "))
        })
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
        !self.incomplete()
            && self.link.as_ref().map_or_else(
                || {
                    self.fields
                        .iter()
                        .all(|field| field.matches(spec, field.value.as_ref()))
                },
                |link| link.same(spec),
            )
    }

    pub(super) fn conflicts(&self, spec: &Value) -> bool {
        self.link.as_ref().map_or_else(
            || {
                self.fields
                    .iter()
                    .any(|field| self.field_conflicts(field, spec))
            },
            |link| self.link_reverted || link.conflicts(spec),
        )
    }

    fn field_conflicts(&self, field: &Field, spec: &Value) -> bool {
        field.conflicts(spec)
            || (self.reverted.contains(&field.path) && !field.matches(spec, field.value.as_ref()))
    }

    pub(super) fn confirm_was_undone(&mut self, spec: &Value) {
        self.reverted = self
            .fields
            .iter()
            .filter(|field| !field.matches(spec, field.value.as_ref()))
            .map(|field| field.path.clone())
            .collect();
        self.link_reverted = self.link.as_ref().is_some_and(|link| !link.same(spec));
    }

    pub(super) fn review_conflicts(&self, spec: &Value) -> Vec<(Option<String>, String)> {
        if let Some(link) = &self.link {
            let mine = link.wanted();
            let theirs = link.current(spec);
            let reason = super::text::changed_variable(
                &link.container,
                &link.variable,
                (!is_sensitive(&link.variable, mine) && !is_sensitive(&link.variable, theirs))
                    .then_some((mine, theirs)),
            );
            return vec![(None, reason)];
        }
        self.fields
            .iter()
            .filter(|field| self.field_conflicts(field, spec))
            .map(|field| {
                let current = field.current(spec);
                let field_name = field.path.rsplit('/').next().unwrap_or_default();
                if let Some((container, variable)) = field.variable() {
                    let mine = field.value.as_ref().and_then(variable_value);
                    let theirs = current.and_then(variable_value);
                    let reason = super::text::changed_variable(
                        &container,
                        &variable,
                        (!is_sensitive(&variable, mine) && !is_sensitive(&variable, theirs))
                            .then_some((mine, theirs)),
                    );
                    return (Some(field.path.clone()), reason);
                }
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
                let reason = describe(field.value.as_ref())
                    .zip(describe(current))
                    .map_or_else(
                        || super::text::DRAFT_CONFLICT.into(),
                        |(mine, theirs)| super::text::changed_setting(&mine, &theirs),
                    );
                (Some(field.path.clone()), reason)
            })
            .collect()
    }

    pub(super) fn keep_mine(&mut self, spec: &Value, chosen: Option<&str>) {
        if let Some(link) = &mut self.link {
            link.keep_mine(spec);
            self.link_reverted = false;
        }
        for field in &mut self.fields {
            if chosen == Some(field.path.as_str()) {
                self.reverted.remove(&field.path);
                field.before = field.current(spec).cloned();
            }
        }
    }

    pub(super) fn take_theirs(&mut self, chosen: Option<&str>) {
        if let Some(chosen) = chosen {
            self.reverted.remove(chosen);
            self.fields.retain(|field| field.path != chosen);
        }
    }

    pub(super) fn apply(&self, spec: &mut Value) -> Option<()> {
        if self.incomplete() {
            return None;
        }
        if let Some(link) = &self.link {
            return link.apply(spec);
        }
        for field in &self.fields {
            field.apply(spec)?;
        }
        Some(())
    }

    pub(super) fn describes_variables(&self) -> bool {
        self.fields.iter().any(|field| field.variable().is_some())
    }

    /// Only typed numbers and switches may stay in the local draft file.
    /// Text fields can hold credentials, including values named as variables.
    pub(super) fn written(&self) -> Option<String> {
        let (organisation, project, service) = self.place;
        if let Some(link) = &self.link {
            if let Some(link) = link.write() {
                return Some(format!(
                    "service-edit {}\n",
                    json!({
                        "organisation": organisation, "project": project, "service": service,
                        "link": link,
                    })
                ));
            }
        }
        let mut missing = self.missing_value || self.link.is_some();
        let mut named = self.missing_fields.clone();
        let fields: Vec<_> = self
            .fields
            .iter()
            .filter_map(|field| {
                if field.safe_to_keep() {
                    Some(
                        json!({ "path": field.path, "before": field.before, "value": field.value }),
                    )
                } else {
                    if field.variable().is_some() {
                        named.insert(field.path.clone());
                    } else {
                        missing = true;
                    }
                    None
                }
            })
            .collect();
        (!fields.is_empty() || missing || !named.is_empty()).then(|| {
            format!(
                "service-edit {}\n",
                json!({
                    "organisation": organisation, "project": project, "service": service,
                    "fields": fields,
                    "byName": true, "missingValue": missing, "missingFields": named,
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
        let by_name = value["byName"] == true;
        let mut missing_value = value["missingValue"] == true;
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
                // Earlier versions stored a container ordinal. A saved index
                // cannot identify a container once a different spec is read.
                let safe = field.safe_to_keep() && (by_name || !field.path.starts_with(CONTAINERS));
                missing_value |= !safe;
                safe.then_some(field)
            })
            .collect();
        let missing_fields: BTreeSet<_> = value["missingFields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|path| variable_path(path).is_some())
            .map(str::to_owned)
            .collect();
        (!fields.is_empty() || missing_value || !missing_fields.is_empty()).then_some(Self {
            place,
            fields,
            link: None,
            missing_value,
            missing_fields,
            reverted: BTreeSet::new(),
            link_reverted: false,
        })
    }

    pub(super) fn recover_with(&mut self, next: &mut Self) {
        next.fields.retain(|field| {
            if self.missing_fields.remove(&field.path) {
                self.fields.push(field.clone());
                false
            } else {
                true
            }
        });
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
        before.missing_fields.retain(|name| {
            !self.fields.iter().any(|field| field.path == *name)
                && !self.link.as_ref().is_some_and(|link| {
                    variable_path(name).is_some_and(|(container, variable)| {
                        container == link.container && variable == link.variable
                    })
                })
        });
        // A pre-name record with no saved fields has no content that can
        // accidentally deploy when a replacement variable edit arrives.
        if before.missing_value && before.fields.is_empty() && self.describes_variables() {
            before.missing_value = false;
        }
        before
            .fields
            .retain(|earlier| !self.fields.iter().any(|later| later.path == earlier.path));
    }
}

impl Field {
    fn safe_to_keep(&self) -> bool {
        if self.variable().is_some_and(|(_, name)| {
            self.before
                .iter()
                .chain(&self.value)
                .any(|value| is_sensitive(&name, variable_value(value)))
        }) {
            return false;
        }
        let Some(tail) = self.path.strip_prefix("/workload/config/") else {
            return false;
        };
        let parts: Vec<_> = tail.split('/').collect();
        let values = self.before.iter().chain(&self.value);
        match parts.as_slice() {
            ["stopped" | "internetAccess"] => values.into_iter().all(Value::is_boolean),
            ["replicas"] => values.into_iter().all(Value::is_u64),
            [
                "containers",
                _,
                "resources",
                "cpuMillicores" | "memoryBytes" | "diskBytes" | "gpuMemoryBytes",
            ] => values.into_iter().all(Value::is_u64),
            _ => false,
        }
    }

    fn matches(&self, spec: &Value, value: Option<&Value>) -> bool {
        let present = |value: &Value| !value.is_null();
        self.current(spec).filter(|value| present(value)) == value.filter(|value| present(value))
    }

    fn conflicts(&self, spec: &Value) -> bool {
        !self.matches(spec, self.before.as_ref()) && !self.matches(spec, self.value.as_ref())
    }

    fn current<'a>(&self, spec: &'a Value) -> Option<&'a Value> {
        let mut current = spec;
        for part in self.path.split('/').skip(1).map(unescape) {
            current = if let Some(items) = current.as_array() {
                items.iter().find(|item| item["name"] == part)?
            } else {
                current.get(&part)?
            };
        }
        Some(current)
    }

    fn apply(&self, spec: &mut Value) -> Option<()> {
        let (parent, field) = self.path.rsplit_once('/')?;
        let mut current = spec;
        for part in parent.split('/').skip(1).map(unescape) {
            current = match current {
                Value::Array(items) => items.iter_mut().find(|item| item["name"] == part)?,
                Value::Object(map) => {
                    if part == "environment" {
                        let list = map.entry(part).or_insert_with(|| json!([]));
                        if list.is_null() {
                            *list = json!([]);
                        }
                        list
                    } else {
                        map.get_mut(&part)?
                    }
                }
                _ => return None,
            };
        }
        let name = unescape(field);
        match current {
            Value::Object(object) => {
                object.insert(name, self.value.clone().unwrap_or(Value::Null));
            }
            Value::Array(items) => {
                let found = items.iter().position(|item| item["name"] == name);
                match (found, &self.value) {
                    (Some(index), Some(value)) => items[index] = value.clone(),
                    (None, Some(value)) => items.push(value.clone()),
                    (Some(index), None) => {
                        items.remove(index);
                    }
                    (None, None) => {}
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn variable(&self) -> Option<(String, String)> {
        variable_path(&self.path)
    }
}

const CONTAINERS: &str = "/workload/config/containers/";

fn variable_path(path: &str) -> Option<(String, String)> {
    let (container, variable) = path.strip_prefix(CONTAINERS)?.split_once("/environment/")?;
    (!container.is_empty() && !variable.is_empty() && !variable.contains('/'))
        .then(|| (unescape(container), unescape(variable)))
}

fn unescape(part: &str) -> String {
    part.replace("~1", "/").replace("~0", "~")
}

fn escape(part: &str) -> String {
    part.replace('~', "~0").replace('/', "~1")
}

fn variable_value(variable: &Value) -> Option<&str> {
    variable.get("value")?.as_str()
}

fn is_sensitive(name: &str, value: Option<&str>) -> bool {
    const WORDS: &[&str] = &[
        "pass",
        "passwd",
        "passphrase",
        "pwd",
        "private",
        "pin",
        "key",
        "apikey",
        "privatekey",
        "auth",
        "credential",
        "credentials",
        "cookie",
        "dsn",
    ];
    const SUFFIXES: &[&str] = &[
        "password",
        "passwords",
        "secret",
        "secrets",
        "token",
        "tokens",
    ];
    const PREFIXES: &[&str] = &["sk-", "ghp_", "github_pat_", "eyj", "akia", "asia", "xox"];
    let name = name.to_ascii_lowercase();
    name.split(|character: char| !character.is_ascii_alphanumeric())
        .any(|part| WORDS.contains(&part) || SUFFIXES.iter().any(|suffix| part.ends_with(suffix)))
        || value.is_some_and(|value| {
            let lower = value.to_ascii_lowercase();
            let random_key = value.len() >= 20
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
                && value.bytes().any(|byte| byte.is_ascii_digit())
                && value.bytes().any(|byte| byte.is_ascii_uppercase())
                && value.bytes().any(|byte| byte.is_ascii_lowercase());
            random_key
                || value.len() > 32
                || value.contains(['@', '=', '\n', '\r'])
                || lower.contains("bearer ")
                || lower.contains("://")
                || PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
        })
}

fn difference(path: &str, before: Option<&Value>, value: Option<&Value>, fields: &mut Vec<Field>) {
    if before == value {
        return;
    }
    let containers = path == CONTAINERS.trim_end_matches('/');
    let environment = path.starts_with(CONTAINERS) && path.ends_with("/environment");
    if containers || environment {
        let before = before
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let after = value
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let names: BTreeSet<_> = before
            .iter()
            .chain(after)
            .filter_map(|item| item["name"].as_str())
            .collect();
        for name in names {
            let old = before.iter().find(|item| item["name"] == name);
            let new = after.iter().find(|item| item["name"] == name);
            let path = format!("{path}/{}", escape(name));
            if containers {
                difference(&path, old, new, fields);
            } else if old != new {
                fields.push(Field {
                    path,
                    before: old.cloned(),
                    value: new.cloned(),
                });
            }
        }
        return;
    }
    match (before, value) {
        (Some(Value::Object(before)), Some(Value::Object(value))) => {
            for name in before
                .keys()
                .chain(value.keys().filter(|name| !before.contains_key(*name)))
            {
                let part = escape(name);
                difference(
                    &format!("{path}/{part}"),
                    before.get(name),
                    value.get(name),
                    fields,
                );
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
    Reading(Confirmation),
    Failed(String),
    Conflict,
}

pub(super) struct EditDraft {
    pub edit: ServiceEdit,
    pub state: EditState,
}

impl EditDraft {
    pub(super) fn ready(&self) -> bool {
        !self.edit.incomplete()
            && (matches!(self.state, EditState::Draft | EditState::Failed(_))
                || matches!(self.state, EditState::Reading(read) if read.expired))
    }

    pub(super) fn busy(&self) -> bool {
        matches!(self.state, EditState::Sent)
            || matches!(self.state, EditState::Reading(read) if !read.expired)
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
        assert!(written.contains("/environment/KEY"));
        assert!(!written.contains("original-value"));
        assert!(!written.contains("waiting-value"));
        let restored = ServiceEdit::read(written.trim_end()).unwrap();
        let mut applied = before.clone();
        assert!(restored.incomplete());
        assert!(restored.apply(&mut applied).is_none());
        assert_eq!(applied, before);
        assert_eq!(restored.written(), Some(written));
    }

    fn spec(variables: &[(&str, &str)]) -> Value {
        let variables: Vec<_> = variables
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
        json!({ "workload": { "config": { "containers": [
            { "name": "main", "environment": variables },
            { "name": "worker", "environment": [{ "name": "B", "value": "worker-value" }] },
        ] } } })
    }

    fn editing(before: &Value, wanted: &Value) -> ServiceEdit {
        let id = "46000000-0000-4000-8000-000000000001".parse().unwrap();
        ServiceEdit::new((id, id, id), before, wanted)
    }

    #[test]
    fn variables_are_matched_by_name_across_reordered_containers_and_concurrent_add_or_remove() {
        let before = spec(&[("A", "true"), ("B", "true")]);
        let wanted = spec(&[("A", "true"), ("B", "false"), ("MINE", "1")]);
        let mut theirs = spec(&[("THEIRS", "2"), ("B", "true")]);
        theirs["workload"]["config"]["containers"]
            .as_array_mut()
            .unwrap()
            .swap(0, 1);
        let edit = editing(&before, &wanted);
        assert!(!edit.conflicts(&theirs));
        edit.apply(&mut theirs).unwrap();
        let containers = &theirs["workload"]["config"]["containers"];
        assert_eq!(
            containers[0]["environment"],
            json!([{ "name": "B", "value": "worker-value" }])
        );
        assert_eq!(
            containers[1]["environment"],
            json!([
                { "name": "THEIRS", "value": "2" }, { "name": "B", "value": "false" }, { "name": "MINE", "value": "1" },
            ])
        );
    }

    #[test]
    fn resolving_a_named_conflict_keeps_disjoint_edits_and_redacts_values_that_look_secret() {
        let before = spec(&[
            ("REGION", "west"),
            ("OTHER", "false"),
            ("TOKEN", "old"),
            ("ADDRESS", "db"),
        ]);
        let wanted = spec(&[
            ("REGION", "north"),
            ("OTHER", "true"),
            ("TOKEN", "my private value"),
            ("ADDRESS", "new"),
        ]);
        let theirs = spec(&[
            ("NEW", "preserved"),
            ("REGION", "south"),
            ("OTHER", "false"),
            ("TOKEN", "theirs private"),
            ("ADDRESS", "postgres://name:sensitive@db"),
        ]);
        let mut edit = editing(&before, &wanted);
        assert!(edit.conflicts(&theirs));
        let conflicts = edit.review_conflicts(&theirs);
        let said = conflicts
            .iter()
            .map(|(_, reason)| reason.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        for word in ["REGION", "north", "south", "TOKEN", "ADDRESS"] {
            assert!(said.contains(word), "{said}");
        }
        for word in [
            "my private value",
            "theirs private",
            "postgres://",
            "sensitive",
        ] {
            assert!(!said.contains(word), "{said}");
        }
        let mut keeping = edit.clone();
        let region = conflicts
            .iter()
            .find(|(path, _)| path.as_ref().is_some_and(|path| path.ends_with("/REGION")))
            .unwrap();
        keeping.keep_mine(&theirs, region.0.as_deref());
        assert!(
            keeping.conflicts(&theirs),
            "the other two variables still need a decision"
        );
        for (path, _) in &conflicts {
            keeping.keep_mine(&theirs, path.as_deref());
        }
        assert!(!keeping.conflicts(&theirs));
        let mut sent = theirs.clone();
        keeping.apply(&mut sent).unwrap();
        assert_eq!(
            sent,
            spec(&[
                ("NEW", "preserved"),
                ("REGION", "north"),
                ("OTHER", "true"),
                ("TOKEN", "my private value"),
                ("ADDRESS", "new")
            ])
        );
        edit.take_theirs(region.0.as_deref());
        assert!(edit.conflicts(&theirs));
        for (path, _) in &conflicts {
            edit.take_theirs(path.as_deref());
        }
        let mut sent = theirs;
        edit.apply(&mut sent).unwrap();
        assert_eq!(
            sent,
            spec(&[
                ("NEW", "preserved"),
                ("REGION", "south"),
                ("OTHER", "true"),
                ("TOKEN", "theirs private"),
                ("ADDRESS", "postgres://name:sensitive@db")
            ])
        );
    }

    #[test]
    fn sensitive_words_and_suffixes_in_variable_names_are_hidden() {
        for name in [
            "PIN",
            "APP_PIN",
            "API_TOKEN",
            "PASSWORD",
            "PGPASSWORD",
            "DBPASSWORD",
            "dbPassword",
            "clientSecret",
            "authToken",
            "SECRETS",
            "clientSecrets",
            "dbPasswords",
            "refreshTokens",
            "tls-private-key",
            "Db_Dsn",
        ] {
            assert!(is_sensitive(name, Some("ordinary")), "{name}");
        }
        for name in [
            "SHIPPING_HOST",
            "PING_URL",
            "PASSWORDLESS",
            "KEYBOARD",
            "AUTHOR",
            "BYPASS",
        ] {
            assert!(!is_sensitive(name, Some("ordinary")), "{name}");
        }
        assert!(is_sensitive("PING_URL", Some("Bearer actual-secret")));
    }

    #[test]
    fn an_old_container_ordinal_cannot_overwrite_the_wrong_container() {
        let record = json!({
            "organisation": "46000000-0000-4000-8000-000000000001",
            "project": "46000000-0000-4000-8000-000000000001",
            "service": "46000000-0000-4000-8000-000000000001",
            "fields": [{ "path": "/workload/config/containers/0/resources/cpuMillicores", "before": 100, "value": 500 }],
        });
        let restored = ServiceEdit::read(&format!("service-edit {record}")).unwrap();
        assert!(restored.incomplete());
        assert!(restored.apply(&mut spec(&[])).is_none());
    }
}
