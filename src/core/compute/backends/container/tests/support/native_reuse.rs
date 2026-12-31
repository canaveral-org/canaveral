//! Starts a replica from the image the engine still has. Every registry in
//! this file is gone by the time [`native_registry::pinned`] returns.
use super::linux::{ctr, require_started};
use super::native_registry;
use canaveral_container::registry::{LocalImage, PulledImage, RegistryProject, ResolvedImage};
use canaveral_container::*;
use canaveral_domain_container::ProjectImage;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

pub(crate) const CASE: &str = "a_pinned_image_starts_again_without_its_registry";
pub(crate) const REBOOT_CASE: &str = "a_pinned_image_starts_after_a_reboot_without_its_registry";
/// Where the first case leaves the pin for the second one.
const PIN: &str = "reuse-pin.json";

struct Fixture<'a> {
    root: &'a Path,
    project: RegistryProject,
    request: &'a dyn Fn(u64) -> Request,
    floors: &'a AuthorityFloors,
}

impl Fixture<'_> {
    /// A new execution of the same replica.
    fn request(&self, operation: u64, permit: u128) -> Request {
        let mut request = (self.request)(3000 + 10 * permit as u64 + operation);
        request.execution.permit = Uuid::from_u128(0x7000 + permit).try_into().unwrap();
        request
    }

    fn find(&self, runtime: &Runtime, project: RegistryProject, pin: &ResolvedImage) -> LocalImage {
        let preparer = runtime.image_preparer(self.request(1, 1).execution);
        let preparer = preparer.expect("the namespace of this organisation is owned");
        preparer.find(project, pin).unwrap()
    }

    fn ready(&self, runtime: &Runtime, pin: &ResolvedImage) -> PulledImage {
        match self.find(runtime, self.project, pin) {
            LocalImage::Ready(image) => *image,
            LocalImage::Absent => panic!("the engine no longer has the image"),
            LocalImage::Damaged => panic!("the engine changed the image"),
        }
    }

    fn start(&self, runtime: &mut Runtime, permit: u128, image: PulledImage) {
        let spec = ReplicaSpec {
            containers: vec![ContainerSpec {
                name: "hello".to_owned().try_into().unwrap(),
                image: image.image_digest().clone(),
                command: vec!["/hello".into()],
                working_directory: None,
                environment: Default::default(),
                secret_variables: Default::default(),
                limits: Limits {
                    cpu_millis: 500,
                    memory_bytes: 32 << 20,
                    processes: 32,
                },
                ports: Vec::new(),
                volumes: Vec::new(),
                temporary_folders: Vec::new(),
                secrets: Vec::new(),
                profile: canaveral_container::Profile::Standard,
            }],
        };
        let create = self.request(1, permit);
        let images = vec![image];
        let created =
            runtime.create_with_registry_images(self.project, create, spec, images, self.floors);
        assert_eq!(created.unwrap(), Outcome::Applied(Effect::Create));
        require_started(
            self.root,
            runtime.start(self.request(2, permit), self.floors),
        );
        self.running(runtime, permit);
    }

    fn running(&self, runtime: &mut Runtime, permit: u128) {
        let execution = self.request(1, permit).execution;
        let probe = runtime.observe_current(execution, self.floors).unwrap();
        assert!(!probe.held);
        assert_eq!(probe.replica, Lifecycle::Running);
    }

    fn end(&self, runtime: &mut Runtime, permit: u128) {
        assert_eq!(
            runtime.stop(self.request(3, permit), self.floors).unwrap(),
            Outcome::Applied(Effect::Stop)
        );
        assert_eq!(
            runtime
                .destroy(self.request(4, permit), self.floors)
                .unwrap(),
            Outcome::Applied(Effect::Destroy)
        );
    }

    fn unused(&self, runtime: &Runtime) -> UnusedImages {
        let unused = runtime.unused_images();
        unused.expect("the namespace of this organisation is owned")
    }

    /// Leaves 8 MiB on the engine's disk.
    fn fill(&self) -> PathBuf {
        let path = self.root.join("root/filler");
        let file = fs::File::create(&path).unwrap();
        let disk = rustix::fs::fstatvfs(&file).unwrap();
        let bytes = disk.f_bavail * disk.f_frsize - (8 << 20);
        rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, bytes).unwrap();
        path
    }

    /// Every unpacked copy of the image's one file.
    fn unpacked(&self) -> Vec<PathBuf> {
        let snapshots = "root/io.containerd.snapshotter.v1.overlayfs/snapshots";
        let layers = fs::read_dir(self.root.join(snapshots)).unwrap();
        let files = layers.map(|layer| layer.unwrap().path().join("fs/hello"));
        files.filter(|file| file.exists()).collect()
    }
}

pub(crate) fn run(
    root: &Path,
    project: RegistryProject,
    request: &dyn Fn(u64) -> Request,
    open: impl Fn() -> Runtime,
    floors: &AuthorityFloors,
) {
    let fixture = Fixture {
        root,
        project,
        request,
        floors,
    };
    let (pin, fetched) = native_registry::pinned(root, project);
    let mut runtime = open();
    fixture.start(&mut runtime, 1, fetched);
    fixture.end(&mut runtime, 1);

    // The same run of the program: stop, then start without the registry.
    let image = fixture.ready(&runtime, &pin);
    fixture.start(&mut runtime, 2, image);
    // Looking the image up again disturbs no replica that runs from it.
    fixture.ready(&runtime, &pin);
    fixture.running(&mut runtime, 2);
    let other = RegistryProject {
        project: Uuid::from_u128(77).try_into().unwrap(),
        ..project
    };
    assert!(matches!(
        fixture.find(&runtime, other, &pin),
        LocalImage::Absent
    ));

    // As the version before this one left it, no layer says what its files
    // should be. The container needs them, so they stay. The image under its
    // new name is unpacked once, and create, which comes second, needs no room.
    for snapshot in ctr(root, &["snapshots", "list"]).lines() {
        let words: Vec<_> = snapshot.split_whitespace().collect();
        if let [name, .., "Committed"] = words[..] {
            ctr(root, &["snapshots", "label", name, "canaveral.files="]);
        }
    }
    let (pin, fetched) = native_registry::pinned(root, project);
    let images = [fetched];
    let preparer = runtime.image_preparer(fixture.request(1, 1).execution);
    let preparer = preparer.unwrap();
    preparer.prepare(&images).unwrap();
    let filler = fixture.fill();
    preparer.prepare(&images).unwrap();
    fs::remove_file(filler).unwrap();
    assert!(matches!(
        fixture.find(&runtime, project, &pin),
        LocalImage::Absent
    ));
    fixture.running(&mut runtime, 2);
    fixture.end(&mut runtime, 2);
    // Create takes the layer as the preparer left it, and notes nothing down.
    let [image] = images;
    fixture.start(&mut runtime, 3, image);
    fixture.end(&mut runtime, 3);
    assert!(matches!(
        fixture.find(&runtime, project, &pin),
        LocalImage::Absent
    ));
    // Without a container on it, the next preparer replaces the layer. It is
    // used again from then.
    let (pin, fetched) = native_registry::pinned(root, project);
    let images = [fetched];
    preparer.prepare(&images).unwrap();
    let [image] = images;
    fixture.start(&mut runtime, 4, image);
    fixture.end(&mut runtime, 4);
    fixture.ready(&runtime, &pin);

    // Another run of the program reads the files again.
    drop((runtime, preparer));
    let mut runtime = open();
    let image = fixture.ready(&runtime, &pin);
    fixture.start(&mut runtime, 5, image);
    fixture.end(&mut runtime, 5);
    let views = ctr(root, &["snapshots", "list"]);
    assert!(!views.contains("canaveral-layers-"), "{views}");

    // One changed byte, as a bad disk leaves it. The engine does not notice.
    drop(runtime);
    let [file] = fixture.unpacked().try_into().unwrap();
    let sound = fs::read(&file).unwrap();
    let mut changed = sound.clone();
    *changed.last_mut().unwrap() ^= 1;
    fs::write(&file, &changed).unwrap();
    let mut runtime = open();
    assert!(matches!(
        fixture.find(&runtime, project, &pin),
        LocalImage::Damaged
    ));
    // Fetched again from a registry on another port, so by another name and
    // with the same layer: the damaged copy is replaced, not used again.
    let (again, fetched) = native_registry::pinned(root, project);
    fixture.start(&mut runtime, 6, fetched);
    let [file] = fixture.unpacked().try_into().unwrap();
    assert_eq!(fs::read(&file).unwrap(), sound);
    assert!(matches!(
        fixture.find(&runtime, project, &pin),
        LocalImage::Absent
    ));
    fixture.end(&mut runtime, 6);
    fs::write(root.join(PIN), serde_json::to_vec(&again).unwrap()).unwrap();
    println!("{CASE} passed");
}

/// The engine and its image store came back since [`run`], as after a reboot.
pub(crate) fn after_reboot(
    root: &Path,
    project: RegistryProject,
    request: &dyn Fn(u64) -> Request,
    open: impl Fn() -> Runtime,
    floors: &AuthorityFloors,
) {
    let fixture = Fixture {
        root,
        project,
        request,
        floors,
    };
    let pin: ResolvedImage = serde_json::from_slice(&fs::read(root.join(PIN)).unwrap()).unwrap();
    let mut runtime = open();
    let image = fixture.ready(&runtime, &pin);
    fixture.start(&mut runtime, 7, image);
    fixture.end(&mut runtime, 7);

    // Nothing used it for six days, twice, with a start in between.
    const DAY: Duration = Duration::from_hours(24);
    for permit in [8, 9] {
        assert_eq!(fixture.unused(&runtime).sweep(DAY).unwrap(), 0);
        assert_eq!(fixture.unused(&runtime).sweep(6 * DAY).unwrap(), 0);
        let image = fixture.ready(&runtime, &pin);
        fixture.start(&mut runtime, permit, image);
        assert_eq!(fixture.unused(&runtime).sweep(8 * DAY).unwrap(), 0);
        fixture.end(&mut runtime, permit);
    }
    assert_eq!(
        runtime.retire_empty_namespace().unwrap(),
        Some(Err(ClearRefusal::ImagesKept(1)))
    );

    // A new image does not fit, so the unused one goes, layers and all.
    let filler = fixture.fill();
    let (_, fetched) = native_registry::pinned(root, project);
    let preparer = runtime.image_preparer(fixture.request(1, 1).execution);
    let preparer = preparer.unwrap();
    let images = [fetched];
    let Err(Error::ImageRoom(bytes)) = preparer.prepare(&images) else {
        panic!("an image was unpacked onto a full disk");
    };
    let unused = fixture.unused(&runtime);
    let stopped = BTreeSet::from([ProjectImage {
        project_id: project.project.into(),
        digest: serde_json::to_value(&pin).unwrap()["root"]["digest"]
            .as_str()
            .unwrap()
            .into(),
    }]);
    assert_eq!(unused.fetched().unwrap(), stopped);
    assert_eq!(unused.make_room(u64::MAX, &stopped).unwrap(), 0);
    fixture.ready(&runtime, &pin);
    assert_eq!(unused.make_room(bytes, &stopped).unwrap(), 1);
    assert_eq!(fixture.unpacked(), Vec::<PathBuf>::new());
    assert_eq!(ctr(root, &["content", "list", "--quiet"]), "");
    assert!(matches!(
        fixture.find(&runtime, project, &pin),
        LocalImage::Absent
    ));
    fs::remove_file(filler).unwrap();
    preparer.prepare(&images).unwrap();
    assert_eq!(unused.make_room(bytes, &stopped).unwrap(), 0);

    // It goes by itself after a week, and the namespace goes with it.
    assert_eq!(unused.sweep(8 * DAY).unwrap(), 0);
    drop(images);
    assert_eq!(unused.sweep(8 * DAY).unwrap(), 0);
    assert_eq!(unused.sweep(8 * DAY).unwrap(), 1);
    assert_eq!(runtime.retire_empty_namespace().unwrap(), Some(Ok(0)));
    assert_eq!(runtime.namespace_claim().unwrap(), NamespaceClaim::Absent);
    println!("{REBOOT_CASE} passed");
}
