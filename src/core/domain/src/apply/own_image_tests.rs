//! A project's own system images through real apply: who may do what, how many
//! there can be, and when one may go.

use super::{database_tests::Fixture, *};
use crate::testing::compute::{vm_object, vm_spec};

fn spec() -> OwnImageSpec {
    OwnImageSpec {
        name: "Our base".into(),
        architecture: "aarch64".into(),
        source: "https://images.example.com/base.qcow2".into(),
        checksum: format!("sha256:{}", "ab".repeat(32)),
        download_bytes: None,
        format: OwnImageFormat::Qcow2,
    }
}

fn add(object: Object) -> Mutation {
    Mutation::AddOwnImage {
        object,
        spec: Box::new(spec()),
    }
}

fn remove(object: Object) -> Mutation {
    Mutation::RemoveOwnImage { object }
}

fn added(reply: Applied) -> OwnImage {
    let Applied::Resource(Resource::OwnImage(image)) = reply else {
        panic!("expected an image, got {reply:?}");
    };
    *image
}

fn create_vm(object: Object, image: Uuid) -> Mutation {
    let mut spec = vm_spec("aarch64");
    let PermanentConfig::Vm(vm) = &mut spec.workload else {
        unreachable!()
    };
    vm.boot = VmBoot::Linux {
        image: ImageRef { id: image },
    };
    Mutation::CreatePermanent {
        object,
        spec: Box::new(spec),
        manager: PermanentManager::Direct,
    }
}

#[test]
fn who_builds_adds_images_and_sees_them() {
    let mut f = Fixture::new();
    let object = own_image_object(f.project, id(800));
    let get = QueryKind::Get(Subject::Object(object));
    let list = QueryKind::List {
        collection: object.collection,
        after: None,
        limit: 10,
    };
    let refused = [f.member, f.viewer, f.other];
    for actor in refused {
        assert!(
            matches!(
                f.send(actor, None, add(object)),
                Applied::Rejected(ErrorCode::Forbidden | ErrorCode::NotFound)
            ),
            "{actor:?}"
        );
    }
    let mut wrong = spec();
    wrong.checksum = "latest".into();
    let wrong = Mutation::AddOwnImage {
        object,
        spec: Box::new(wrong),
    };
    assert_eq!(
        f.send(f.owner, None, wrong),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    let image = added(f.send(f.owner, None, add(object)));
    assert_eq!((image.version, &image.spec), (1, &spec()));
    for actor in refused {
        assert!(
            matches!(
                f.send(actor, Some(1), remove(object)),
                Applied::Rejected(ErrorCode::Forbidden | ErrorCode::NotFound)
            ),
            "{actor:?}"
        );
    }
    let stored = Resource::OwnImage(Box::new(image));
    assert_eq!(
        read_as(&f.tx, f.owner, get.clone()),
        Ok(View::Resource(stored.clone()))
    );
    let View::Page(page) = read_as(&f.tx, f.owner, list.clone()).unwrap() else {
        panic!("expected a page");
    };
    assert_eq!(page.items, [stored]);
    for actor in refused {
        assert_eq!(
            read_as(&f.tx, actor, get.clone()),
            Err(ErrorCode::NotFound),
            "{actor:?}"
        );
        assert!(read_as(&f.tx, actor, list.clone()).is_err(), "{actor:?}");
    }
}

#[test]
fn a_removed_image_keeps_its_id_and_frees_its_place() {
    let mut f = Fixture::new();
    let [first, second, third] = [800, 801, 802].map(|n| own_image_object(f.project, id(n)));
    let count = RecordKey::OwnImageCount(f.project);
    added(f.send(f.owner, None, add(first)));
    assert_eq!(
        f.send(f.owner, None, add(first)),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    f.tx.put(count.clone(), Record::OwnImageCount(MAX_OWN_IMAGES - 1))
        .unwrap();
    added(f.send(f.owner, None, add(second)));
    assert_eq!(
        f.send(f.owner, None, add(third)),
        Applied::Rejected(ErrorCode::SystemImageQuota)
    );
    assert_eq!(
        f.send(f.owner, Some(2), remove(first)),
        Applied::PermanentVersionConflict { version: 1 }
    );
    assert_eq!(
        f.send(f.owner, None, remove(first)),
        Applied::Rejected(ErrorCode::PreconditionRequired)
    );
    assert_eq!(f.send(f.owner, Some(1), remove(first)), Applied::Empty);
    assert_eq!(
        f.send(f.owner, None, add(first)),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    added(f.send(f.owner, None, add(third)));
    assert_eq!(
        f.tx.get(&count),
        Ok(Some(Record::OwnImageCount(MAX_OWN_IMAGES)))
    );
}

#[test]
fn an_image_stays_while_a_vm_of_its_project_starts_from_it() {
    let mut f = Fixture::new();
    let image = own_image_object(f.project, id(800));
    let same_id_elsewhere = own_image_object(f.foreign_project, id(800));
    added(f.send(f.owner, None, add(image)));
    added(f.send(f.other, None, add(same_id_elsewhere)));
    // The machine that counts comes after a full page of others.
    let page = u128::from(MAX_PAGE_SIZE);
    for number in 0..page {
        let other = vm_object(f.project, id(10_000 + number));
        let reply = f.send(f.owner, None, create_vm(other, id(801)));
        assert!(!matches!(reply, Applied::Rejected(_)), "{reply:?}");
    }
    let machine = vm_object(f.project, id(10_000 + page));
    let reply = f.send(f.owner, None, create_vm(machine, id(800)));
    assert!(!matches!(reply, Applied::Rejected(_)), "{reply:?}");
    assert_eq!(
        f.send(f.owner, Some(1), remove(image)),
        Applied::Rejected(ErrorCode::SystemImageInUse)
    );
    // Another project's image with the same ID is another image.
    assert_eq!(
        f.send(f.other, Some(1), remove(same_id_elsewhere)),
        Applied::Empty
    );
    let delete = Mutation::DeletePermanent { object: machine };
    let reply = f.send(f.owner, Some(1), delete);
    assert!(!matches!(reply, Applied::Rejected(_)), "{reply:?}");
    // Its node may still read the image until the machine is really gone.
    assert_eq!(
        f.send(f.owner, Some(1), remove(image)),
        Applied::Rejected(ErrorCode::SystemImageInUse)
    );
    let confirm = command(
        Actor::Node(CONTROL),
        11_000,
        None,
        Mutation::ConfirmPermanentRemoval { object: machine },
    );
    let gone = run(&mut f.tx, confirm);
    assert!(!matches!(gone, Applied::Rejected(_)), "{gone:?}");
    assert_eq!(f.send(f.owner, Some(1), remove(image)), Applied::Empty);
}

#[test]
fn a_project_with_an_image_stays_until_the_image_is_removed() {
    let mut f = Fixture::new();
    // The one with a single member, so nothing else keeps it.
    let image = own_image_object(f.foreign_project, id(800));
    added(f.send(f.other, None, add(image)));
    let delete = Mutation::Delete {
        object: project_object(f.foreign_project),
    };
    assert_eq!(
        f.send(f.other, Some(1), delete.clone()),
        Applied::Rejected(ErrorCode::ParentNotEmpty)
    );
    assert_eq!(f.send(f.other, Some(1), remove(image)), Applied::Empty);
    let gone = f.send(f.other, Some(1), delete);
    assert!(!matches!(gone, Applied::Rejected(_)), "{gone:?}");
}

#[test]
fn only_who_builds_in_the_project_hears_of_its_images() {
    let mut f = Fixture::new();
    let object = own_image_object(f.project, id(800));
    let watches = [
        (f.viewer, f.project, 0),
        (f.member, f.project, 0),
        (f.owner, f.project, 2),
        (f.other, f.foreign_project, 0),
    ]
    .map(|(actor, project, expected)| {
        let watch = WatchScope::Project { project };
        let query = Query {
            actor,
            at: AT,
            kind: QueryKind::WatchCheckpoint(watch),
        };
        let point = read_view(&f.tx, query).unwrap().unwrap();
        let View::WatchCheckpoint(grant) = point.value else {
            panic!("expected a watch checkpoint");
        };
        let scope = Scope {
            actor,
            watch,
            grant,
            at: AT,
            limit: 10,
        };
        (scope, point.cursor, expected)
    });
    added(f.send(f.owner, None, add(object)));
    assert_eq!(f.send(f.owner, Some(1), remove(object)), Applied::Empty);
    for (scope, cursor, expected) in watches {
        let batch = scan_changes(&f.tx, scope, cursor).unwrap().unwrap();
        let seen = batch
            .records
            .iter()
            .filter(|record| record.subject == Subject::Object(object))
            .count();
        assert_eq!(seen, expected, "{:?}", scope.actor);
    }
}

#[test]
fn a_snapshot_with_a_broken_image_is_refused() {
    let project = Fixture::new().project;
    let object = own_image_object(project, id(800));
    let key = RecordKey::Subject(Subject::Object(object));
    let check = |key: &RecordKey, record: &Record| {
        crate::persistence::check_snapshot_row(key, record, id(1))
    };
    let good = OwnImage {
        id: object.id,
        project,
        version: 1,
        spec: spec(),
    };
    let row = |image: &OwnImage| Record::Resource(Resource::OwnImage(Box::new(image.clone())));
    assert_eq!(check(&key, &row(&good)), Ok(()));
    let count = RecordKey::OwnImageCount(project);
    assert_eq!(
        check(&count, &Record::OwnImageCount(MAX_OWN_IMAGES)),
        Ok(())
    );

    let refused = Err("invalid system image row in snapshot");
    let changes: [fn(&mut OwnImage); 3] = [
        |image| image.id = id(801),
        |image| image.version = 2,
        |image| image.spec.checksum = "latest".into(),
    ];
    for change in changes {
        let mut image = good.clone();
        change(&mut image);
        assert_eq!(check(&key, &row(&image)), refused, "{image:?}");
    }
    for number in [0, MAX_OWN_IMAGES + 1] {
        assert_eq!(check(&count, &Record::OwnImageCount(number)), refused);
    }
    assert_eq!(check(&count, &row(&good)), refused);
}
