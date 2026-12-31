//! Starts from the image a machine already has, against a registry that
//! counts what it is asked and an engine that keeps its layers in a folder.
use super::*;
use crate::Error;
use crate::registry::local::{Checks, Importer, Layer, Registered, Store, find, import};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

mod unused;

const NAME: &str = "io.containerd.image.name";

struct Unpacked {
    parent: String,
    files: Option<String>,
    directory: PathBuf,
}

/// An image with what it needs from the engine.
struct Named {
    labels: BTreeMap<String, String>,
    documents: Vec<String>,
    top: String,
}

#[derive(Default)]
struct Kept {
    images: BTreeMap<String, Named>,
    layers: BTreeMap<String, Unpacked>,
    blobs: BTreeMap<String, Vec<u8>>,
    /// Each running container's image and top layer.
    running: Vec<(String, String)>,
    /// An import that was cut off holds on to everything.
    leased: bool,
    unpacked: usize,
    looked_up: usize,
}

struct Engine {
    folder: TempDir,
    kept: Mutex<Kept>,
}

impl Engine {
    fn new() -> Self {
        Self {
            folder: stage(),
            kept: Mutex::default(),
        }
    }

    fn kept<T>(&self, change: impl FnOnce(&mut Kept) -> T) -> T {
        change(&mut self.kept.lock().unwrap())
    }

    /// The directory of an image's layer, counted from the lowest.
    fn layer(&self, image: &PulledImage, index: usize) -> PathBuf {
        self.kept(|kept| kept.layers[&image.layers[index]].directory.clone())
    }

    fn collect(kept: &mut Kept) {
        if kept.leased {
            return;
        }
        let mut blobs = BTreeSet::new();
        let mut waiting: Vec<_> = kept.running.iter().map(|(_, top)| top.clone()).collect();
        for image in kept.images.values() {
            blobs.extend(image.documents.clone());
            waiting.push(image.top.clone());
        }
        let mut layers = BTreeSet::new();
        while let Some(layer) = waiting.pop() {
            if let Some(unpacked) = kept.layers.get(&layer) {
                waiting.push(unpacked.parent.clone());
                layers.insert(layer);
            }
        }
        kept.layers.retain(|layer, _| layers.contains(layer));
        kept.blobs.retain(|digest, _| blobs.contains(digest));
    }
}

impl Store for Engine {
    fn namespace(&self) -> &'static str {
        "org-fixture"
    }

    async fn labels(&self, image: &str) -> Result<Option<BTreeMap<String, String>>, Error> {
        Ok(self.kept(|kept| kept.images.get(image).map(|image| image.labels.clone())))
    }

    async fn images(&self) -> Result<Vec<Registered>, Error> {
        Ok(self.kept(|kept| {
            let registered = |(name, image): (&String, &Named)| Registered {
                name: name.clone(),
                labels: image.labels.clone(),
                used: kept.running.iter().any(|(image, _)| image == name),
            };
            kept.images.iter().map(registered).collect()
        }))
    }

    async fn layers(&self) -> Result<BTreeMap<String, Layer>, Error> {
        Ok(self.kept(|kept| {
            let layer = |(name, layer): (&String, &Unpacked)| {
                let layer = Layer {
                    parent: layer.parent.clone(),
                    files: layer.files.clone(),
                    used: kept.running.iter().any(|(_, top)| top == name),
                };
                (name.clone(), layer)
            };
            kept.layers.iter().map(layer).collect()
        }))
    }

    async fn directories(&self, top: &str) -> Result<Vec<PathBuf>, Error> {
        tokio::task::yield_now().await;
        self.kept(|kept| {
            kept.looked_up += 1;
            let mut directories = Vec::new();
            let mut next = top.to_owned();
            while !next.is_empty() {
                let layer = kept.layers.get(&next).ok_or(Error::EngineUnavailable)?;
                directories.insert(0, layer.directory.clone());
                next.clone_from(&layer.parent);
            }
            Ok(directories)
        })
    }

    async fn blob(&self, digest: &str) -> Result<Option<Vec<u8>>, Error> {
        Ok(self.kept(|kept| kept.blobs.get(digest).cloned()))
    }

    /// Like the engine, keeps every document and layer it already has.
    async fn unpack(&self, archive: &Archive) -> Result<(), Error> {
        let mut file = archive.file.try_clone().unwrap();
        file.rewind().unwrap();
        let mut entries = BTreeMap::new();
        for entry in tar::Archive::new(file).entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().display().to_string();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            entries.insert(name.replace("blobs/sha256/", "sha256:"), bytes);
        }
        let json = |name: &str| serde_json::from_slice::<Value>(&entries[name]).unwrap();
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        let target = &json("index.json")["manifests"][0];
        let (name, manifest) = (text(&target["annotations"][NAME]), text(&target["digest"]));
        let config = text(&json(&manifest)["config"]["digest"]);
        let layers = json(&manifest)["layers"].as_array().unwrap().clone();
        let diffs = json(&config)["rootfs"]["diff_ids"]
            .as_array()
            .unwrap()
            .clone();
        self.kept(|kept| {
            kept.unpacked += 1;
            let mut top = String::new();
            for (layer, diff) in layers.iter().zip(&diffs) {
                let chain = if top.is_empty() {
                    text(diff)
                } else {
                    digest(format!("{top} {}", text(diff)).as_bytes())
                };
                if !kept.layers.contains_key(&chain) {
                    let directory = self.folder.path().join(Uuid::new_v4().to_string());
                    let contents = &entries[&text(&layer["digest"])];
                    tar::Archive::new(&**contents).unpack(&directory).unwrap();
                    let (parent, files) = (top.clone(), None);
                    let layer = Unpacked {
                        parent,
                        files,
                        directory,
                    };
                    kept.layers.insert(chain.clone(), layer);
                }
                top = chain;
            }
            for document in [&manifest, &config] {
                let bytes = entries[document].clone();
                kept.blobs.entry(document.clone()).or_insert(bytes);
            }
            let image = Named {
                labels: BTreeMap::new(),
                documents: vec![manifest.clone(), config.clone()],
                top,
            };
            kept.images.insert(name, image);
        });
        Ok(())
    }

    async fn label_image(&self, image: &str, key: &str, value: &str) -> Result<(), Error> {
        self.kept(|kept| {
            let labels = &mut kept.images.get_mut(image).unwrap().labels;
            if value.is_empty() {
                labels.remove(key);
            } else {
                labels.insert(key.into(), value.into());
            }
        });
        Ok(())
    }

    async fn label_layer(&self, layer: &str, files: &str) -> Result<(), Error> {
        self.kept(|kept| kept.layers.get_mut(layer).unwrap().files = Some(files.into()));
        Ok(())
    }

    async fn release(&self) -> Result<(), Error> {
        self.kept(|kept| {
            kept.leased = false;
            Self::collect(kept);
        });
        Ok(())
    }

    async fn remove(&self, image: &str) -> Result<(), Error> {
        self.kept(|kept| {
            kept.images.remove(image);
            Self::collect(kept);
        });
        Ok(())
    }
}

/// An image for this machine behind an index, with a layer for each file.
fn publish(routes: &mut Routes, tag: &str, files: &[(&str, &str)]) {
    let mut layers = Vec::new();
    let mut diffs = Vec::new();
    for (path, contents) in files {
        let mut layer = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o644);
        header.set_size(contents.len() as u64);
        layer
            .append_data(&mut header, path, contents.as_bytes())
            .unwrap();
        let layer = layer.into_inner().unwrap();
        layers.push(descriptor(LAYER, &layer));
        diffs.push(digest(&layer));
        routes.insert(blob_path(&digest(&layer)), (OCTETS, layer));
    }
    let architecture = Platform::native().unwrap().arch();
    let config = serde_json::to_vec(&json!({
        "os":"linux","architecture":architecture,"config":{"Entrypoint":["/app"]},
        "rootfs":{"type":"layers","diff_ids":diffs},
    }))
    .unwrap();
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion":2,"mediaType":MANIFEST,"config":descriptor(CONFIG,&config),"layers":layers,
    }))
    .unwrap();
    let mut native = descriptor(MANIFEST, &manifest);
    native["platform"] = json!({"os":"linux","architecture":architecture});
    let index = serde_json::to_vec(&json!({
        "schemaVersion":2,"mediaType":document::OCI_INDEX,"manifests":[native],
    }))
    .unwrap();
    routes.insert(blob_path(&digest(&config)), (OCTETS, config));
    routes.insert(manifest_path(&digest(&manifest)), (MANIFEST, manifest));
    routes.insert(
        manifest_path(&digest(&index)),
        (document::OCI_INDEX, index.clone()),
    );
    routes.insert(manifest_path(tag), (document::OCI_INDEX, index));
}

/// A machine's engine, the registry it uses and what that was asked.
struct Machine {
    engine: Engine,
    checks: Checks,
    registry: Option<fixture::Registry>,
    asked: Arc<AtomicUsize>,
    staging: TempDir,
}

impl Machine {
    fn new(routes: Routes) -> Self {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let registry = fixture::Registry::spawn(move |mut stream| {
            if let Some(request) = fixture::request(&mut stream) {
                count.fetch_add(1, Ordering::SeqCst);
                lookup(&routes, &request.path, &mut stream);
            }
        });
        Self {
            engine: Engine::new(),
            checks: Checks::default(),
            registry: Some(registry),
            asked,
            staging: stage(),
        }
    }

    /// What control does once, when somebody names a tag.
    async fn pin(&self, tag: &str) -> ResolvedImage {
        let address = self.registry.as_ref().unwrap().address;
        let reference = RegistryReference::parse(&format!("{address}/acme/app:{tag}")).unwrap();
        let client = client(1, &self.staging, PullLimits::default());
        let pin = client.resolve(&reference).await.unwrap();
        self.asked.store(0, Ordering::SeqCst);
        pin
    }

    /// Starts one copy for a project, as the executor does.
    async fn start(&self, project: u128, pin: &ResolvedImage) -> Result<PulledImage, PullError> {
        let image = match self.find(project, pin).await {
            LocalImage::Ready(image) => *image,
            LocalImage::Absent | LocalImage::Damaged => {
                let client = client(project, &self.staging, PullLimits::default());
                client.pull(pin).await?
            }
        };
        // Create imports once more, under the lock of the runtime.
        for importer in [Importer::Preparer, Importer::Create] {
            self.import(&image, importer).await.unwrap();
        }
        Ok(image)
    }

    async fn import(&self, image: &PulledImage, importer: Importer) -> Result<(), Error> {
        import(&self.engine, &self.checks, image, importer).await
    }

    /// Creates a container while another image is being unpacked. It holds the
    /// lock of the runtime, so it does not wait for that.
    async fn create_beside_another_import(&self, image: &PulledImage) -> Result<(), Error> {
        let _other = self.checks.imports.lock().await;
        let created = self.import(image, Importer::Create);
        let created = tokio::time::timeout(Duration::from_secs(2), created).await;
        created.expect("create waited for another image")
    }

    async fn find(&self, project: u128, pin: &ResolvedImage) -> LocalImage {
        let found = find(&self.engine, &self.checks, scope(project), pin).await;
        found.unwrap()
    }

    /// The number of requests since the last time.
    fn asked(&self) -> usize {
        self.asked.swap(0, Ordering::SeqCst)
    }

    /// The machine or its executor starts again.
    fn restart(&mut self) {
        self.checks = Checks::default();
        self.engine.kept(|kept| kept.running.clear());
    }
}

fn app() -> Routes {
    let mut routes = Routes::new();
    publish(&mut routes, "v1", &[("lib", "base"), ("app", "one")]);
    publish(&mut routes, "v2", &[("lib", "base"), ("app", "two")]);
    publish(&mut routes, "other", &[("tool", "alone")]);
    routes
}

#[test]
fn a_restart_of_four_copies_asks_the_registry_nothing() {
    run(async {
        let mut machine = Machine::new(app());
        let pin = machine.pin("v1").await;
        let first = machine.start(1, &pin).await.unwrap();
        // The index, the manifest, the configuration and two layers. Before
        // images were reused, every start of every copy asked for these.
        assert_eq!(machine.asked(), 5);
        for _ in 0..3 {
            machine.start(1, &pin).await.unwrap();
        }
        assert_eq!(machine.asked(), 0);

        machine.restart();
        machine.registry = None;
        let read = machine
            .engine
            .kept(|kept| std::mem::take(&mut kept.looked_up));
        assert_eq!(read, 1, "only sealing the new layers asks where they are");
        let copies = tokio::join!(
            machine.start(1, &pin),
            machine.start(1, &pin),
            machine.start(1, &pin),
            machine.start(1, &pin),
        );
        for copy in [copies.0, copies.1, copies.2, copies.3] {
            let copy = copy.unwrap();
            assert_eq!(copy.image_digest(), first.image_digest());
            assert_eq!(copy.process(), first.process());
            assert_eq!(copy.process().unwrap().entrypoint, ["/app"]);
            assert_eq!(copy.project(), scope(1));
        }
        machine.engine.kept(|kept| {
            assert_eq!(kept.looked_up, 1, "four copies read the files once");
            assert_eq!(kept.unpacked, 1);
        });
    });
}

#[test]
fn an_image_is_reused_only_for_the_project_and_source_that_fetched_it() {
    run(async {
        let machine = Machine::new(app());
        let pin = machine.pin("v1").await;
        machine.start(1, &pin).await.unwrap();
        assert_ne!(machine.asked(), 0);

        // Another project proves its own access, and unpacks nothing again.
        assert!(matches!(machine.find(2, &pin).await, LocalImage::Absent));
        machine.start(2, &pin).await.unwrap();
        assert_eq!(machine.asked(), 5);
        for project in [1, 2] {
            machine.start(project, &pin).await.unwrap();
        }
        assert_eq!(machine.asked(), 0);

        // The same image, named by its manifest instead of through the index.
        let direct = ResolvedImage {
            root: pin.manifest.clone(),
            ..pin.clone()
        };
        assert!(matches!(machine.find(1, &direct).await, LocalImage::Absent));
        machine.start(1, &direct).await.unwrap();
        assert_ne!(machine.asked(), 0);
        assert_eq!(machine.engine.kept(|kept| kept.unpacked), 1);

        // Another version is another digest.
        let next = machine.pin("v2").await;
        assert!(matches!(machine.find(1, &next).await, LocalImage::Absent));
        machine.start(1, &next).await.unwrap();
        assert_eq!(machine.asked(), 5);
        machine.start(1, &pin).await.unwrap();
        assert_eq!(machine.asked(), 0);
    });
}

#[test]
fn a_damaged_image_is_fetched_and_unpacked_again() {
    type Damage = fn(&Engine, &PulledImage);
    let cases: [(&str, Damage); 11] = [
        ("changed file", |engine, image| {
            fs::write(engine.layer(image, 1).join("app"), "0ne").unwrap();
        }),
        ("shorter file in the lowest layer", |engine, image| {
            fs::write(engine.layer(image, 0).join("lib"), "bas").unwrap();
        }),
        ("changed mode", |engine, image| {
            let mode = fs::Permissions::from_mode(0o666);
            fs::set_permissions(engine.layer(image, 1).join("app"), mode).unwrap();
        }),
        ("lost file", |engine, image| {
            fs::remove_file(engine.layer(image, 1).join("app")).unwrap();
        }),
        ("added file", |engine, image| {
            fs::write(engine.layer(image, 1).join("more"), "").unwrap();
        }),
        ("file turned into a link", |engine, image| {
            let file = engine.layer(image, 1).join("app");
            fs::remove_file(&file).unwrap();
            symlink("lib", file).unwrap();
        }),
        ("lost layer directory", |engine, image| {
            fs::remove_dir_all(engine.layer(image, 0)).unwrap();
        }),
        ("lost layer", |engine, image| {
            engine.kept(|kept| kept.layers.remove(&image.layers[1]));
        }),
        ("layer without its digest", |engine, image| {
            engine.kept(|kept| kept.layers.get_mut(&image.layers[1]).unwrap().files = None);
        }),
        ("changed manifest", |engine, image| {
            engine.kept(|kept| kept.blobs.get_mut(image.image.digest()).unwrap()[9] ^= 1);
        }),
        ("lost configuration", |engine, image| {
            let manifest = image.image.digest().to_owned();
            engine.kept(|kept| kept.blobs.retain(|digest, _| *digest == manifest));
        }),
    ];
    for (name, damage) in cases {
        run(async {
            let mut machine = Machine::new(app());
            let pin = machine.pin("v1").await;
            let image = machine.start(1, &pin).await.unwrap();
            machine.asked();
            machine.restart();
            damage(&machine.engine, &image);

            let found = machine.find(1, &pin).await;
            assert!(matches!(found, LocalImage::Damaged), "{name}");
            let image = machine.start(1, &pin).await.unwrap();
            assert_eq!(machine.asked(), 5, "{name}");
            for (index, file, contents) in [(0, "lib", "base"), (1, "app", "one")] {
                let file = machine.engine.layer(&image, index).join(file);
                assert_eq!(fs::read_to_string(file).unwrap(), contents, "{name}");
            }
            // The repaired image is as good as a new one.
            machine.restart();
            machine.registry = None;
            machine.start(1, &pin).await.expect(name);
        });
    }
}

#[test]
fn an_image_that_was_cut_off_while_unpacking_is_fetched_again() {
    run(async {
        let mut machine = Machine::new(app());
        let pin = machine.pin("v1").await;
        let fetched = client(1, &machine.staging, PullLimits::default());
        let fetched = fetched.pull(&pin).await.unwrap();
        // The power went after unpacking and before anything was noted down.
        machine
            .engine
            .unpack(fetched.archive.as_ref().unwrap())
            .await
            .unwrap();
        machine.engine.kept(|kept| kept.leased = true);
        machine.asked();
        assert!(matches!(machine.find(1, &pin).await, LocalImage::Absent));
        machine.start(1, &pin).await.unwrap();
        assert_eq!(machine.asked(), 5);
        assert_eq!(machine.engine.kept(|kept| kept.unpacked), 2);
        machine.restart();
        machine.registry = None;
        machine.start(1, &pin).await.unwrap();
    });
}

#[test]
fn repairing_a_shared_layer_leaves_other_images_and_running_containers_alone() {
    run(async {
        let mut machine = Machine::new(app());
        let (one, two) = (machine.pin("v1").await, machine.pin("v2").await);
        let other = machine.pin("other").await;
        for pin in [&one, &two, &other] {
            machine.start(1, pin).await.unwrap();
        }
        let image = machine.start(1, &one).await.unwrap();
        machine.restart();
        fs::write(machine.engine.layer(&image, 0).join("lib"), "bad").unwrap();

        // A container of v2 runs from the damaged layer, so it stays, and v1
        // does not start from it either.
        let name = two.image_digest().unwrap().as_str().to_owned();
        machine.engine.kept(|kept| {
            let top = kept.images[&name].top.clone();
            kept.running.push((name.clone(), top));
        });
        let fetched = client(1, &machine.staging, PullLimits::default());
        let fetched = fetched.pull(&one).await.unwrap();
        let unpacked = machine.engine.kept(|kept| kept.unpacked);
        let refused = machine.import(&fetched, Importer::Preparer).await;
        assert!(matches!(refused, Err(Error::EngineUnavailable)));
        let refused = machine.create_beside_another_import(&fetched).await;
        assert!(matches!(refused, Err(Error::EngineUnavailable)));
        assert_eq!(machine.engine.kept(|kept| kept.unpacked), unpacked);
        machine
            .engine
            .kept(|kept| assert!(kept.images.contains_key(&name)));
        assert!(machine.engine.layer(&image, 0).join("lib").exists());

        // Once it has stopped, the layer is replaced with both images on it.
        machine.engine.kept(|kept| kept.running.clear());
        let image = machine.start(1, &one).await.unwrap();
        let file = machine.engine.layer(&image, 0).join("lib");
        assert_eq!(fs::read_to_string(file).unwrap(), "base");
        machine.asked();
        assert!(matches!(machine.find(1, &two).await, LocalImage::Absent));
        machine.start(1, &two).await.unwrap();
        assert_eq!(machine.asked(), 5);
        // The third image has nothing to do with it.
        machine.start(1, &other).await.unwrap();
        assert_eq!(machine.asked(), 0);
    });
}

#[test]
fn a_layer_from_before_its_digest_was_kept_runs_while_it_is_in_use() {
    run(async {
        let mut machine = Machine::new(app());
        let (one, two) = (machine.pin("v1").await, machine.pin("v2").await);
        let image = machine.start(1, &one).await.unwrap();
        let name = image.image.as_str().to_owned();
        // A container of the version before this one still runs.
        machine.restart();
        machine.engine.kept(|kept| {
            let layers = kept.layers.values_mut();
            layers.for_each(|layer| layer.files = None);
            kept.images.get_mut(&name).unwrap().labels.clear();
            let top = kept.images[&name].top.clone();
            kept.running.push((name.clone(), top));
        });
        let unpacked = || machine.engine.kept(|kept| kept.unpacked);
        // Both the preparer and create import. Of the same image nothing is
        // unpacked again, and of another one on the same layer only once.
        for (pin, times) in [(&one, 0), (&two, 1)] {
            let before = unpacked();
            let fetched = client(1, &machine.staging, PullLimits::default());
            let fetched = fetched.pull(pin).await.unwrap();
            let prepared = machine.import(&fetched, Importer::Preparer).await;
            prepared.unwrap();
            let created = machine.create_beside_another_import(&fetched).await;
            created.unwrap();
            assert_eq!(unpacked() - before, times);
            // Nothing says what its files should be, so it is not reused.
            assert!(matches!(machine.find(1, pin).await, LocalImage::Absent));
        }
        assert!(Path::new(&machine.engine.layer(&image, 1)).exists());

        // That container may also stop between the preparer and create.
        let before = unpacked();
        let fetched = client(1, &machine.staging, PullLimits::default());
        let fetched = fetched.pull(&one).await.unwrap();
        let prepared = machine.import(&fetched, Importer::Preparer).await;
        prepared.unwrap();
        machine.engine.kept(|kept| kept.running.clear());
        let created = machine.create_beside_another_import(&fetched).await;
        created.unwrap();
        assert_eq!(unpacked(), before);

        // The next start replaces the image, and the one after it reuses it.
        machine.start(1, &one).await.unwrap();
        machine.asked();
        machine.start(1, &one).await.unwrap();
        assert_eq!(machine.asked(), 0);
    });
}
