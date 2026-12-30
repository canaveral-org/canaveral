//! The choices people make for the settings in [`crate::settings`], and the
//! record of every change. Nothing here reads the registry's ranges: voters
//! with a different list must apply the same change in the same way.

use super::*;
use crate::apply::identity::account_name;
use crate::settings::{
    join_defaults, list, Setting, SettingChange, SettingChangeActor, SettingChoice, SettingChoices,
    SettingEdit, SettingList, SettingValue, SettingsPlace, JOIN_BUDGETS, JOIN_ROLES,
};

/// What `place` chose. A cluster that chose join defaults before settings
/// existed keeps them: they stay in their own row until the next change.
fn choices(reader: &impl Reader, place: SettingsPlace) -> StorageResult<SettingChoices> {
    let mut choices = match reader.get(&RecordKey::Settings(place))? {
        None => SettingChoices::default(),
        Some(Record::Settings(choices)) => choices,
        _ => return Err(StoreError::Corrupt),
    };
    if place == SettingsPlace::Cluster {
        match reader.get(&RecordKey::NodeDefaults)? {
            None => {}
            Some(Record::Resource(Resource::NodeDefaults(earlier))) => {
                choices.version = earlier.version;
                for (key, value) in join_values(&earlier.roles, earlier.budgets) {
                    choices.choices.insert(key, chosen(value));
                }
            }
            _ => return Err(StoreError::Corrupt),
        }
    }
    Ok(choices)
}

fn join_values(roles: &NodeRoles, budgets: NodeBudgets) -> [(String, SettingValue); 2] {
    [
        (
            JOIN_ROLES.key.into(),
            SettingValue::NodeRoles(roles.clone()),
        ),
        (JOIN_BUDGETS.key.into(), SettingValue::NodeBudgets(budgets)),
    ]
}

fn chosen(value: SettingValue) -> SettingChoice {
    SettingChoice {
        value: Some(value),
        limits: None,
    }
}

pub(in crate::apply) fn node_defaults(reader: &impl Reader) -> StorageResult<NodeDefaults> {
    let choices = choices(reader, SettingsPlace::Cluster)?;
    let (roles, budgets) = join_defaults(&choices);
    Ok(NodeDefaults {
        roles,
        budgets,
        version: choices.version,
    })
}

pub(in crate::apply) fn integer_in_use(
    reader: &impl Reader,
    setting: &Setting,
    narrower: SettingsPlace,
) -> StorageResult<u64> {
    setting
        .integer_in_use(
            &choices(reader, SettingsPlace::Cluster)?,
            &choices(reader, narrower)?,
        )
        .ok_or(StoreError::Corrupt)
}

pub(in crate::apply) fn view(
    reader: &impl Reader,
    identity: Identity,
    place: SettingsPlace,
) -> Decision<SettingList> {
    // The daemon itself reads the values it uses.
    if !matches!(identity, Identity::Internal) {
        let (operation, target) = match place {
            SettingsPlace::Cluster => (OperationId::ListSettings, Target::Installation),
            SettingsPlace::Machine { .. } => (OperationId::ListNodeSettings, Target::Installation),
            SettingsPlace::Project { project } => (
                OperationId::ListProjectSettings,
                Target::Object(project_object(project)),
            ),
        };
        check(reader, identity, route(operation).action(), target)?;
    }
    exists(reader, place)?;
    let cluster = choices(reader, SettingsPlace::Cluster)?;
    let narrower = match place {
        SettingsPlace::Cluster => None,
        place => Some(choices(reader, place)?),
    };
    Ok(list(place, &cluster, narrower.as_ref()))
}

fn exists(reader: &impl Reader, place: SettingsPlace) -> Decision<()> {
    match place {
        SettingsPlace::Cluster => {}
        SettingsPlace::Project { project } => {
            required(reader, project_object(project))?;
        }
        SettingsPlace::Machine { node_id } => {
            let Resource::Node(node) = required(reader, obj(Collection::Nodes, node_id))? else {
                return Err(StoreError::Corrupt.into());
            };
            if node.cluster.state == NodeState::Removed {
                return Err(ErrorCode::NotFound.into());
            }
        }
    }
    Ok(())
}

/// The edits of one command, collected into one write per row.
struct Change<'a, R> {
    reader: &'a R,
    place: SettingsPlace,
    choices: SettingChoices,
    changed: Vec<(String, SettingChoice, SettingChoice)>,
}

impl<'a, R: Reader> Change<'a, R> {
    fn new(reader: &'a R, place: SettingsPlace, version: Option<Version>) -> Decision<Self> {
        exists(reader, place)?;
        let choices = choices(reader, place)?;
        expect_version(choices.version, version)?;
        Ok(Self {
            reader,
            place,
            choices,
            changed: Vec::new(),
        })
    }

    fn edit(&mut self, key: &str, edit: SettingEdit) -> Decision<()> {
        if !crate::settings::is_key(key) {
            return Err(ErrorCode::InvalidRequest.into());
        }
        let before = self.choices.choices.get(key).cloned().unwrap_or_default();
        let after = match edit {
            SettingEdit::Reset => SettingChoice::default(),
            SettingEdit::Choose(choice) => {
                let after = SettingChoice {
                    value: choice.value.clone().or_else(|| before.value.clone()),
                    limits: choice.limits.or(before.limits),
                };
                let limits = match self.place {
                    SettingsPlace::Cluster => after.limits,
                    _ if after.limits.is_some() => return Err(ErrorCode::SettingLevel.into()),
                    _ => choices(self.reader, SettingsPlace::Cluster)?
                        .choices
                        .get(key)
                        .and_then(|choice| choice.limits),
                };
                if let (Some(SettingValue::Integer(value)), Some(limits)) = (choice.value, limits) {
                    if !limits.contain(value) {
                        return Err(ErrorCode::SettingOutsideLimits.into());
                    }
                }
                after
            }
        };
        if before == after {
            return Ok(());
        }
        if after == SettingChoice::default() {
            self.choices.choices.remove(key);
        } else {
            self.choices.choices.insert(key.into(), after.clone());
        }
        self.changed.push((key.into(), before, after));
        Ok(())
    }

    /// Writes the choices and one history row per changed setting. An edit
    /// that changes nothing writes nothing.
    fn write(
        mut self,
        plan: &mut Plan,
        identity: Identity,
        proposed_at: Timestamp,
    ) -> Decision<Version> {
        if self.changed.is_empty() {
            return Ok(self.choices.version);
        }
        self.choices.version = self
            .choices
            .version
            .checked_add(1)
            .ok_or(StoreError::Corrupt)?;
        let version = self.choices.version;
        if self.place == SettingsPlace::Cluster {
            plan.put(RecordKey::NodeDefaults, Record::Pruned);
        }
        plan.put(
            RecordKey::Settings(self.place),
            Record::Settings(self.choices),
        );

        let account_id = identity.account().ok_or(StoreError::Corrupt)?;
        let changed_by = SettingChangeActor {
            account_id,
            display_name: account_name(self.reader, account_id)?,
        };
        let collection = Collection::SettingChanges {
            project: match self.place {
                SettingsPlace::Project { project } => Some(project),
                SettingsPlace::Cluster | SettingsPlace::Machine { .. } => None,
            },
        };
        // Lists sort by ascending ID. Counting down puts the newest first.
        let mut id = self
            .reader
            .next_object_id(collection, None)?
            .map_or(u128::MAX, |id| id.as_u128());
        for (key, from, to) in self.changed {
            id = id
                .checked_sub(1)
                .filter(|id| *id != 0)
                .ok_or(StoreError::Corrupt)?;
            let id = Uuid::from_u128(id);
            plan.put(
                RecordKey::Subject(Subject::Object(obj(collection, id))),
                Record::Resource(Resource::SettingChange(Box::new(SettingChange {
                    id,
                    key,
                    place: self.place,
                    changed_by: changed_by.clone(),
                    from,
                    to,
                    changed_at: proposed_at,
                }))),
            );
        }
        Ok(version)
    }
}

/// `proposed_at` is the wall clock of the server that took the change. The
/// committed clock stands still while the daemon is stopped.
pub(super) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    version: Option<Version>,
    mutation: &Mutation,
    proposed_at: Timestamp,
) -> Decision<Plan> {
    match mutation {
        Mutation::ChangeSetting { place, key, edit } => {
            let mut change = Change::new(reader, *place, version)?;
            change.edit(key, edit.clone())?;
            let mut plan = Plan::new(Applied::Empty);
            change.write(&mut plan, identity, proposed_at)?;
            Ok(plan)
        }
        Mutation::ChangeJoinDefaults { roles, budgets } => {
            let mut change = Change::new(reader, SettingsPlace::Cluster, version)?;
            for (key, value) in join_values(roles, *budgets) {
                change.edit(&key, SettingEdit::Choose(chosen(value)))?;
            }
            let mut plan = Plan::new(Applied::Empty);
            let version = change.write(&mut plan, identity, proposed_at)?;
            plan.outcome = Applied::Resource(Resource::NodeDefaults(NodeDefaults {
                roles: roles.clone(),
                budgets: *budgets,
                version,
            }));
            Ok(plan)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// Forgets what a removed project or machine chose. Its history stays. One
/// that chose nothing stages no write, so earlier log entries keep theirs.
pub(in crate::apply) fn forget(
    plan: &mut Plan,
    reader: &impl Reader,
    place: SettingsPlace,
) -> StorageResult<()> {
    let key = RecordKey::Settings(place);
    if reader.get(&key)?.is_some() {
        plan.put(key, Record::Pruned);
    }
    Ok(())
}
