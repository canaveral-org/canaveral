//! An in-memory execution peer for the HTTP stack fixtures. These tests run
//! without a container engine. The scheduler and its real report authority
//! are exercised by the remote-service suites.

use super::{MemoryStore, MemoryTransaction};
use crate::{
    apply::write_fixture_health, Actor, Applied, Collection, Command, CommandRules, Mutation,
    NodeActor, Object, Outcome, PermanentConfig, PermanentKind, PermanentObservation,
    PermanentObservationState, PermanentProtection, PermanentRun, PermanentState, PermanentWork,
    ProjectScope, Reader, Record, RecordKey, ReplicaReport, ReplicaState, ReportPermit, Resource,
    ServiceImage, Subject,
};
use uuid::Uuid;

fn run_index(work: PermanentWork) -> RecordKey {
    RecordKey::Subject(Subject::Object(Object {
        collection: Collection::PermanentRuns { node: work.node() },
        id: Uuid::from_u128(work.permit.id.into()),
    }))
}

fn clear_runs(tx: &mut MemoryTransaction, object: Object) {
    if let Some(Record::PermanentRuns(runs)) = tx.rows.remove(&RecordKey::PermanentRuns(object)) {
        for run in runs {
            tx.rows.remove(&run_index(run.work));
            write_fixture_health(tx, run.work.permit.id, None).unwrap();
        }
    }
}

fn cleanup(tx: &mut MemoryTransaction, node: NodeActor, object: Object, mutation: Mutation) {
    let command = Command::V2(crate::CommandV2 {
        actor: Actor::Node(node),
        at: 0,
        operation: Some(crate::Operation {
            id: Uuid::new_v4(),
            fingerprint: crate::Fingerprint::of(object.id.as_bytes()),
        }),
        if_match: None,
        mutation,
    });
    let outcome = crate::apply_under(tx, command, CommandRules::CURRENT).unwrap();
    assert!(
        !matches!(outcome, Outcome::V1(Applied::Rejected(_))),
        "{outcome:?}"
    );
}

impl MemoryStore {
    /// Let the in-memory execution peer acknowledge the copies a release
    /// started. It holds no host or volume reservation.
    pub fn report_fixture_stack_copies(&self, project: ProjectScope, node: NodeActor) {
        let mut tx = self.state.lock().expect("fixture store");
        let active: Vec<_> = tx
            .rows
            .values()
            .filter_map(|row| match row {
                Record::StackReleaseActive(active) if active.cursor.project == project => {
                    Some(active.clone())
                }
                _ => None,
            })
            .collect();
        if active.is_empty() {
            return;
        }
        let waits = active
            .iter()
            .flat_map(|active| {
                [
                    active.progress.waiting.as_ref(),
                    active.progress.donor_wait.as_ref(),
                ]
                .into_iter()
                .flatten()
            })
            .filter(|wait| wait.installed);
        let now = match tx.rows.get(&RecordKey::Maintenance) {
            Some(Record::Maintenance(clock)) => clock.at,
            None => 0,
            _ => panic!("fixture clock"),
        };
        let tick = Command::V2(crate::CommandV2 {
            actor: Actor::Internal,
            at: 0,
            operation: None,
            if_match: None,
            mutation: Mutation::AdvanceClock {
                expected_at: now,
                elapsed_seconds: 1,
            },
        });
        crate::apply_under(&mut *tx, tick, CommandRules::CURRENT).unwrap();
        for wait in waits {
            let object = Object {
                id: wait.service,
                collection: Collection::Permanent {
                    project,
                    resource_kind: PermanentKind::Service,
                },
            };
            let key = RecordKey::Subject(Subject::Object(object));
            let Some(Record::Resource(Resource::Permanent(resource))) = tx.get(&key).unwrap()
            else {
                continue;
            };
            if resource.generation != wait.generation
                || resource.state != PermanentState::Desired
                || resource.spec.stopped()
                || resource.observed.len() == usize::from(resource.spec.replica_count())
                    && resource
                        .observed
                        .iter()
                        .all(|report| report.generation == wait.generation)
            {
                continue;
            }

            // Execute the labelled digest as a fixture. The real registry
            // lookup and the saved digest both use the same image identity.
            let PermanentConfig::Service(service) = &resource.spec.workload else {
                unreachable!()
            };
            let images = service
                .containers
                .iter()
                .filter_map(|container| {
                    let ServiceImage::Registry(image) = &container.image else {
                        return None;
                    };
                    let manifest = crate::RegistryBlob {
                        digest: image.digest.clone(),
                        size: 128,
                        media_type: "application/vnd.oci.image.manifest.v1+json".into(),
                    };
                    Some((
                        container.image.key(),
                        crate::RegistryImageDescriptor {
                            name: crate::RegistryRepository {
                                registry: image.endpoint().into(),
                                repository: image.repository.clone(),
                            },
                            root: manifest.clone(),
                            manifest,
                            platform: crate::RegistryPlatform::Arm64,
                        },
                    ))
                })
                .collect();
            let command = Command::V2(crate::CommandV2 {
                actor: Actor::Internal,
                at: now,
                operation: None,
                if_match: None,
                mutation: Mutation::RemotePlacement {
                    controller: node,
                    time: crate::PlacementTime {
                        boot: node.node_id,
                        elapsed_nanos: 1,
                    },
                    action: Box::new(crate::RemotePlacement::ResolveImages {
                        object,
                        generation: wait.generation,
                        images: Some(images),
                        failure: None,
                    }),
                    secret_files: true,
                    service_steps: true,
                },
            });
            let before = crate::apply_under(&mut *tx, command, CommandRules::CURRENT).unwrap();
            assert!(
                matches!(before, Outcome::V1(Applied::Resource(_) | Applied::Empty)),
                "{before:?}"
            );

            let Some(Record::Resource(Resource::Permanent(mut resource))) = tx.get(&key).unwrap()
            else {
                unreachable!()
            };
            let PermanentConfig::Service(service) = &resource.spec.workload else {
                unreachable!()
            };
            let runs_key = RecordKey::PermanentRuns(object);
            clear_runs(&mut tx, object);
            let sequence = RecordKey::PermanentPermitSequence;
            let mut last = match tx.rows.get(&sequence) {
                Some(Record::ExecutionRevision(id)) => *id,
                None => 0,
                _ => panic!("fixture permit sequence"),
            };
            let mut runs = Vec::new();
            resource.observed.clear();
            for replica in 0..resource.spec.replica_count() {
                last += 1;
                let permit = ReportPermit {
                    id: last,
                    reservation_revision: None,
                    protection: PermanentProtection::Local,
                    node,
                    generation: wait.generation,
                };
                let work = PermanentWork {
                    object,
                    replica,
                    permit,
                };
                let sample = PermanentObservation {
                    sequence: 1,
                    exits: 0,
                    restarts: 0,
                    uncertain_if_live: true,
                    state: PermanentObservationState::Running { ready: true },
                };
                let run = PermanentRun {
                    work,
                    retiring: false,
                    first_dispatch: None,
                    hold: None,
                    resolution: None,
                    sample: Some(sample),
                    exit: None,
                };
                runs.push(run);
                tx.rows.insert(run_index(work), Record::PermanentWork(work));
                write_fixture_health(&mut *tx, last, Some((service, sample, now))).unwrap();
                resource.observed.push(ReplicaReport {
                    permit_id: last,
                    replica,
                    generation: wait.generation,
                    sequence: 1,
                    state: ReplicaState::Ready,
                    exits: 0,
                    restarts: 0,
                    stop_evidence: None,
                });
            }
            tx.rows.insert(sequence, Record::ExecutionRevision(last));
            tx.rows.insert(runs_key, Record::PermanentRuns(runs));
            let resource = Record::Resource(Resource::Permanent(resource));
            let list = RecordKey::Subject(Subject::Object(Object {
                collection: Collection::PermanentLive {
                    project,
                    resource_kind: PermanentKind::Service,
                },
                id: object.id,
            }));
            tx.rows.insert(key, resource.clone());
            tx.rows.insert(list, resource);
        }
        let resources: Vec<_> = tx.rows.iter().filter_map(|(key, row)| {
            let (RecordKey::Subject(Subject::Object(object)), Record::Resource(Resource::Permanent(value))) = (key, row) else { return None };
            matches!(object.collection, Collection::Permanent { project: scope, resource_kind: PermanentKind::Service | PermanentKind::Route } if scope == project)
                .then(|| (*object, value.clone()))
        }).collect();
        for (object, value) in resources {
            let current = value.spec.replica_count();
            let span = match tx.rows.get(&RecordKey::ServiceReplicaSpan(object)) {
                Some(Record::ServiceReplicaSpan(span)) => *span,
                _ => current,
            };
            if value.state == PermanentState::Deleting || value.spec.stopped() {
                clear_runs(&mut tx, object);
                for replica in (current..span).rev() {
                    cleanup(
                        &mut tx,
                        node,
                        object,
                        Mutation::FinishServiceScaleDown { object, replica },
                    );
                }
                if value.state == PermanentState::Deleting {
                    cleanup(
                        &mut tx,
                        node,
                        object,
                        Mutation::ConfirmPermanentRemoval { object },
                    );
                }
            } else if let PermanentConfig::Service(service) = &value.spec.workload {
                // Refresh the fake host's observations, including for services
                // in the project that the active release has not touched.
                let runs = tx.rows.get(&RecordKey::PermanentRuns(object)).cloned();
                if let Some(Record::PermanentRuns(runs)) = runs {
                    for run in runs {
                        if run.work.generation() == value.generation {
                            if let Some(sample) = run.sample {
                                write_fixture_health(
                                    &mut *tx,
                                    run.work.permit.id,
                                    Some((service, sample, now)),
                                )
                                .unwrap();
                            }
                        }
                    }
                }
            }
        }
        for active in active {
            let cursor = active.cursor;
            let command = Command::V2(crate::CommandV2 {
                actor: Actor::Internal,
                at: 0,
                operation: None,
                if_match: None,
                mutation: Mutation::StackRelease {
                    project: cursor.project,
                    name: cursor.name,
                    action: crate::StackReleaseAction::Advance {
                        number: cursor.number,
                        position: cursor.position,
                        epoch: 1,
                    },
                },
            });
            let result = crate::apply_under(&mut *tx, command, CommandRules::CURRENT).unwrap();
            assert!(
                !matches!(result, Outcome::V1(Applied::Rejected(_))),
                "{result:?}"
            );
        }
    }
}
