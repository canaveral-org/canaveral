//! Composition of Network's endpoint inputs.
//!
//! This is the only place that combines Container readiness, Cluster node
//! facts and Network. Container supplies ready replicas; this module checks
//! the consumer, the reservation behind each assignment, the replica's node,
//! generation and host eligibility, and hands Network the
//! [`EndpointCandidate`] values it addresses. Everything is read through
//! the reader at the committed maintenance clock the caller passes: nothing
//! is written, no wall clock is read and no mirror record is kept. A missing
//! node or a stale incarnation skips a replica and never fails the read.

use super::container::readiness;
use super::network::EndpointGrants;
use super::*;
use crate::network::{
    EndpointCandidate, MAX_PROJECT_ENDPOINTS, ProjectEndpointAliases, ProjectEndpointSnapshot,
};
use std::collections::{BTreeMap, BTreeSet};

/// Network's endpoint input composed from committed Container and Cluster
/// facts, for the ingress projection and route status.
pub(super) struct ComposedEndpoints<'r, R: Reader> {
    pub(super) reader: &'r R,
}

pub(super) fn service_object(project: ProjectScope, service_id: Uuid) -> Object {
    obj(
        Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        service_id,
    )
}

impl<R: Reader> EndpointGrants for ComposedEndpoints<'_, R> {
    fn declared_port(
        &self,
        project: ProjectScope,
        service_id: Uuid,
        port_name: &str,
    ) -> Decision<Option<u16>> {
        let object = service_object(project, service_id);
        let Some(Resource::Permanent(service)) = object_resource(self.reader, object)? else {
            return Ok(None);
        };
        let PermanentConfig::Service(spec) = &service.spec.workload else {
            return Err(StoreError::Corrupt.into());
        };
        if service.state != PermanentState::Desired {
            return Ok(None);
        }
        Ok(spec
            .containers
            .iter()
            .flat_map(|container| &container.ports)
            .find(|declared| declared.name == port_name)
            .map(|declared| declared.port))
    }

    fn ready(
        &self,
        project: ProjectScope,
        service_id: Uuid,
        clock: Timestamp,
    ) -> Decision<Vec<EndpointCandidate>> {
        let object = service_object(project, service_id);
        let Some(Resource::Permanent(value)) = object_resource(self.reader, object)? else {
            return Ok(Vec::new());
        };
        Ok(readiness::ready_set(self.reader, object, &value, clock)?
            .into_iter()
            .filter(|ready| ready.host_eligible)
            .map(|ready| EndpointCandidate {
                node: ready.work.node(),
                assignment: permanent_assignment(object, ready.replica),
                service_id,
                replica: ready.replica,
                permit: ready.work.permit.id,
                valid_until: ready.valid_until,
            })
            .collect())
    }
}

/// What the caller may reach on `port` of the service `object` from outside
/// the cluster. The caller needs the right to connect in the service's
/// project, and the port must say that it is open to clients. For a member the
/// project must also show the service: any other is to them as if it did not
/// exist.
pub(super) fn client_target(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    port: &str,
) -> Decision<ClientTarget> {
    if !matches!(
        object.collection,
        Collection::Permanent {
            resource_kind: PermanentKind::Service,
            ..
        }
    ) {
        return Err(ErrorCode::NotFound.into());
    }
    check(
        reader,
        identity,
        Action::ConnectClient,
        Target::Object(object),
    )?;
    if matches!(identity, Identity::Person { .. }) && !sees(reader, identity, object)? {
        return Err(ErrorCode::NotFound.into());
    }
    let principal = principal(identity)?;
    let Some(Resource::Permanent(service)) = object_resource(reader, object)? else {
        return Err(ErrorCode::NotFound.into());
    };
    let PermanentConfig::Service(spec) = &service.spec.workload else {
        return Err(StoreError::Corrupt.into());
    };
    if service.state != PermanentState::Desired {
        return Err(ErrorCode::NotFound.into());
    }
    let port = client_port(spec, port).ok_or(ErrorCode::ClientPortClosed)?;
    let clock = maintenance::clock(reader)?.at;
    let copies = readiness::ready_set(reader, object, &service, clock)?
        .into_iter()
        .filter(|ready| ready.host_eligible)
        .map(|ready| ready.work)
        .collect();
    Ok(ClientTarget {
        principal,
        door: ClientDoor::Port(port),
        copies,
    })
}

/// The number of a named port that accepts connections from clients.
pub(super) fn client_port(spec: &ServiceSpec, name: &str) -> Option<u16> {
    spec.containers
        .iter()
        .flat_map(|container| &container.ports)
        .find(|declared| declared.name == name && declared.open_to_clients())
        .map(|declared| declared.port)
}

fn principal(identity: Identity) -> Decision<ClientPrincipal> {
    match identity {
        Identity::Person { account, .. } => Ok(ClientPrincipal::Account(account)),
        Identity::Key { object, .. } => Ok(ClientPrincipal::ProjectKey(object.id)),
        _ => Err(ErrorCode::NotFound.into()),
    }
}

/// What the caller may reach of the virtual machine `object` from outside
/// the cluster. A machine that is off, or that has no lasting execution on a
/// host, has no copy.
pub(super) fn vm_target(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    door: VmDoor,
) -> Decision<ClientTarget> {
    if !matches!(
        object.collection,
        Collection::Permanent {
            resource_kind: PermanentKind::Vm,
            ..
        }
    ) {
        return Err(ErrorCode::NotFound.into());
    }
    check(reader, identity, Action::OperateVm, Target::Object(object))?;
    let principal = principal(identity)?;
    let Some(Resource::Permanent(vm)) = object_resource(reader, object)? else {
        return Err(ErrorCode::NotFound.into());
    };
    if vm.state != PermanentState::Desired {
        return Err(ErrorCode::NotFound.into());
    }
    let clock = maintenance::clock(reader)?.at;
    let copies = readiness::ready_in(reader, object, 0, &vm, clock)?
        .filter(|ready| ready.host_eligible)
        .map(|ready| ready.work)
        .into_iter()
        .collect();
    Ok(ClientTarget {
        principal,
        door: door.into(),
        copies,
    })
}

/// Whether a person may know of the service `object`: they read what the
/// project runs, or the project shows it to its members.
fn sees(reader: &impl Reader, identity: Identity, object: Object) -> Decision<bool> {
    match check(
        reader,
        identity,
        Action::ReadPermanent,
        Target::Object(object),
    ) {
        Ok(()) => return Ok(true),
        Err(Failure::Rejected(_)) => {}
        Err(error) => return Err(error),
    }
    let Some(project) = object.collection.project() else {
        return Ok(false);
    };
    Ok(apps::get(&OwnerView::reader(reader), project, object.id)?.is_some())
}

/// The project whose endpoints the execution `consumer` may read, with the
/// refusals in their order: a caller that is not a node is
/// `Unauthenticated`; a node reading through another host's execution is
/// `PermanentReportAuthority`; a consumer that is neither a service nor a
/// virtual machine, a host that may no longer run the project's work and an
/// execution that is not runnable under exactly the consumer's permit are
/// `NotFound`.
pub(super) fn consumer_project(
    reader: &impl Reader,
    identity: Identity,
    consumer: PermanentWork,
) -> Decision<ProjectScope> {
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    // Binds a discovery read to its caller: control passes the authenticated
    // host, which reads only through one of its own executions.
    if actor != consumer.node() {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    let Collection::Permanent {
        resource_kind: kind @ (PermanentKind::Service | PermanentKind::Vm),
        project,
    } = consumer.object.collection
    else {
        return Err(ErrorCode::NotFound.into());
    };
    if !super::container::placement::keeps_kind(
        &mutation::cluster_view::node_at(reader, actor)?,
        project,
        kind,
    ) {
        return Err(ErrorCode::NotFound.into());
    }
    let execution = permanent::execution(reader, identity, consumer.object, consumer.replica)?;
    if execution.permit != Some(consumer.permit) || !execution.runnable {
        return Err(ErrorCode::NotFound.into());
    }
    Ok(project)
}

/// The ready service replicas and virtual machines behind `assignments` of
/// `project`'s network, in assignment order. Each assignment must be a
/// reservation of exactly that node and assignment by one of those two kinds
/// in `project`, or the read is `Corrupt`. A replica that is not ready at
/// `clock`, runs on another node or generation, or whose host may no longer
/// serve the project is skipped.
pub(super) fn project_candidates(
    reader: &impl Reader,
    project: ProjectScope,
    assignments: &[(NodeActor, Uuid)],
    clock: Timestamp,
) -> Decision<Vec<EndpointCandidate>> {
    let mut candidates = Vec::new();
    for &(node, assignment) in assignments {
        let Some(Record::PermanentReservation(held)) =
            reader.get(&RecordKey::PermanentReservation(assignment))?
        else {
            return Err(StoreError::Corrupt.into());
        };
        let named = matches!(
            held.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Service | PermanentKind::Vm,
                project: held,
            } if held == project
        );
        if held.node != node
            || !named
            || permanent_assignment(held.object, held.replica) != assignment
        {
            return Err(StoreError::Corrupt.into());
        }
        let Some(ready) = readiness::ready(reader, held.object, held.replica, clock)? else {
            continue;
        };
        if ready.work.node() != node
            || ready.work.generation() != held.generation
            || !ready.host_eligible
        {
            continue;
        }
        candidates.push(EndpointCandidate {
            node,
            assignment,
            service_id: held.object.id,
            replica: held.replica,
            permit: ready.work.permit.id,
            valid_until: ready.valid_until,
        });
    }
    Ok(candidates)
}

/// Only publish names that are unique among the project's declared services
/// and the virtual machines that can join its network. One that is not ready still blocks an ambiguous
/// label, but one that is being deleted has given its name up: its host may
/// stay away, and its replacement must not wait for that. Bound the read of
/// each kind by the endpoint budget and omit aliases if uniqueness cannot be
/// determined within that budget.
pub(crate) fn project_endpoint_aliases(
    reader: &impl Reader,
    snapshot: &ProjectEndpointSnapshot,
) -> StorageResult<ProjectEndpointAliases> {
    let serving: BTreeSet<_> = snapshot
        .endpoints
        .iter()
        .map(|row| row.service_id)
        .collect();
    if serving.is_empty() {
        return Ok(BTreeMap::new());
    }

    let mut names = BTreeMap::new();
    for resource_kind in [PermanentKind::Service, PermanentKind::Vm] {
        let collection = Collection::PermanentLive {
            project: snapshot.project,
            resource_kind,
        };
        let mut budget = MAX_PROJECT_ENDPOINTS;
        let complete = every_row(reader, collection, &mut budget, |object, record| {
            let Record::Resource(Resource::Permanent(value)) = record else {
                return Err(StoreError::Corrupt);
            };
            if value.project != snapshot.project
                || value.id != object.id
                || value.spec.kind() != resource_kind
            {
                return Err(StoreError::Corrupt);
            }
            if value.state != PermanentState::Desired || !valid_alias(&value.spec.name) {
                return Ok(());
            }
            // Any other machine is on no project network and takes no name.
            let object = obj(
                Collection::Permanent {
                    project: snapshot.project,
                    resource_kind,
                },
                value.id,
            );
            if super::container::placement::for_executor(reader, object, &value)? {
                names
                    .entry(value.spec.name)
                    .and_modify(|id| *id = None)
                    .or_insert(Some(value.id));
            }
            Ok(())
        })?;
        if !complete {
            return Ok(BTreeMap::new());
        }
    }
    Ok(names
        .into_iter()
        .filter_map(|(name, id)| id.filter(|id| serving.contains(id)).map(|id| (name, id)))
        .collect())
}

/// The DNS label of `project`: its name in lower case, when that is a label
/// no other project of the organisation has. A name that would need more
/// than lower case is withheld, never rewritten, and so is one whose
/// uniqueness the read budget cannot prove. Services keep their own names.
pub(crate) fn project_label(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<Option<String>> {
    let collection = Collection::Projects {
        organisation_id: project.organisation_id,
    };
    let own = RecordKey::Subject(Subject::Object(obj(collection, project.project_id)));
    let label = match reader.get(&own)? {
        Some(Record::Resource(Resource::Project(value))) => label_of(&value.name),
        Some(Record::Tombstone) | None => None,
        Some(_) => return Err(StoreError::Corrupt),
    };
    let Some(label) = label else {
        return Ok(None);
    };
    let mut unique = true;
    let mut budget = MAX_PROJECT_ENDPOINTS;
    let complete = every_row(reader, collection, &mut budget, |object, record| {
        match record {
            Record::Resource(Resource::Project(value)) => {
                unique &=
                    object.id == project.project_id || !value.name.eq_ignore_ascii_case(&label);
            }
            Record::Tombstone => {}
            _ => return Err(StoreError::Corrupt),
        }
        Ok(())
    })?;
    Ok((complete && unique).then_some(label))
}

fn label_of(name: &str) -> Option<String> {
    let label = name.to_ascii_lowercase();
    (canaveral_domain_foundation::label(&label) && label.as_bytes()[0].is_ascii_lowercase())
        .then_some(label)
}

/// Visit the rows of `collection` within the `remaining` budget, which each
/// row takes one of, and return whether that was all of them.
pub(super) fn every_row(
    reader: &impl Reader,
    collection: Collection,
    remaining: &mut usize,
    mut visit: impl FnMut(Object, Record) -> StorageResult<()>,
) -> StorageResult<bool> {
    let mut after = None;
    while *remaining > 0 {
        let limit = (*remaining).min(MAX_PAGE_SIZE.into());
        let rows = reader.objects(collection, after, limit)?;
        let count = rows.len();
        for (object, record) in rows {
            after = Some(object.id);
            visit(object, record)?;
        }
        *remaining -= count;
        if count < limit {
            return Ok(true);
        }
    }
    Ok(reader.next_object_id(collection, after)?.is_none())
}

fn valid_alias(name: &str) -> bool {
    canaveral_domain_foundation::label(name)
        && name.as_bytes()[0].is_ascii_lowercase()
        && name != "canaveral-ingress"
        && !name
            .strip_prefix("svc-")
            .and_then(|rest| rest.get(..36))
            .is_some_and(|id| Uuid::try_parse(id).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryTransaction;

    const HOST: NodeActor = NodeActor {
        node_id: Uuid::from_u128(0x10),
        incarnation: 2,
    };

    fn put_dns_service(tx: &mut MemoryTransaction, project: ProjectScope, id: u128, name: &str) {
        let id = Uuid::from_u128(id);
        let object = obj(
            Collection::PermanentLive {
                project,
                resource_kind: PermanentKind::Service,
            },
            id,
        );
        tx.put(
            RecordKey::Subject(Subject::Object(object)),
            Record::Resource(Resource::Permanent(Box::new(PermanentResource {
                id,
                project,
                spec: PermanentSpec {
                    schema_version: 1,
                    name: name.into(),
                    workload: PermanentConfig::Service(ServiceSpec {
                        architecture: "aarch64".into(),
                        containers: Vec::new(),
                        replicas: 1,
                        engine: None,
                        stopped: false,
                        internet_access: false,
                    }),
                },
                version: 1,
                generation: 1,
                state: PermanentState::Desired,
                managed_by: PermanentManager::Direct,
                drift: None,
                observed: Vec::new(),
                conditions: Vec::new(),
                replica_steps: Vec::new(),
                ingress_routes: Vec::new(),
            }))),
        )
        .unwrap();
    }

    #[test]
    fn only_a_machine_on_the_project_network_can_take_the_name_of_a_service() {
        let project = project();
        let mut tx = MemoryTransaction::default();
        put_dns_service(&mut tx, project, 11, "db");
        let snapshot = ProjectEndpointSnapshot {
            version: 1,
            project,
            revision: Cursor(1),
            clock: 10,
            slices: Vec::new(),
            endpoints: vec![crate::network::ProjectEndpoint {
                service_id: Uuid::from_u128(11),
                replica: 0,
                permit: 1,
                address: std::net::Ipv4Addr::new(10, 128, 0, 2),
                valid_until: 50,
            }],
        };
        let image = ImageRef {
            id: Uuid::from_u128(30),
        };
        let linux = VmBoot::Linux { image };
        let vm = obj(
            Collection::Permanent {
                project,
                resource_kind: PermanentKind::Vm,
            },
            Uuid::from_u128(12),
        );
        for (boot, protection, taken) in [
            (VmBoot::Macos { image }, PermanentProtection::Local, false),
            (linux.clone(), PermanentProtection::FailoverProtected, false),
            (linux, PermanentProtection::Local, true),
        ] {
            let live = Object {
                collection: Collection::PermanentLive {
                    project,
                    resource_kind: PermanentKind::Vm,
                },
                ..vm
            };
            // Everything but the workload is as in the service's row.
            let service = Object {
                collection: Collection::PermanentLive {
                    project,
                    resource_kind: PermanentKind::Service,
                },
                id: Uuid::from_u128(11),
            };
            let service = RecordKey::Subject(Subject::Object(service));
            let Some(Record::Resource(Resource::Permanent(mut value))) = tx.get(&service).unwrap()
            else {
                panic!("the service exists");
            };
            value.id = vm.id;
            value.spec.workload = PermanentConfig::Vm(VmSpec {
                architecture: "aarch64".into(),
                resources: Resources {
                    cpu_millicores: 1000,
                    memory_bytes: 1 << 30,
                    disk_bytes: 0,
                    gpu_memory_bytes: 0,
                },
                boot,
                volumes: Vec::new(),
                secrets: Vec::new(),
                stopped: false,
                ssh_keys: Vec::new(),
            });
            tx.put(
                RecordKey::Subject(Subject::Object(live)),
                Record::Resource(Resource::Permanent(value)),
            )
            .unwrap();
            tx.put(
                RecordKey::PermanentProtection(vm),
                Record::PermanentProtection(protection),
            )
            .unwrap();
            let names = project_endpoint_aliases(&tx, &snapshot).unwrap();
            assert_eq!(names.is_empty(), taken, "{protection:?}");
        }
    }

    #[test]
    fn project_endpoint_aliases_keep_only_unique_serving_labels_within_the_read_budget() {
        use crate::network::ProjectEndpoint;
        let project = project();
        let other = ProjectScope {
            project_id: Uuid::from_u128(4),
            ..project
        };
        let mut tx = MemoryTransaction::default();
        let technical = format!("svc-{}-0", Uuid::from_u128(11));
        for (id, name) in [
            (11, "web"),
            (12, "duplicate"),
            (13, "duplicate"),
            (14, "1invalid"),
            (15, &technical),
            (16, "canaveral-ingress"),
            (17, "waiting"),
            (18, "svc-friendly"),
        ] {
            put_dns_service(&mut tx, project, id, name);
        }
        put_dns_service(&mut tx, other, 11, "web");
        put_dns_service(&mut tx, other, 20, "foreign");
        let endpoints = [11, 11, 12, 14, 15, 16, 18]
            .into_iter()
            .enumerate()
            .map(|(index, id)| ProjectEndpoint {
                service_id: Uuid::from_u128(id),
                replica: u16::from(index == 1),
                permit: index as u64 + 1,
                address: std::net::Ipv4Addr::new(10, 128, 0, index as u8 + 2),
                valid_until: 50,
            })
            .collect();
        let snapshot = ProjectEndpointSnapshot {
            version: 1,
            project,
            revision: Cursor(1),
            clock: 10,
            slices: Vec::new(),
            endpoints,
        };
        let expected = BTreeMap::from([
            ("svc-friendly".into(), Uuid::from_u128(18)),
            ("web".into(), Uuid::from_u128(11)),
        ]);
        assert_eq!(project_endpoint_aliases(&tx, &snapshot).unwrap(), expected);

        // A service being deleted holds no name, ready or not.
        let delete = |tx: &mut MemoryTransaction, id| {
            let collection = Collection::PermanentLive {
                project,
                resource_kind: PermanentKind::Service,
            };
            let key = RecordKey::Subject(Subject::Object(obj(collection, Uuid::from_u128(id))));
            let Some(Record::Resource(Resource::Permanent(mut value))) = tx.get(&key).unwrap()
            else {
                panic!("the service exists");
            };
            value.state = PermanentState::Deleting;
            tx.put(key, Record::Resource(Resource::Permanent(value)))
                .unwrap();
        };
        delete(&mut tx, 13);
        delete(&mut tx, 18);
        let expected = BTreeMap::from([
            ("duplicate".into(), Uuid::from_u128(12)),
            ("web".into(), Uuid::from_u128(11)),
        ]);
        assert_eq!(project_endpoint_aliases(&tx, &snapshot).unwrap(), expected);
        for id in 0..MAX_PROJECT_ENDPOINTS - 8 {
            put_dns_service(&mut tx, project, 100 + id as u128, "waiting");
        }
        assert_eq!(project_endpoint_aliases(&tx, &snapshot).unwrap(), expected);
        put_dns_service(&mut tx, project, 1_000_000, "web");
        assert!(project_endpoint_aliases(&tx, &snapshot).unwrap().is_empty());
    }

    fn put_project(tx: &mut MemoryTransaction, project: ProjectScope, name: &str) {
        let collection = Collection::Projects {
            organisation_id: project.organisation_id,
        };
        tx.put(
            RecordKey::Subject(Subject::Object(obj(collection, project.project_id))),
            Record::Resource(Resource::Project(Project {
                id: project.project_id,
                project,
                name: name.into(),
                created_at: 1,
                version: 1,
            })),
        )
        .unwrap();
    }

    #[test]
    fn a_project_label_is_its_own_name_only_while_no_other_project_shares_it() {
        let own = project();
        let sibling = |id: u128| ProjectScope {
            project_id: Uuid::from_u128(id),
            ..own
        };
        let mut tx = MemoryTransaction::default();
        assert_eq!(project_label(&tx, own).unwrap(), None);
        for (name, label) in [
            ("shop", Some("shop")),
            ("Web-Shop2", Some("web-shop2")),
            ("My shop", None),
            ("shop.example", None),
            ("2shop", None),
            ("-shop", None),
            ("shop-", None),
            ("sh\u{f6}p", None),
            (&"s".repeat(63), Some(&*"s".repeat(63))),
            (&"s".repeat(64), None),
        ] {
            put_project(&mut tx, own, name);
            assert_eq!(project_label(&tx, own).unwrap().as_deref(), label, "{name}");
        }

        // Another organisation's project never matters. One of the same
        // organisation withholds the label from both, whatever its case,
        // until either is renamed or deleted.
        put_project(&mut tx, own, "Shop");
        let foreign = ProjectScope {
            organisation_id: Uuid::from_u128(9),
            project_id: Uuid::from_u128(10),
        };
        put_project(&mut tx, foreign, "shop");
        assert_eq!(project_label(&tx, own).unwrap().as_deref(), Some("shop"));
        put_project(&mut tx, sibling(11), "SHOP");
        assert_eq!(project_label(&tx, own).unwrap(), None);
        assert_eq!(project_label(&tx, sibling(11)).unwrap(), None);
        put_project(&mut tx, sibling(11), "Store");
        assert_eq!(project_label(&tx, own).unwrap().as_deref(), Some("shop"));
        put_project(&mut tx, sibling(11), "shop");
        let collection = Collection::Projects {
            organisation_id: own.organisation_id,
        };
        tx.put(
            RecordKey::Subject(Subject::Object(obj(collection, Uuid::from_u128(11)))),
            Record::Tombstone,
        )
        .unwrap();
        assert_eq!(project_label(&tx, own).unwrap().as_deref(), Some("shop"));

        // Exactly the budget is still proof. One project more is not.
        for id in 0..MAX_PROJECT_ENDPOINTS - 2 {
            put_project(&mut tx, sibling(100 + id as u128), "Another");
        }
        assert_eq!(project_label(&tx, own).unwrap().as_deref(), Some("shop"));
        put_project(&mut tx, sibling(1_000_000), "Another");
        assert_eq!(project_label(&tx, own).unwrap(), None);
    }

    fn project() -> ProjectScope {
        ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        }
    }

    fn service() -> Object {
        service_object(project(), Uuid::from_u128(3))
    }

    fn consumer(object: Object, node: NodeActor) -> PermanentWork {
        PermanentWork {
            object,
            replica: 0,
            permit: ReportPermit {
                id: 4,
                reservation_revision: Some(1),
                protection: PermanentProtection::Local,
                node,
                generation: 1,
            },
        }
    }

    fn host(tenancy: NodeTenancy, incarnation: u64) -> Node {
        let mut cluster = NodeCluster {
            incarnation,
            tenancy,
            ..NodeCluster::default()
        };
        cluster.roles.host.insert(HostRole::Container);
        cluster.identity.enrolment_public_key = Some("fixture".into());
        Node {
            id: HOST.node_id,
            name: "Fixture host".into(),
            created_at: 1,
            version: 1,
            inventory: NodeInventory {
                features: Default::default(),
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 1,
                memory_bytes: 1024,
                gpu_memory_bytes: None,
                reported_at: 1,
                disk: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
            },
            cluster: Box::new(cluster),
        }
    }

    fn with_host(node: Node) -> MemoryTransaction {
        let mut tx = MemoryTransaction::default();
        tx.put(
            RecordKey::Subject(Subject::Object(obj(Collection::Nodes, node.id))),
            Record::Resource(Resource::Node(node)),
        )
        .unwrap();
        tx
    }

    fn refusal(tx: &MemoryTransaction, identity: Identity, work: PermanentWork) -> ErrorCode {
        match consumer_project(tx, identity, work) {
            Err(Failure::Rejected(code)) => code,
            Err(Failure::Store(error)) => panic!("expected a refusal, got {error:?}"),
            Ok(project) => panic!("expected a refusal, got {project:?}"),
        }
    }

    #[test]
    fn consumer_refusals_keep_their_codes_and_precedence() {
        let dedicated = NodeTenancy::Dedicated {
            organisation_id: project().organisation_id,
        };
        let tx = with_host(host(dedicated, HOST.incarnation));
        let foreign = NodeActor {
            node_id: Uuid::from_u128(0x11),
            incarnation: 1,
        };
        let vm = Object {
            collection: Collection::Permanent {
                project: project(),
                resource_kind: PermanentKind::Vm,
            },
            ..service()
        };
        // A caller that is not a node is refused before anything else.
        assert_eq!(
            refusal(&tx, Identity::Anonymous, consumer(vm, foreign)),
            ErrorCode::Unauthenticated
        );
        // A node reading through another host's execution, even a VM's.
        assert_eq!(
            refusal(&tx, Identity::Node(HOST), consumer(vm, foreign)),
            ErrorCode::PermanentReportAuthority
        );
        // A consumer that runs nothing, before the host is read: a stale
        // incarnation would otherwise refuse with its own code.
        let route = Object {
            collection: Collection::Permanent {
                project: project(),
                resource_kind: PermanentKind::Route,
            },
            ..service()
        };
        let stale = NodeActor {
            incarnation: HOST.incarnation + 1,
            ..HOST
        };
        assert_eq!(
            refusal(&tx, Identity::Node(stale), consumer(route, stale)),
            ErrorCode::NotFound
        );
        // An ineligible host, before its execution is read.
        let shared = with_host(host(NodeTenancy::Shared, HOST.incarnation));
        assert_eq!(
            refusal(&shared, Identity::Node(HOST), consumer(service(), HOST)),
            ErrorCode::NotFound
        );
        // An eligible host without a runnable execution under the permit.
        assert_eq!(
            refusal(&tx, Identity::Node(HOST), consumer(service(), HOST)),
            ErrorCode::NotFound
        );
    }

    #[test]
    fn a_reservation_on_another_node_is_corrupt() {
        let mut tx = MemoryTransaction::default();
        let assignment = permanent_assignment(service(), 0);
        let other = NodeActor {
            node_id: Uuid::from_u128(0x11),
            incarnation: 1,
        };
        tx.put(
            RecordKey::PermanentReservation(assignment),
            Record::PermanentReservation(PermanentReservation {
                object: service(),
                replica: 0,
                generation: 1,
                node: other,
            }),
        )
        .unwrap();
        assert!(matches!(
            project_candidates(&tx, project(), &[(HOST, assignment)], 50),
            Err(Failure::Store(StoreError::Corrupt))
        ));
        // So is a reservation in another project.
        let elsewhere = ProjectScope {
            project_id: Uuid::from_u128(98),
            ..project()
        };
        assert!(matches!(
            project_candidates(&tx, elsewhere, &[(other, assignment)], 50),
            Err(Failure::Store(StoreError::Corrupt))
        ));
        // An assignment without any reservation is corrupt too.
        assert!(matches!(
            project_candidates(&tx, project(), &[(HOST, Uuid::from_u128(99))], 50),
            Err(Failure::Store(StoreError::Corrupt))
        ));
    }
}
