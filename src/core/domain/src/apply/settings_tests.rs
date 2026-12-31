//! CVRL-311 through real apply: who may choose a setting and where, the
//! limits of the cluster, back to our default, and the record of changes.

use super::*;
use crate::settings::{
    self, SettingChange, SettingChoices, SettingLimits, SettingView, SettingsPlace,
};
use serde_json::{Value, json};

const RETENTION: &str = "paused_microvm.retention";
const DISK: &str = "paused_microvm.disk_budget";
const RESOLVERS: &str = "internet_access.dns_resolvers";
const MACHINE: SettingsPlace = SettingsPlace::Machine {
    node_id: HOST.node_id,
};
const PROJECT: ProjectScope = ProjectScope {
    organisation_id: Uuid::from_u128(300),
    project_id: Uuid::from_u128(301),
};
const IN_PROJECT: SettingsPlace = SettingsPlace::Project { project: PROJECT };

struct Cluster {
    tx: MemoryTransaction,
    people: Vec<(Who, Actor)>,
    sequence: u64,
}

impl Cluster {
    fn new() -> Self {
        let (mut tx, operator) = fixture();
        let people = actors(&mut tx, operator);
        Self {
            tx,
            people,
            sequence: 500,
        }
    }

    fn actor(&self, who: Who) -> Actor {
        self.people.iter().find(|entry| entry.0 == who).unwrap().1
    }

    fn send(&mut self, who: Who, version: Option<Version>, mutation: Mutation) -> Applied {
        self.sequence += 1;
        let actor = self.actor(who);
        run(
            &mut self.tx,
            command(actor, self.sequence, version, mutation),
        )
    }

    fn version(&self, place: SettingsPlace) -> Version {
        self.list(Who::Internal, place).unwrap().version
    }

    fn change(
        &mut self,
        who: Who,
        place: SettingsPlace,
        key: &str,
        value: Option<Value>,
        limits: Option<(u64, u64)>,
    ) -> Applied {
        let limits = limits.map(|(minimum, maximum)| SettingLimits {
            minimum: Some(minimum),
            maximum: Some(maximum),
        });
        let reset = value.is_none() && limits.is_none();
        let edit = settings::edit(place, key, reset, value, limits).unwrap();
        let version = self.version(place);
        self.send(
            who,
            Some(version),
            Mutation::ChangeSetting {
                place,
                key: key.into(),
                edit,
            },
        )
    }

    fn list(&self, who: Who, place: SettingsPlace) -> Result<settings::SettingList, ErrorCode> {
        match read_as(&self.tx, self.actor(who), QueryKind::Settings(place))? {
            View::Settings(list) => Ok(list),
            _ => panic!("not a settings list"),
        }
    }

    fn setting(&self, place: SettingsPlace, key: &str) -> SettingView {
        let list = self.list(Who::Internal, place).unwrap();
        list.items.into_iter().find(|item| item.key == key).unwrap()
    }

    /// The value in use and where it comes from.
    fn in_use(&self, place: SettingsPlace, key: &str) -> (Value, &'static str) {
        let setting = self.setting(place, key);
        (setting.value, setting.source)
    }

    fn history(
        &self,
        who: Who,
        project: Option<ProjectScope>,
    ) -> Result<Vec<SettingChange>, ErrorCode> {
        let kind = QueryKind::List {
            collection: Collection::SettingChanges { project },
            limit: 100,
            after: None,
        };
        let View::Page(page) = read_as(&self.tx, self.actor(who), kind)? else {
            panic!("not a list")
        };
        Ok(page
            .items
            .into_iter()
            .map(|item| match item {
                Resource::SettingChange(change) => *change,
                _ => panic!("not a setting change"),
            })
            .collect())
    }
}

#[test]
fn a_choice_applies_below_its_level_until_it_is_reset() {
    let mut cluster = Cluster::new();
    for place in [SettingsPlace::Cluster, IN_PROJECT] {
        assert_eq!(cluster.in_use(place, RETENTION), (json!(14), "default"));
    }
    let whole = SettingsPlace::Cluster;
    let done = Applied::Empty;
    assert_eq!(
        cluster.change(Who::Operator, whole, RETENTION, Some(json!(30)), None),
        done
    );
    assert_eq!(
        cluster.in_use(IN_PROJECT, RETENTION),
        (json!(30), "cluster")
    );
    assert_eq!(
        cluster.change(Who::Owner, IN_PROJECT, RETENTION, Some(json!(3)), None),
        done
    );
    assert_eq!(cluster.in_use(IN_PROJECT, RETENTION), (json!(3), "project"));
    assert_eq!(cluster.in_use(whole, RETENTION), (json!(30), "cluster"));

    assert_eq!(
        cluster.change(Who::Owner, IN_PROJECT, RETENTION, None, None),
        done
    );
    assert_eq!(
        cluster.in_use(IN_PROJECT, RETENTION),
        (json!(30), "cluster")
    );
    assert_eq!(
        cluster.change(Who::Operator, whole, RETENTION, None, None),
        done
    );
    // Nothing is stored, so a new default reaches this cluster.
    assert_eq!(cluster.in_use(whole, RETENTION), (json!(14), "default"));
    assert_eq!(cluster.setting(whole, RETENTION).chosen, None);
    let Some(Record::Settings(SettingChoices { choices, .. })) =
        cluster.tx.get(&RecordKey::Settings(whole)).unwrap()
    else {
        panic!("the version of the cluster's settings is gone")
    };
    assert!(choices.is_empty());
}

#[test]
fn the_limits_of_the_cluster_hold_for_projects_and_machines() {
    let mut cluster = Cluster::new();
    let whole = SettingsPlace::Cluster;
    let refused = Applied::Rejected(ErrorCode::SettingOutsideLimits);
    for (who, place, key) in [
        (Who::Owner, IN_PROJECT, RETENTION),
        (Who::Operator, MACHINE, DISK),
    ] {
        let set = |cluster: &mut Cluster, value| {
            cluster.change(who, place, key, Some(json!(value)), None)
        };
        assert_eq!(set(&mut cluster, 60), Applied::Empty);
        assert_eq!(
            cluster.change(Who::Operator, whole, key, None, Some((10, 40))),
            Applied::Empty
        );
        // The earlier choice stays stored but is not used beyond the limit.
        let setting = cluster.setting(place, key);
        assert_eq!((setting.value, setting.limited), (json!(40), true));
        assert_eq!((setting.minimum, setting.maximum), (Some(10), Some(40)));
        assert_eq!(set(&mut cluster, 41), refused);
        assert_eq!(set(&mut cluster, 9), refused);
        assert_eq!(set(&mut cluster, 10), Applied::Empty);
        assert_eq!(cluster.in_use(place, key).0, json!(10));
    }
}

#[test]
fn only_operators_and_project_admins_choose_and_read() {
    let mut cluster = Cluster::new();
    let everyone: Vec<Who> = cluster.people.iter().map(|entry| entry.0).collect();
    for who in everyone {
        for (place, key) in [
            (SettingsPlace::Cluster, RESOLVERS),
            (MACHINE, DISK),
            (IN_PROJECT, RETENTION),
        ] {
            let project = place == IN_PROJECT;
            let value = if key == RESOLVERS {
                json!(["8.8.8.8"])
            } else {
                json!(7)
            };
            let may_change = who == if project { Who::Owner } else { Who::Operator };
            let before = cluster.list(Who::Internal, place).unwrap();
            let outcome = cluster.change(who, place, key, Some(value), None);
            if may_change {
                assert_eq!(outcome, Applied::Empty, "{who:?} {place:?}");
            } else {
                assert!(matches!(outcome, Applied::Rejected(_)), "{who:?} {place:?}");
                assert_eq!(cluster.list(Who::Internal, place).unwrap(), before);
            }
            let may_read = may_change
                || who == Who::Internal
                || project && matches!(who, Who::Member | Who::Viewer | Who::Key);
            assert_eq!(
                cluster.list(who, place).is_ok(),
                may_read,
                "{who:?} {place:?}"
            );
            let scope = project.then_some(PROJECT);
            assert_eq!(
                cluster.history(who, scope).is_ok(),
                may_change,
                "{who:?} {place:?}"
            );
        }
    }
}

#[test]
fn every_change_is_recorded_with_its_person_newest_first() {
    let mut cluster = Cluster::new();
    let whole = SettingsPlace::Cluster;
    cluster.change(Who::Operator, whole, RETENTION, Some(json!(30)), None);
    cluster.change(Who::Operator, MACHINE, DISK, Some(json!(5)), None);
    cluster.change(Who::Owner, IN_PROJECT, RETENTION, Some(json!(3)), None);
    cluster.change(Who::Operator, whole, RETENTION, None, None);
    // The same value again is no change.
    let version = cluster.version(MACHINE);
    assert_eq!(
        cluster.change(Who::Operator, MACHINE, DISK, Some(json!(5)), None),
        Applied::Empty
    );
    assert_eq!(cluster.version(MACHINE), version);

    let shown = |change: &SettingChange| {
        let body = change.api_body();
        assert_eq!(body["changedBy"]["displayName"], "Fixture account");
        (
            body["level"].clone(),
            body["from"]["value"].clone(),
            body["to"]["value"].clone(),
        )
    };
    let history = cluster.history(Who::Operator, None).unwrap();
    assert_eq!(
        history.iter().map(shown).collect::<Vec<_>>(),
        [
            (json!("cluster"), json!(30), Value::Null),
            (json!("machine"), Value::Null, json!(5)),
            (json!("cluster"), Value::Null, json!(30)),
        ]
    );
    let history = cluster.history(Who::Owner, Some(PROJECT)).unwrap();
    assert_eq!(
        history.iter().map(shown).collect::<Vec<_>>(),
        [(json!("project"), Value::Null, json!(3))]
    );
}

#[test]
fn a_change_on_an_old_version_is_refused() {
    let mut cluster = Cluster::new();
    let place = SettingsPlace::Cluster;
    let edit = settings::edit(place, RETENTION, false, Some(json!(30)), None).unwrap();
    let mutation = Mutation::ChangeSetting {
        place,
        key: RETENTION.into(),
        edit,
    };
    let send =
        |cluster: &mut Cluster, version| cluster.send(Who::Operator, version, mutation.clone());
    assert_eq!(send(&mut cluster, Some(1)), Applied::Empty);
    assert_eq!(
        send(&mut cluster, Some(1)),
        Applied::Rejected(ErrorCode::VersionConflict)
    );
    assert!(matches!(send(&mut cluster, None), Applied::Rejected(_)));
}

/// A cluster that set join defaults before settings existed keeps them and
/// their version, and moves them at its first change.
#[test]
fn join_defaults_from_before_settings_are_kept() {
    let mut cluster = Cluster::new();
    let whole = SettingsPlace::Cluster;
    let earlier = NodeDefaults {
        roles: NodeRoles {
            control: false,
            host: BTreeSet::from([HostRole::Vm]),
        },
        budgets: budgets(),
        version: 7,
    };
    cluster
        .tx
        .put(
            RecordKey::NodeDefaults,
            Record::Resource(Resource::NodeDefaults(earlier.clone())),
        )
        .unwrap();
    assert_eq!(mutation::node_defaults(&cluster.tx).unwrap(), earlier);
    assert_eq!(
        cluster.in_use(whole, "machine_join.roles"),
        (json!(earlier.roles), "cluster")
    );
    assert_eq!(cluster.version(whole), 7);

    assert_eq!(
        cluster.change(Who::Operator, whole, RETENTION, Some(json!(30)), None),
        Applied::Empty
    );
    let kept = mutation::node_defaults(&cluster.tx).unwrap();
    assert_eq!(
        (kept.roles, kept.budgets, kept.version),
        (earlier.roles, earlier.budgets, 8)
    );
    assert!(cluster.tx.get(&RecordKey::NodeDefaults).unwrap().is_none());

    assert_eq!(
        cluster.change(Who::Operator, whole, "machine_join.roles", None, None),
        Applied::Empty
    );
    assert_eq!(
        mutation::node_defaults(&cluster.tx).unwrap().roles,
        NodeRoles::default()
    );
}

#[test]
fn a_removed_machine_forgets_its_choices_and_keeps_its_history() {
    let mut cluster = Cluster::new();
    cluster.change(Who::Operator, MACHINE, DISK, Some(json!(5)), None);
    let version = fixture_node(&cluster.tx, HOST).version;
    let removed = cluster.send(
        Who::Operator,
        Some(version),
        Mutation::RemoveNode {
            node: HOST,
            force: true,
        },
    );
    assert!(!matches!(removed, Applied::Rejected(_)), "{removed:?}");
    assert!(
        cluster
            .tx
            .get(&RecordKey::Settings(MACHINE))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        cluster.list(Who::Operator, MACHINE),
        Err(ErrorCode::NotFound)
    );
    assert_eq!(cluster.history(Who::Operator, None).unwrap().len(), 1);
}
