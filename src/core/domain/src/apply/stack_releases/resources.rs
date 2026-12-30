use super::*;

pub(super) struct Prepared {
    pub volumes: Plan,
    pub steps: Vec<StackReleaseResource>,
}

impl StackReleaseResource {
    pub(super) fn route(&self) -> bool {
        matches!(
            self.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Route,
                ..
            }
        )
    }

    pub(super) fn service(&self) -> bool {
        matches!(
            self.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Service,
                ..
            }
        )
    }

    pub(super) fn deletes(&self) -> bool {
        self.operations.last().is_some_and(|mutation| {
            matches!(
                mutation,
                Mutation::DeleteVolume { .. } | Mutation::DeletePermanent { .. }
            )
        })
    }

    pub(super) fn before_services(&self) -> bool {
        !self.route() && !self.service() && !self.deletes()
    }

    pub(super) fn owner(&self) -> Owner {
        if self.route() {
            Owner::Network
        } else if self.service() {
            Owner::Container
        } else {
            Owner::Storage
        }
    }

    pub(super) fn completed(&self) -> StackReleaseStepAction {
        if self.deletes() {
            StackReleaseStepAction::Removed
        } else {
            StackReleaseStepAction::Installed
        }
    }
}

fn state(record: Option<&Resource>) -> StorageResult<Option<Fingerprint>> {
    let value = match record {
        Some(Resource::Volume(row)) => {
            serde_json::to_vec(&(&row.spec, row.managed_by, row.drift, row.state))
        }
        Some(Resource::Permanent(row)) => {
            serde_json::to_vec(&(&row.spec, row.managed_by, row.drift, row.state))
        }
        None => return Ok(None),
        _ => return Err(StoreError::Corrupt),
    };
    Ok(Some(Fingerprint::of(
        &value.map_err(|_| StoreError::Corrupt)?,
    )))
}

pub(super) fn prepare(
    target: ReleaseTarget<'_>,
    reader: &impl Reader,
    requested: &[StackReleaseResource],
) -> Decision<Prepared> {
    let mut steps = requested.to_vec();
    steps.sort_by_key(|step| {
        if step.before_services() {
            0
        } else if step.route() {
            1
        } else if step.service() {
            2
        } else {
            3
        }
    });
    let mut seen = BTreeSet::new();
    let mut volumes = Plan::new(Applied::Empty);
    let mut routes = Plan::new(Applied::Empty);
    for step in &mut steps {
        mutation::name(&step.name)?;
        if !seen.insert(step.object)
            || step.object.collection.project() != Some(target.project)
            || (!step.route()
                && !step.service()
                && step.object.collection
                    != (Collection::Volumes {
                        project: target.project,
                    }))
            || !(1..=2).contains(&step.operations.len())
        {
            return Err(ErrorCode::InvalidRequest.into());
        }
        let current = object_resource(reader, step.object)?;
        step.expected_state = state(current.as_ref())?;
        let owner = match &current {
            Some(Resource::Volume(row)) if row.spec.name == step.name => Some(row.managed_by),
            Some(Resource::Permanent(row)) if row.spec.name == step.name => Some(row.managed_by),
            None => None,
            _ => return Err(ErrorCode::PermanentManagementConflict.into()),
        };
        if owner.is_some_and(|owner| owner != target.manager() && !owner.is_direct()) {
            return Err(ErrorCode::PermanentManagementConflict.into());
        }
        for (index, operation) in step.operations.iter().enumerate() {
            let last = index + 1 == step.operations.len();
            let valid = match operation {
                Mutation::CreatePermanent {
                    object,
                    spec,
                    manager,
                } if step.route() => {
                    *object == step.object
                        && owner.is_none()
                        && last
                        && index == 0
                        && *manager == target.manager()
                        && spec.name == step.name
                }
                Mutation::EditPermanent {
                    object, manager, ..
                } if step.route() => {
                    *object == step.object
                        && last
                        && *manager == target.manager()
                        && (owner == Some(*manager) || index == 1)
                }
                Mutation::DeletePermanent { object } if step.route() => {
                    *object == step.object && last && owner.is_some()
                }
                Mutation::ManagePermanent { object, manager } if step.route() => {
                    *object == step.object
                        && index == 0
                        && owner.is_some()
                        && (if step.deletes() {
                            manager.is_direct()
                        } else {
                            *manager == target.manager()
                        })
                }
                Mutation::DeletePermanent { object } if step.service() => {
                    *object == step.object
                        && owner == Some(PermanentManager::Direct)
                        && index == 0
                        && last
                }
                Mutation::CreateVolume {
                    object,
                    spec,
                    manager,
                    snapshot_id: None,
                } if !step.route() && !step.service() => {
                    *object == step.object
                        && owner.is_none()
                        && last
                        && index == 0
                        && *manager == target.manager()
                        && spec.name == step.name
                }
                Mutation::EditVolume {
                    object,
                    name: None,
                    manager,
                    ..
                } if !step.route() && !step.service() => {
                    *object == step.object
                        && last
                        && *manager == target.manager()
                        && (owner == Some(*manager) || index == 1)
                }
                Mutation::ManageVolume { object, manager } if !step.route() && !step.service() => {
                    *object == step.object
                        && index == 0
                        && owner.is_some()
                        && (if step.deletes() {
                            manager.is_direct()
                        } else {
                            *manager == target.manager()
                        })
                }
                Mutation::DeleteVolume { object } if !step.route() && !step.service() => {
                    *object == step.object && last && owner.is_some()
                }
                _ => false,
            };
            if !valid {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let access = mutation_access(operation)?;
            check(reader, target.identity, access.action, access.target)?;
        }
        let staged = if step.before_services() {
            let changes = execute(target, &Overlay::new(reader, &volumes.writes), step, true)?;
            Some((&mut volumes, changes))
        } else if step.route() || step.service() {
            let changes = execute(target, &Overlay::new(reader, &routes.writes), step, true)?;
            Some((&mut routes, changes))
        } else {
            None
        };
        if let Some((plan, changes)) = staged {
            plan.absorb(step.owner(), changes);
        }
    }
    Ok(Prepared { volumes, steps })
}

pub(super) fn preflight_removals(
    target: ReleaseTarget<'_>,
    reader: &impl Reader,
    steps: &[StackReleaseResource],
) -> Decision<()> {
    for step in steps
        .iter()
        .filter(|step| !step.route() && !step.service() && step.deletes())
    {
        match execute(target, reader, step, true) {
            Ok(_) | Err(Failure::Rejected(ErrorCode::VolumeWriterBusy)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn execute(
    target: ReleaseTarget<'_>,
    reader: &impl Reader,
    step: &StackReleaseResource,
    preflight: bool,
) -> Decision<Plan> {
    let current = object_resource(reader, step.object)?;
    if state(current.as_ref())? != step.expected_state {
        return Err(ErrorCode::PermanentManagementConflict.into());
    }
    let mut plan = Plan::new(Applied::Empty);
    let identity = if preflight {
        target.identity
    } else {
        Identity::Internal
    };
    for mutation in &step.operations {
        let view = Overlay::new(reader, &plan.writes);
        let command = CommandV2 {
            actor: Actor::Internal,
            at: target.at,
            operation: None,
            if_match: object_resource(&view, step.object)?
                .as_ref()
                .map(Resource::version),
            mutation: mutation.clone(),
        };
        let staged = if step.route() || step.service() {
            permanent::prepare(&view, &environment::Quota, identity, &command)?
        } else {
            storage::prepare(&view, identity, &command, CommandRules::CURRENT)?
        };
        if step.route() && !step.deletes() {
            if let Applied::Resource(Resource::Permanent(row)) = &staged.outcome {
                if let PermanentConfig::Route(route) = &row.spec.workload {
                    network::require_stack_listener_available(&view, step.object, &route.listener)?;
                }
            }
        }
        plan.outcome = staged.outcome.clone();
        plan.absorb(step.owner(), staged);
    }
    Ok(plan)
}

/// Preflight plans against staged records without publishing any changes.
pub(super) struct Overlay<'a> {
    reader: &'a dyn Reader,
    writes: &'a [(RecordKey, Record)],
}

impl<'a> Overlay<'a> {
    pub(super) fn new(reader: &'a dyn Reader, writes: &'a [(RecordKey, Record)]) -> Self {
        Self { reader, writes }
    }
}

impl Reader for Overlay<'_> {
    fn executor_slots(&self) -> bool {
        self.reader.executor_slots()
    }

    fn get(&self, key: &RecordKey) -> StorageResult<Option<Record>> {
        match self.writes.iter().rev().find(|(changed, _)| changed == key) {
            Some((_, Record::Pruned)) => Ok(None),
            Some((_, record)) => Ok(Some(record.clone())),
            None => self.reader.get(key),
        }
    }

    fn objects(
        &self,
        collection: Collection,
        after: Option<Uuid>,
        limit: usize,
    ) -> StorageResult<Vec<(Object, Record)>> {
        let mut rows: BTreeMap<_, _> = self
            .reader
            .objects(collection, after, limit.saturating_add(self.writes.len()))?
            .into_iter()
            .collect();
        for (key, record) in self.writes {
            if let RecordKey::Subject(Subject::Object(object)) = key {
                if object.collection == collection && after.is_none_or(|after| object.id > after) {
                    if *record == Record::Pruned {
                        rows.remove(object);
                    } else {
                        rows.insert(*object, record.clone());
                    }
                }
            }
        }
        Ok(rows.into_iter().take(limit).collect())
    }

    fn ephemeral_assignment_ids(
        &self,
        after: Option<Uuid>,
        limit: usize,
    ) -> StorageResult<Vec<Uuid>> {
        self.reader.ephemeral_assignment_ids(after, limit)
    }

    fn has_active_protected_execution(&self, node: NodeActor) -> StorageResult<bool> {
        self.reader.has_active_protected_execution(node)
    }

    fn change_bounds(&self) -> StorageResult<(Cursor, Cursor)> {
        self.reader.change_bounds()
    }

    fn change_rows(&self, after: Cursor, limit: usize) -> StorageResult<Vec<ChangeRecord>> {
        self.reader.change_rows(after, limit)
    }
}
