//! Facts which can be shown about a deployment from the API's reports.

use canaveral_sdk::types::{
    PermanentReplicaState, PermanentState, PlacementBlockReason, RemotePlacementStep,
    ServiceResource, ServiceVersion, ServiceVersions,
};

use crate::model::{
    look::Tone,
    services::{self, Copy},
    text::services as words,
};

#[derive(Debug, PartialEq)]
pub enum Step {
    Placed,
    Placing,
    Blocked(PlacementBlockReason),
    Starting,
    Started,
    HealthPending,
    HealthPassed,
}

pub fn steps(service: &ServiceResource, replica: u64) -> Vec<Step> {
    let placement = service
        .replica_steps
        .iter()
        .flatten()
        .find(|step| step.replica == replica);
    let mut steps = match placement.map(|step| &step.remote_placement) {
        Some(RemotePlacementStep::Placed(_)) => vec![Step::Placed],
        Some(RemotePlacementStep::Pending(_)) => vec![Step::Placing],
        Some(RemotePlacementStep::Blocked(blocked)) => vec![Step::Blocked(blocked.reason.clone())],
        _ => Vec::new(),
    };
    let report = service
        .observed
        .iter()
        .filter(|report| report.replica == replica && report.generation == service.generation)
        .max_by_key(|report| (report.permit_id, report.sequence));
    let has_check = service
        .spec
        .workload
        .config
        .containers
        .iter()
        .any(|container| container.health_check.as_ref().is_some_and(Option::is_some));
    match report.map(|report| &report.state) {
        Some(PermanentReplicaState::Starting) => steps.push(Step::Starting),
        Some(PermanentReplicaState::NotReady) => {
            steps.push(Step::Started);
            if has_check {
                steps.push(Step::HealthPending);
            }
        }
        Some(PermanentReplicaState::Ready) => {
            steps.push(Step::Started);
            if has_check {
                steps.push(Step::HealthPassed);
            }
        }
        _ => {}
    }
    steps
}

pub fn trouble(service: &ServiceResource, copies: &[Copy]) -> Option<(Tone, String)> {
    if service.state == PermanentState::Deleting || services::rest(service).is_some() {
        return None;
    }
    let (tone, summary, _) = words::standing_with(service, copies.to_vec());
    if matches!(tone, Tone::Danger | Tone::Warning) {
        return Some((tone, summary));
    }
    // A copy may have recovered since it stopped.
    copies
        .iter()
        .any(|copy| copy.stopped)
        .then(|| (Tone::Warning, super::text::HAS_STOPPED.into()))
}

pub fn restored_ports<'a>(
    earlier: &'a canaveral_sdk::types::ServiceSpec,
    now: &canaveral_sdk::types::ServiceSpec,
) -> Vec<&'a str> {
    let current: std::collections::BTreeSet<_> = now
        .workload
        .config
        .containers
        .iter()
        .flat_map(|container| &container.ports)
        .map(|port| port.name.as_str())
        .collect();
    earlier
        .workload
        .config
        .containers
        .iter()
        .flat_map(|container| &container.ports)
        .map(|port| port.name.as_str())
        .filter(|port| !current.contains(port))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub fn earlier(versions: &ServiceVersions) -> Vec<&ServiceVersion> {
    let mut earlier: Vec<_> = versions
        .versions
        .iter()
        .filter(|version| version.generation < versions.generation)
        .collect();
    earlier.sort_by_key(|version| std::cmp::Reverse(version.generation));
    earlier
}

pub fn unavailable(version: &ServiceVersion, service: &ServiceResource) -> Option<&'static str> {
    use super::text;
    if !version.missing_volumes.is_empty() {
        return Some(text::ROLLBACK_VOLUME_GONE);
    }
    let uses_volume = version
        .spec
        .workload
        .config
        .containers
        .iter()
        .any(|container| !container.volumes.is_empty());
    (uses_volume && service.spec.workload.config.replicas > 1).then_some(text::ROLLBACK_ONE_COPY)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn resource() -> ServiceResource {
        serde_json::from_value(json!({
            "project": { "organisationId": "00000000-0000-0000-0000-000000000001",
                "projectId": "00000000-0000-0000-0000-000000000002" },
            "id": "00000000-0000-0000-0000-000000000003",
            "version": 9, "generation": 5, "state": "desired", "managedBy": { "kind": "direct" },
            "drift": null, "conditions": [], "observed": [],
            "spec": { "schemaVersion": 1, "name": "web", "workload": { "kind": "service",
                "config": { "architecture": "aarch64", "replicas": 2, "containers": [] } } }
        }))
        .unwrap()
    }

    #[test]
    fn only_observations_of_the_current_deployment_supply_steps() {
        let mut service = resource();
        let report = |generation, state, sequence| {
            serde_json::from_value(json!({
                "generation": generation, "replica": 0, "state": state, "sequence": sequence,
                "permitId": 2, "exits": 0, "restarts": 0, "stopEvidence": null,
            }))
            .unwrap()
        };
        service.observed = vec![report(4, "ready", 999)];
        assert!(steps(&service, 0).is_empty());
        service
            .observed
            .extend([report(5, "starting", 1), report(5, "ready", 2)]);
        assert_eq!(steps(&service, 0), [Step::Started]);
        assert!(steps(&service, 1).is_empty());
    }

    #[test]
    fn only_older_generations_are_listed_newest_first() {
        let service = resource();
        let version = |generation| ServiceVersion {
            generation,
            spec: service.spec.clone(),
            changed_at: None,
            changed_by: None,
            missing_volumes: Vec::new(),
            was_ready: true,
        };
        let history = ServiceVersions {
            generation: 5,
            changed_at: None,
            changed_by: None,
            was_ready: true,
            versions: [1, 5, 3, 6].map(version).to_vec(),
        };
        assert_eq!(
            earlier(&history)
                .iter()
                .map(|one| one.generation)
                .collect::<Vec<_>>(),
            [3, 1]
        );
    }

    #[test]
    fn a_missing_volume_excludes_an_earlier_deployment() {
        let service = resource();
        let mut version = ServiceVersion {
            generation: 1,
            spec: service.spec.clone(),
            changed_at: None,
            changed_by: None,
            missing_volumes: vec![service.id],
            was_ready: true,
        };
        assert_eq!(
            unavailable(&version, &service),
            Some(super::super::text::ROLLBACK_VOLUME_GONE)
        );
        version.missing_volumes.clear();
        assert_eq!(unavailable(&version, &service), None);
    }
}
