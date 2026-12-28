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
fn who_changes_vms_adds_images_and_who_reads_vms_sees_them() {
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
    for actor in [f.owner, f.member, f.viewer] {
        assert_eq!(
            read_as(&f.tx, actor, get.clone()),
            Ok(View::Resource(stored.clone())),
            "{actor:?}"
        );
        let View::Page(page) = read_as(&f.tx, actor, list.clone()).unwrap() else {
            panic!("expected a page");
        };
        assert_eq!(page.items, std::slice::from_ref(&stored), "{actor:?}");
    }
    assert_eq!(read_as(&f.tx, f.other, get), Err(ErrorCode::NotFound));
    assert!(read_as(&f.tx, f.other, list).is_err());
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
        Applied::Rejected(ErrorCode::VersionConflict)
    );
    assert_eq!(f.send(f.owner, Some(1), remove(first)), Applied::Empty);
    assert!(matches!(
        f.send(f.owner, None, add(first)),
        Applied::Rejected(_)
    ));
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
