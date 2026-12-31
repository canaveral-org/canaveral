//! `service versions` and `service rollback`.

use super::{Api, Failure};
use canaveral_sdk::{
    GetServiceOptions,
    types::{ServiceResource, ServiceRollback, ServiceSpec, ServiceVersion, ServiceVersions},
};
use clap::Args;
use serde_json::Value;
use uuid::Uuid;

#[derive(Args)]
pub(super) struct Options {
    /// The generation to go back to, as `versions` shows it. Without this it
    /// is the version before the current one, if that one was ready.
    #[arg(long)]
    pub(super) to: Option<u64>,
    /// Refuse if the service changed since this version.
    #[arg(long)]
    pub(super) version: Option<u64>,
    /// Go back although the data in the volumes stays as it is now.
    #[arg(long)]
    pub(super) data_stays: bool,
}

pub(super) async fn versions(
    api: &Api,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> Result<ServiceVersions, Failure> {
    let call = api.client.list_service_versions(org, project, id);
    serde_json::from_value(api.send(call).await?).map_err(|_| Failure::Network)
}

/// Sends the rollback, after saying what does not come back with it. When the
/// caller gave the name of the service, `named` is the ID it led to.
pub(super) async fn run(
    api: &Api,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    named: Option<Uuid>,
    options: Options,
) -> Result<Value, Failure> {
    let given = (options.version, options.to);
    let (generation, version) = match (options.to, options.version, options.data_stays) {
        // Nothing is left to look up, so a key that may only write can do it.
        (Some(to), Some(version), true) => (to, version),
        (to, version, data_stays) => {
            let call = api
                .client
                .get_service(org, project, id, GetServiceOptions::default());
            let current: ServiceResource =
                serde_json::from_value(api.send(call).await?).map_err(|_| Failure::Network)?;
            let versions = versions(api, org, project, id).await?;
            let target = choose(&versions, to)?;
            // The number of copies stays, and a volume has one writer.
            if has_volumes(&target.spec) && current.spec.workload.config.replicas > 1 {
                return Err(crate::local(
                    "this version uses a volume, which only one copy can use; set the service to one copy first",
                ));
            }
            if !data_stays && (has_volumes(&current.spec) || has_volumes(&target.spec)) {
                return Err(crate::local(
                    "the data in the service's volumes does not go back, only its settings do; add --data-stays to go back anyway",
                ));
            }
            (target.generation, version.unwrap_or(current.version))
        }
    };
    let body = ServiceRollback {
        generation,
        manager: None,
    };
    api.send(
        api.client
            .roll_back_service(org, project, id, version, body),
    )
    .await
    .map_err(|failure| {
        failure
            .of(named, given.0.is_none().then_some(version))
            .going_back_to(given.1.is_none().then_some(generation))
    })
}

fn choose(versions: &ServiceVersions, to: Option<u64>) -> Result<&ServiceVersion, Failure> {
    let target = match to {
        Some(generation) => versions
            .versions
            .iter()
            .find(|version| version.generation == generation)
            .ok_or_else(|| crate::local("this version is not kept; `versions` shows which are"))?,
        None => {
            let previous = versions
                .versions
                .first()
                .ok_or_else(|| crate::local("the service has no earlier version"))?;
            if !previous.was_ready {
                return Err(crate::local(
                    "the version before this one was not ready either; choose one with --to, `versions` shows which were ready",
                ));
            }
            previous
        }
    };
    if !target.missing_volumes.is_empty() {
        return Err(crate::local(
            "a volume of this version no longer exists, so the service cannot go back to it",
        ));
    }
    Ok(target)
}

fn has_volumes(spec: &ServiceSpec) -> bool {
    spec.workload
        .config
        .containers
        .iter()
        .any(|container| !container.volumes.is_empty())
}

#[cfg(test)]
mod tests {
    use super::super::{
        permanent::{Command, Kind},
        reference::Reference,
    };
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};
    use serde_json::json;

    const ID: Uuid = Uuid::from_u128(1);

    fn spec(volumes: Value) -> Value {
        json!({"schemaVersion": 1, "name": "web", "workload": {"kind": "service", "config": {
            "architecture": "aarch64", "replicas": 2, "containers": [{
                "id": Uuid::from_u128(5), "name": "web", "image": {"id": Uuid::from_u128(6)},
                "args": [], "ports": [], "resources": {"cpuMillicores": 0, "memoryBytes": 0,
                    "diskBytes": 0, "gpuMemoryBytes": 0},
                "volumes": volumes, "secrets": [], "healthCheck": null,
                "restartPolicy": "always"}]}}})
    }

    fn service(version: u64, volumes: Value) -> Value {
        json!({
            "id": ID, "project": {"organisationId": ID, "projectId": ID},
            "version": version, "generation": 9, "state": "desired",
            "managedBy": {"kind": "direct"}, "drift": null, "observed": [], "conditions": [],
            "spec": spec(volumes),
        })
    }

    fn kept(generation: u64, was_ready: bool, missing: Value) -> Value {
        json!({
            "generation": generation, "changedAt": 1_798_403_412,
            "changedBy": {"kind": "person", "accountId": ID, "displayName": "Example"},
            "wasReady": was_ready, "spec": spec(json!([])), "missingVolumes": missing,
        })
    }

    struct Case {
        volumes: Value,
        versions: Value,
        options: Options,
    }

    /// Runs one rollback and returns what it sent, or why it sent nothing.
    async fn sent(case: Case) -> Result<(Value, Option<u64>), Failure> {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        fake.reply(
            "getService",
            FakeResponse::new(200, service(7, case.volumes)),
        );
        fake.reply(
            "listServiceVersions",
            FakeResponse::new(
                200,
                json!({"generation": 9, "wasReady": false, "versions": case.versions}),
            ),
        );
        fake.reply(
            "rollBackService",
            FakeResponse::new(200, service(8, json!([]))),
        );
        let command = Command::Rollback {
            id: Reference::Id(ID),
            options: case.options,
        };
        let outcome = command.run(&api, ID, ID, Kind::Service).await;
        let requests = fake.requests();
        let last = requests.last().unwrap();
        outcome?;
        assert_eq!(last.operation, "rollBackService");
        Ok((last.body.clone(), last.expected_version))
    }

    fn options(to: Option<u64>, data_stays: bool) -> Options {
        Options {
            to,
            version: None,
            data_stays,
        }
    }

    #[tokio::test]
    async fn rollback_takes_the_version_before_this_one_only_if_it_was_ready() {
        let good = json!([kept(8, true, json!([])), kept(6, false, json!([]))]);
        let bad = json!([kept(8, false, json!([])), kept(6, true, json!([]))]);
        let case = |versions: &Value, to| Case {
            volumes: json!([]),
            versions: versions.clone(),
            options: options(to, false),
        };
        assert_eq!(
            sent(case(&good, None)).await.unwrap(),
            (json!({"generation": 8}), Some(7))
        );
        assert_eq!(
            sent(case(&bad, Some(6))).await.unwrap(),
            (json!({"generation": 6}), Some(7))
        );
        for (versions, to) in [(&bad, None), (&good, Some(5)), (&json!([]), None)] {
            assert!(matches!(
                sent(case(versions, to)).await,
                Err(Failure::Local(_))
            ));
        }
    }

    #[tokio::test]
    async fn rollback_says_first_what_does_not_come_back() {
        let volume = json!([{"id": Uuid::from_u128(4), "destination": "/data"}]);
        let versions = json!([kept(8, true, json!([]))]);
        let case = |data_stays| Case {
            volumes: volume.clone(),
            versions: versions.clone(),
            options: options(None, data_stays),
        };
        assert!(matches!(sent(case(false)).await, Err(Failure::Local(_))));
        assert_eq!(sent(case(true)).await.unwrap().1, Some(7));
        let mut mounted = kept(8, true, json!([]));
        mounted["spec"] = spec(volume.clone());
        let copies = Case {
            volumes: json!([]),
            versions: json!([mounted]),
            options: options(None, true),
        };
        let Err(Failure::Local(problem)) = sent(copies).await else {
            panic!("two copies cannot share a volume");
        };
        assert!(problem.contains("one copy first"), "{problem}");
        let gone = Case {
            volumes: json!([]),
            versions: json!([kept(8, true, json!([Uuid::from_u128(4)]))]),
            options: options(None, true),
        };
        assert!(matches!(sent(gone).await, Err(Failure::Local(_))));
    }

    #[tokio::test]
    async fn a_lost_answer_says_which_rollback_to_repeat() {
        for (to, version, advice) in [
            (None, None, "--version 7, --to 8, --operation-id "),
            (None, Some(6), "with --to 8, --operation-id "),
            (Some(6), None, "with --version 7, --operation-id "),
        ] {
            let fake = FakeApi::new();
            let directory = tempfile::tempdir().unwrap();
            let api = super::super::fake_api(&fake, directory.path());
            let service = FakeResponse::new(200, service(7, json!([])));
            fake.reply("getService", service);
            let versions = json!([kept(8, true, json!([])), kept(6, true, json!([]))]);
            let versions = json!({"generation": 9, "wasReady": false, "versions": versions});
            fake.reply("listServiceVersions", FakeResponse::new(200, versions));
            fake.disconnect("rollBackService");
            let command = Command::Rollback {
                id: Reference::Id(ID),
                options: Options {
                    to,
                    version,
                    data_stays: false,
                },
            };
            let failure = command.run(&api, ID, ID, Kind::Service).await.unwrap_err();
            assert_eq!(failure.exit_code(), 8);
            assert!(failure.to_string().contains(advice), "{failure}");
            let chosen = to.is_none().then_some(8);
            assert_eq!(
                failure.json().get("to"),
                chosen.map(|it| json!(it)).as_ref()
            );
        }
    }

    #[tokio::test]
    async fn a_complete_rollback_reads_nothing_first() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        fake.reply(
            "rollBackService",
            FakeResponse::new(200, json!({"version": 5})),
        );
        let options = Options {
            to: Some(2),
            version: Some(4),
            data_stays: true,
        };
        let shown = Command::Rollback {
            id: Reference::Id(ID),
            options,
        }
        .run(&api, ID, ID, Kind::Service)
        .await
        .unwrap();
        // A key that may only write gets the new version, not the service.
        assert_eq!(shown, json!({"version": 5}));
        let requests = fake.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].expected_version, Some(4));
    }
}
