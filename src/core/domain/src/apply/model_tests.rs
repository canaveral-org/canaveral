use super::*;

struct Fixture {
    tx: MemoryTransaction,
    operator: Actor,
    sequence: u64,
}

const MODEL: u128 = 940;

fn spec() -> ModelSpec {
    ModelSpec {
        repository: "example/tiny".into(),
        revision: "0123456789abcdef0123456789abcdef01234567".into(),
        license: Some("apache-2.0".into()),
        files: vec![ModelFile {
            path: "tiny.gguf".into(),
            size_bytes: 40,
            sha256: "ab".repeat(32),
        }],
    }
}

fn held(progress: ModelProgress, in_use: bool) -> ModelReport {
    ModelReport::Held { progress, in_use }
}

impl Fixture {
    /// Two active nodes, no model.
    fn new() -> Self {
        let (mut tx, operator) = fixture();
        put_node(&mut tx, node(SECOND, false));
        Self {
            tx,
            operator,
            sequence: 11_000,
        }
    }

    fn with_model() -> Self {
        let mut f = Self::new();
        let nodes = vec![CONTROL.node_id, SECOND.node_id];
        assert!(matches!(
            f.add(f.operator, spec(), nodes),
            Applied::Resource(Resource::Model(_))
        ));
        f
    }

    fn send(&mut self, actor: Actor, version: Option<Version>, mutation: Mutation) -> Applied {
        self.sequence += 1;
        run(
            &mut self.tx,
            command(actor, self.sequence, version, mutation),
        )
    }

    fn add(&mut self, actor: Actor, spec: ModelSpec, nodes: Vec<Uuid>) -> Applied {
        let mutation = Mutation::AddModel {
            id: id(MODEL),
            spec: Box::new(spec),
            nodes,
        };
        self.send(actor, None, mutation)
    }

    fn report(&mut self, node: NodeActor, report: ModelReport) -> Applied {
        let mutation = Mutation::ReportModel {
            node,
            id: id(MODEL),
            report,
        };
        self.send(Actor::Node(node), None, mutation)
    }

    fn set_nodes(&mut self, nodes: Vec<Uuid>) -> Applied {
        let version = self.model().unwrap().version;
        let mutation = Mutation::SetModelNodes {
            id: id(MODEL),
            nodes,
        };
        self.send(self.operator, Some(version), mutation)
    }

    fn remove(&mut self) -> Applied {
        let version = self.model().unwrap().version;
        let mutation = Mutation::RemoveModel { id: id(MODEL) };
        self.send(self.operator, Some(version), mutation)
    }

    fn model(&self) -> Option<Model> {
        let object = obj(Collection::Models, id(MODEL));
        match read_as(
            &self.tx,
            self.operator,
            QueryKind::Get(Subject::Object(object)),
        ) {
            Ok(View::Resource(Resource::Model(model))) => {
                assert!(model.valid());
                Some(*model)
            }
            Err(ErrorCode::NotFound) => None,
            other => panic!("expected a model, got {other:?}"),
        }
    }

    fn copy(&self, node: NodeActor) -> ModelCopy {
        let model = self.model().unwrap();
        *model
            .copies
            .iter()
            .find(|copy| copy.node_id == node.node_id)
            .unwrap()
    }
}

#[test]
fn only_an_operator_declares_and_only_the_node_reports() {
    let mut f = Fixture::with_model();
    let (person, _) = put_person(&mut f.tx, 20, false);
    for (actor, refusal) in [
        (person, ErrorCode::NotFound),
        (Actor::Anonymous, ErrorCode::Unauthenticated),
    ] {
        assert_eq!(
            f.add(actor, spec(), vec![CONTROL.node_id]),
            Applied::Rejected(refusal)
        );
        let list = QueryKind::List {
            collection: Collection::Models,
            after: None,
            limit: 10,
        };
        assert_eq!(read_as(&f.tx, actor, list), Err(refusal));
    }

    let before = f.model();
    let ready = held(ModelProgress::Ready, false);
    let mutation = |node| Mutation::ReportModel {
        node,
        id: id(MODEL),
        report: ready,
    };
    let stale = NodeActor {
        incarnation: SECOND.incarnation + 1,
        ..SECOND
    };
    for (actor, node) in [
        (f.operator, SECOND),
        (Actor::Node(CONTROL), SECOND),
        (Actor::Node(stale), stale),
    ] {
        assert!(matches!(
            f.send(actor, None, mutation(node)),
            Applied::Rejected(_)
        ));
    }
    assert_eq!(f.model(), before);
    assert_eq!(f.report(SECOND, ready), Applied::Empty);
    assert_eq!(f.copy(SECOND).progress, ModelProgress::Ready);
    assert_eq!(f.copy(CONTROL).progress, ModelProgress::Waiting);
}

#[test]
fn a_model_goes_only_after_every_node_deleted_its_copy() {
    let mut f = Fixture::with_model();
    f.report(SECOND, held(ModelProgress::Ready, true));
    assert_eq!(f.remove(), Applied::Rejected(ErrorCode::ModelInUse));
    assert!(!f.model().unwrap().removing);

    f.report(SECOND, held(ModelProgress::Ready, false));
    assert_eq!(f.remove(), Applied::Empty);
    assert!(f.model().unwrap().removing);
    // A use that started at the same moment keeps the copy, not the model.
    f.report(SECOND, held(ModelProgress::Ready, true));
    assert!(f.copy(SECOND).removing);
    assert_eq!(
        f.set_nodes(vec![CONTROL.node_id]),
        Applied::Rejected(ErrorCode::ModelRemoving)
    );
    assert_eq!(f.report(CONTROL, ModelReport::Gone), Applied::Empty);
    assert_eq!(f.model().unwrap().copies.len(), 1);
    assert_eq!(f.report(SECOND, ModelReport::Gone), Applied::Empty);
    assert_eq!(f.model(), None);
    assert_eq!(
        f.report(SECOND, ModelReport::Gone),
        Applied::Rejected(ErrorCode::NotFound)
    );
    assert_eq!(
        f.add(f.operator, spec(), vec![CONTROL.node_id]),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
}

#[test]
fn a_copy_that_is_wanted_again_is_fetched_again() {
    let mut f = Fixture::with_model();
    f.report(SECOND, held(ModelProgress::Ready, false));
    f.set_nodes(vec![CONTROL.node_id]);
    assert!(f.copy(SECOND).removing);
    f.set_nodes(vec![CONTROL.node_id, SECOND.node_id]);
    assert_eq!(f.copy(SECOND), ModelCopy::waiting(SECOND.node_id));
    // The answer to the first request arrives late.
    f.report(SECOND, held(ModelProgress::Ready, false));
    f.report(SECOND, ModelReport::Gone);
    assert_eq!(f.copy(SECOND), ModelCopy::waiting(SECOND.node_id));
}

#[test]
fn byte_counts_leave_the_version_alone() {
    let mut f = Fixture::with_model();
    let bytes = |received_bytes| held(ModelProgress::Downloading { received_bytes }, false);
    f.report(SECOND, bytes(1));
    let version = f.model().unwrap().version;
    assert_eq!(version, 2);
    f.report(SECOND, bytes(30));
    assert_eq!(
        f.copy(SECOND).progress,
        ModelProgress::Downloading { received_bytes: 30 }
    );
    assert_eq!(f.model().unwrap().version, version);
    assert_eq!(
        f.report(SECOND, bytes(41)),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    f.report(SECOND, held(ModelProgress::Ready, false));
    assert_eq!(f.model().unwrap().version, version + 1);
    f.report(SECOND, held(ModelProgress::Ready, false));
    assert_eq!(f.model().unwrap().version, version + 1);
}

#[test]
fn a_removed_node_is_not_waited_for() {
    let mut f = Fixture::with_model();
    f.report(CONTROL, held(ModelProgress::Ready, false));
    f.remove();
    f.report(CONTROL, ModelReport::Gone);
    assert_eq!(f.model().unwrap().copies.len(), 1);
    let version = fixture_node(&f.tx, SECOND).version;
    let removal = Mutation::RemoveNode {
        node: SECOND,
        force: false,
    };
    assert_eq!(f.send(f.operator, Some(version), removal), Applied::Empty);
    assert_eq!(f.model(), None);
}

#[test]
fn invalid_declarations_are_refused() {
    let mut f = Fixture::new();
    let mut moving = spec();
    moving.revision = "main".into();
    let control = CONTROL.node_id;
    for (spec, nodes, code) in [
        (moving, vec![control], ErrorCode::InvalidRequest),
        (spec(), vec![], ErrorCode::InvalidRequest),
        (spec(), vec![control, control], ErrorCode::InvalidRequest),
        (spec(), vec![id(9_999)], ErrorCode::NotFound),
    ] {
        assert_eq!(f.add(f.operator, spec, nodes), Applied::Rejected(code));
    }
    assert_eq!(f.model(), None);
}

#[test]
fn a_use_that_starts_during_a_release_blocks_no_other_change() {
    let mut f = Fixture::with_model();
    let only = vec![CONTROL.node_id];
    assert!(matches!(f.set_nodes(only.clone()), Applied::Resource(_)));
    f.report(SECOND, held(ModelProgress::Ready, true));
    assert!(f.copy(SECOND).removing && f.copy(SECOND).in_use);

    assert!(matches!(f.set_nodes(only), Applied::Resource(_)));
    assert!(f.copy(SECOND).removing, "the node must still delete it");
    assert_eq!(f.remove(), Applied::Empty);
    assert!(f.model().unwrap().removing);
}

/// A service whose first container reads the model, in a project of its own.
struct Reading {
    f: Fixture,
    owner: Actor,
    object: Object,
}

impl Reading {
    fn new(f: Fixture) -> Self {
        let mut f = f;
        let (owner, account) = put_person(&mut f.tx, 20, false);
        let project = ProjectScope {
            organisation_id: id(130),
            project_id: id(131),
        };
        put_tenant(
            &mut f.tx,
            project,
            &[(account, OrganisationRole::Owner, ProjectRole::Admin)],
        );
        let object = obj(
            Collection::Permanent {
                project,
                resource_kind: PermanentKind::Service,
            },
            id(941),
        );
        Self { f, owner, object }
    }

    fn spec(model: Option<u128>) -> PermanentSpec {
        let mut spec = permanent_tests::spec(PermanentKind::Service, 1);
        let PermanentConfig::Service(service) = &mut spec.workload else {
            unreachable!()
        };
        service.containers[0].model = model.map(|model| ServiceModelRef { id: id(model) });
        spec
    }

    fn create(&mut self, model: Option<u128>) -> Applied {
        let mutation = Mutation::CreatePermanent {
            object: self.object,
            spec: Box::new(Self::spec(model)),
            manager: PermanentManager::Direct,
        };
        self.f.send(self.owner, None, mutation)
    }

    fn edit(&mut self, model: Option<u128>, replicas: u16) -> Applied {
        let mut spec = Self::spec(model);
        let PermanentConfig::Service(service) = &mut spec.workload else {
            unreachable!()
        };
        service.replicas = replicas;
        let version = self.stored().version;
        let mutation = Mutation::EditPermanent {
            object: self.object,
            patch: serde_json::to_value(&spec).unwrap(),
            manager: PermanentManager::Direct,
        };
        self.f.send(self.owner, Some(version), mutation)
    }

    fn stored(&self) -> PermanentResource {
        match required(&self.f.tx, self.object) {
            Ok(Resource::Permanent(value)) => *value,
            _ => panic!("expected a service"),
        }
    }
}

#[test]
fn a_service_names_a_model_that_is_there_to_stay() {
    let mut r = Reading::new(Fixture::new());
    assert_eq!(
        r.create(Some(MODEL)),
        Applied::Rejected(ErrorCode::ModelUnresolved)
    );
    assert!(matches!(r.create(None), Applied::Resource(_)));
    assert_eq!(
        r.edit(Some(MODEL), 1),
        Applied::Rejected(ErrorCode::ModelUnresolved)
    );

    let mut r = Reading::new(Fixture::with_model());
    r.f.report(SECOND, held(ModelProgress::Ready, false));
    r.f.remove();
    assert_eq!(
        r.create(Some(MODEL)),
        Applied::Rejected(ErrorCode::ModelRemoving)
    );
}

#[test]
fn a_service_whose_model_is_gone_still_takes_other_edits() {
    let mut r = Reading::new(Fixture::with_model());
    assert!(matches!(r.create(Some(MODEL)), Applied::Resource(_)));
    r.f.remove();
    for node in [CONTROL, SECOND] {
        r.f.report(node, ModelReport::Gone);
    }
    assert_eq!(r.f.model(), None);
    assert!(matches!(r.edit(Some(MODEL), 3), Applied::Resource(_)));
    assert_eq!(
        r.edit(Some(MODEL + 5), 3),
        Applied::Rejected(ErrorCode::ModelUnresolved)
    );
    let edited = r.edit(None, 3);
    assert!(matches!(edited, Applied::Resource(_)), "{edited:?}");
    assert_eq!(
        r.edit(Some(MODEL), 3),
        Applied::Rejected(ErrorCode::ModelUnresolved)
    );
}

#[test]
fn a_node_reads_only_the_models_it_has_a_copy_of() {
    let mut f = Fixture::new();
    for (model, node) in [(1, CONTROL), (2, SECOND), (3, CONTROL)] {
        let mutation = Mutation::AddModel {
            id: id(MODEL + model),
            spec: Box::new(spec()),
            nodes: vec![node.node_id],
        };
        let added = f.send(f.operator, None, mutation);
        assert!(matches!(added, Applied::Resource(_)), "{added:?}");
    }
    let ask = |node: NodeActor, after, limit| QueryKind::NodeModels {
        node: node.node_id,
        after,
        limit,
    };
    let read = |node, after, limit| {
        let Ok(View::Page(page)) = read_as(&f.tx, Actor::Internal, ask(node, after, limit)) else {
            panic!("expected a page");
        };
        let ids = page.items.iter().map(|item| match item {
            Resource::Model(model) => model.id,
            other => panic!("expected a model, got {other:?}"),
        });
        (ids.collect::<Vec<_>>(), page.next_after)
    };
    let (first, second, third) = (id(MODEL + 1), id(MODEL + 2), id(MODEL + 3));
    assert_eq!(read(CONTROL, None, 10), (vec![first, third], None));
    assert_eq!(read(CONTROL, None, 1), (vec![first], Some(first)));
    assert_eq!(read(CONTROL, Some(first), 10), (vec![third], None));
    assert_eq!(read(SECOND, None, 10), (vec![second], None));

    for actor in [f.operator, Actor::Node(SECOND), Actor::Anonymous] {
        assert!(read_as(&f.tx, actor, ask(SECOND, None, 10)).is_err());
    }
}
