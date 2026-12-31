//! Starts a service from the image this machine already has.
//!
//! An image counts as ours only with a label written after this machine
//! fetched, checked and unpacked it for the same project. Its manifest and
//! configuration are checked against their digests at every start. Each
//! unpacked layer carries a digest of its files from right after unpacking,
//! and the files are read again once per run of this program: a layer that a
//! power cut, a bad disk or a person changed is fetched again.

use super::unused::UNUSED;
use super::{Archive, MARK, PulledImage, RegistryProject, ResolvedImage, document, valid_digest};
use super::{Document, ImageConfiguration, Platform, PullError};
use crate::{Error, ImageDigest};
use ring::digest::{Context, SHA256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use tokio::sync::MutexGuard;

/// What this machine has of a pinned image.
pub enum LocalImage {
    Ready(Box<PulledImage>),
    /// Never fetched here for this project, or removed since.
    Absent,
    /// Fetched here, but something of it is gone or changed.
    Damaged,
}

/// An unpacked layer the engine has.
pub(crate) struct Layer {
    pub(crate) parent: String,
    /// The digest of its files, from right after this machine unpacked it.
    pub(crate) files: Option<String>,
    /// A container's own files stand right on it.
    pub(crate) used: bool,
}

/// An image the engine has.
pub(crate) struct Registered {
    pub(crate) name: String,
    pub(crate) labels: BTreeMap<String, String>,
    /// A container on this machine names it.
    pub(crate) used: bool,
}

/// One organisation's images in the engine.
pub(crate) trait Store {
    fn namespace(&self) -> &str;
    /// The labels of an image, or an error when it is not this runtime's.
    async fn labels(&self, image: &str) -> Result<Option<BTreeMap<String, String>>, Error>;
    async fn images(&self) -> Result<Vec<Registered>, Error>;
    async fn layers(&self) -> Result<BTreeMap<String, Layer>, Error>;
    /// The directory of each layer up to `top`, lowest first.
    async fn directories(&self, top: &str) -> Result<Vec<PathBuf>, Error>;
    /// A stored document, `None` when it is gone or cannot be read.
    async fn blob(&self, digest: &str) -> Result<Option<Vec<u8>>, Error>;
    async fn unpack(&self, archive: &Archive) -> Result<(), Error>;
    /// Sets a label, or takes it away when `value` is empty.
    async fn label_image(&self, image: &str, key: &str, value: &str) -> Result<(), Error>;
    async fn label_layer(&self, layer: &str, files: &str) -> Result<(), Error>;
    /// Ends what an import that was cut off still holds on to.
    async fn release(&self) -> Result<(), Error>;
    /// Removes an image and everything only it needed.
    async fn remove(&self, image: &str) -> Result<(), Error>;
}

/// What this run of the program already checked.
#[derive(Default)]
pub(crate) struct Checks {
    /// The layers whose files were right, with the label they had.
    seen: Mutex<BTreeMap<(String, String), Option<String>>>,
    /// Reads the files of one image at a time, so that copies of the same
    /// image wait for one check instead of each making their own.
    reading: tokio::sync::Mutex<()>,
    /// Serializes imports. A preparer unpacking outside the runtime lock and
    /// a create importing under it never unpack at once.
    pub(super) imports: tokio::sync::Mutex<()>,
    holds: tokio::sync::Mutex<Holds>,
}

/// The images a copy is starting from, by namespace and name. Until its
/// container is there, nothing in the engine says that the image is in use.
#[derive(Default)]
pub(crate) struct Holds(BTreeMap<(String, String), Arc<()>>);

impl Holds {
    pub(crate) fn has<S: Store>(&self, store: &S, image: &str) -> bool {
        let hold = self.0.get(&(store.namespace().into(), image.into()));
        hold.is_some_and(|hold| Arc::strong_count(hold) > 1)
    }
}

/// Who asks for an image to be imported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Importer {
    /// Works outside the lock of the runtime, and has time to unpack.
    Preparer,
    /// Comes after a preparer and holds that lock.
    Create,
}

#[derive(Default)]
struct Condition {
    registered: bool,
    /// The project of the image already has its label.
    marked: bool,
    /// Nothing used the image until now.
    unused: bool,
    /// The manifest and configuration are there and unchanged.
    documents: bool,
    missing: bool,
    /// Layers of which nothing says what their files should be.
    unknown: Vec<String>,
    damaged: Vec<String>,
}

impl Condition {
    fn intact(&self) -> bool {
        self.complete() && self.unknown.is_empty()
    }

    /// Everything is there and nothing is known to be wrong with it.
    fn complete(&self) -> bool {
        self.registered && self.documents && !self.missing && self.damaged.is_empty()
    }

    /// A damaged layer stays while a running container needs it.
    async fn stuck<S: Store>(&self, store: &S) -> Result<bool, Error> {
        if self.damaged.is_empty() {
            return Ok(false);
        }
        let used = used(&store.layers().await?);
        Ok(self.damaged.iter().any(|layer| used.contains(layer)))
    }
}

/// Finds `pin` on this machine, as it was fetched for `project`. Changes
/// nothing: a damaged image is replaced once it has been fetched again.
pub(crate) async fn find<S: Store>(
    store: &S,
    checks: &Checks,
    project: RegistryProject,
    pin: &ResolvedImage,
) -> Result<LocalImage, Error> {
    let Ok(name) = pin.image_digest() else {
        return Ok(LocalImage::Absent);
    };
    let hold = checks.hold(store, name.as_str()).await;
    let labels = store.labels(name.as_str()).await?.unwrap_or_default();
    let Some(top) = labels.get(&pin.mark(project)) else {
        return Ok(LocalImage::Absent);
    };
    let Some((manifest, config)) = documents(store, &name).await? else {
        return Ok(LocalImage::Damaged);
    };
    let Ok(image) = PulledImage::stored(project, pin, &manifest, config) else {
        return Ok(LocalImage::Damaged);
    };
    if image.layers.last() == Some(top) && checks.condition(store, &image).await?.intact() {
        image.hold.get_or_init(|| hold);
        Ok(LocalImage::Ready(Box::new(image)))
    } else {
        Ok(LocalImage::Damaged)
    }
}

/// Makes sure the engine has `image` unpacked and unchanged, and notes that
/// its project fetched it. What is there but damaged is unpacked again.
pub(crate) async fn import<S: Store>(
    store: &S,
    checks: &Checks,
    image: &PulledImage,
    importer: Importer,
) -> Result<(), Error> {
    let name = image.image.as_str();
    if image.hold.get().is_none() {
        let hold = checks.hold(store, name).await;
        image.hold.get_or_init(|| hold);
    }
    let mut found = checks.condition(store, image).await?;
    if found.unused {
        store.label_image(name, UNUSED, "").await?;
    }
    let Some(archive) = &image.archive else {
        // It was intact when it was found. Without an archive there is
        // nothing to repair it with, so the next start fetches it.
        return found.intact().then_some(()).ok_or(Error::NoEffect);
    };
    // The preparer replaced every layer without a digest that it could. Nobody
    // looks after the containers while create holds the lock of the runtime, so
    // it neither waits for another image nor unpacks this one for the rest.
    if importer == Importer::Create && !found.intact() {
        if found.complete() {
            return Ok(());
        }
        if found.stuck(store).await? {
            return Err(Error::EngineUnavailable);
        }
    }
    let _import;
    if !found.intact() {
        _import = checks.imports.lock().await;
        found = checks.condition(store, image).await?;
    }
    if !found.intact() {
        store.release().await?;
        if found.stuck(store).await? {
            return Err(Error::EngineUnavailable);
        }
        // A layer from before this machine kept digests stays as well. It runs
        // as it did then, but the next start fetches the image again.
        let used = used(&store.layers().await?);
        let old = found.unknown.iter().any(|layer| used.contains(layer));
        found.unknown.retain(|layer| !used.contains(layer));
        if !found.intact() {
            clear(store, image, &found).await?;
            let kept = store.layers().await?;
            store.unpack(archive).await?;
            checks.seal(store, &image.layers, &kept).await;
            found = checks.condition(store, image).await?;
            if !found.complete() {
                return Err(Error::EngineUnavailable);
            }
        }
        if old || !found.unknown.is_empty() {
            return Ok(());
        }
    }
    if found.marked {
        return Ok(());
    }
    let top = image.layers.last().ok_or(Error::NoEffect)?;
    store.label_image(name, &image.mark, top).await
}

/// The layers that the files of a container stand on.
fn used(layers: &BTreeMap<String, Layer>) -> BTreeSet<String> {
    let mut used = BTreeSet::new();
    for (name, _) in layers.iter().filter(|(_, layer)| layer.used) {
        let mut next = Some(name);
        while let Some(name) = next.filter(|name| layers.contains_key(*name)) {
            next = used.insert(name.clone()).then(|| &layers[name].parent);
        }
    }
    used
}

/// Removes what is wrong with `image`. The engine keeps a layer and a
/// document it already has, so unpacking alone would not repair either.
async fn clear<S: Store>(store: &S, image: &PulledImage, found: &Condition) -> Result<(), Error> {
    let wrong: Vec<_> = found.unknown.iter().chain(&found.damaged).collect();
    let stale = found.registered && !found.documents;
    if wrong.is_empty() && !stale {
        return Ok(());
    }
    let layers = store.layers().await?;
    let shares = |top: &String| {
        let below = |layer: &&String| layers.get(*layer).map(|layer| &layer.parent);
        std::iter::successors(Some(top), below).any(|layer| wrong.contains(&layer))
    };
    for other in store.images().await? {
        // Containers keep their layers without the image, so replacing the
        // documents of an image that is in use disturbs none of them.
        if other.name == image.image.as_str() && stale
            || !other.used
                && !wrong.is_empty()
                && top_layer(&other.labels).as_ref().is_none_or(shares)
        {
            store.remove(&other.name).await?;
        }
    }
    Ok(())
}

/// The manifest and configuration the engine has for an image, if both still
/// match their digests.
async fn documents<S: Store>(
    store: &S,
    image: &ImageDigest,
) -> Result<Option<(Vec<u8>, Vec<u8>)>, Error> {
    let checked = async |digest: &str| {
        let blob = store.blob(digest).await?;
        Ok::<_, Error>(blob.filter(|bytes| document::check_digest(bytes, digest).is_ok()))
    };
    let Some(manifest) = checked(image.digest()).await? else {
        return Ok(None);
    };
    let config = serde_json::from_slice::<serde_json::Value>(&manifest)
        .ok()
        .and_then(|manifest| Some(manifest["config"]["digest"].as_str()?.to_owned()))
        .filter(|digest| valid_digest(digest));
    let Some(config) = config else {
        return Ok(None);
    };
    Ok(checked(&config).await?.map(|config| (manifest, config)))
}

impl PulledImage {
    /// The image of `pin` from documents this machine kept.
    fn stored(
        project: RegistryProject,
        pin: &ResolvedImage,
        manifest: &[u8],
        config_bytes: Vec<u8>,
    ) -> Result<Self, PullError> {
        let platform = Platform::native()?;
        if platform != pin.platform {
            return Err(PullError::Platform);
        }
        let sized = |bytes: &[u8], blob: &document::Blob| {
            if bytes.len() as u64 != blob.size {
                return Err(PullError::SizeMismatch);
            }
            document::check_digest(bytes, &blob.digest)
        };
        sized(manifest, &pin.manifest)?;
        let manifest = Document::parse(&pin.manifest, manifest)?.manifest()?;
        sized(&config_bytes, &manifest.config)?;
        let config = ImageConfiguration::parse(&config_bytes, platform, manifest.layers.len())?;
        Ok(Self {
            project,
            image: pin.image_digest()?,
            process: document::image_process(&config_bytes),
            config_bytes,
            mark: pin.mark(project),
            layers: config.chains(),
            archive: None,
            hold: OnceLock::new(),
        })
    }
}

impl Checks {
    /// Keeps an image here until what this returns is gone.
    async fn hold<S: Store>(&self, store: &S, image: &str) -> Arc<()> {
        let mut holds = self.holds.lock().await;
        holds.0.retain(|_, hold| Arc::strong_count(hold) > 1);
        let image = (store.namespace().to_owned(), image.to_owned());
        holds.0.entry(image).or_default().clone()
    }

    pub(crate) async fn holds(&self) -> MutexGuard<'_, Holds> {
        self.holds.lock().await
    }

    /// Lets nothing unpack until what this returns is gone.
    pub(crate) async fn importing(&self) -> MutexGuard<'_, ()> {
        self.imports.lock().await
    }

    /// An image that nothing uses now. No copy can start from it until the
    /// second value is gone.
    pub(crate) async fn unused<S: Store>(
        &self,
        store: &S,
        name: &str,
    ) -> Result<Option<(Registered, MutexGuard<'_, Holds>)>, Error> {
        let holds = self.holds.lock().await;
        // In this order: a hold ends only once the container is there.
        if holds.has(store, name) {
            return Ok(None);
        }
        let mut images = store.images().await?.into_iter();
        let image = images.find(|image| image.name == name && !image.used);
        Ok(image.map(|image| (image, holds)))
    }

    async fn condition<S: Store>(
        &self,
        store: &S,
        image: &PulledImage,
    ) -> Result<Condition, Error> {
        let labels = store.labels(image.image.as_str()).await?;
        let registered = labels.is_some();
        let labels = labels.unwrap_or_default();
        let mut found = Condition {
            registered,
            marked: labels.get(&image.mark) == image.layers.last(),
            unused: labels.contains_key(UNUSED),
            documents: documents(store, &image.image).await?.is_some(),
            ..Condition::default()
        };
        let present = store.layers().await?;
        let mut unread = Vec::new();
        for (index, layer) in image.layers.iter().enumerate() {
            match present.get(layer).map(|layer| &layer.files) {
                None => found.missing = true,
                Some(files) if self.seen(store, layer, files.as_ref()) => {}
                Some(None) => found.unknown.push(layer.clone()),
                Some(files) => unread.push((index, files)),
            }
        }
        if unread.is_empty() {
            return Ok(found);
        }
        let _reading = self.reading.lock().await;
        unread.retain(|(index, files)| !self.seen(store, &image.layers[*index], files.as_ref()));
        let Some((highest, _)) = unread.last() else {
            return Ok(found);
        };
        let directories = store.directories(&image.layers[*highest]).await?;
        let complete = directories.len() == highest + 1;
        for (index, files) in unread {
            let layer = &image.layers[index];
            if complete && tree(&directories[index]).ok().as_ref() == files.as_ref() {
                self.remember(store, layer, files.clone());
            } else {
                found.damaged.push(layer.clone());
            }
        }
        Ok(found)
    }

    /// Notes the files of the layers that were just unpacked. A layer this
    /// cannot label still runs, and is unknown to the next run of the program.
    async fn seal<S: Store>(&self, store: &S, layers: &[String], kept: &BTreeMap<String, Layer>) {
        let Some(top) = layers.last() else {
            return;
        };
        let directories = store.directories(top).await.unwrap_or_default();
        let complete = directories.len() == layers.len();
        for (index, layer) in layers.iter().enumerate() {
            if kept.contains_key(layer) {
                continue;
            }
            let mut files = complete.then(|| tree(&directories[index]).ok()).flatten();
            if let Some(digest) = &files {
                if store.label_layer(layer, digest).await.is_err() {
                    files = None;
                }
            }
            self.remember(store, layer, files);
        }
    }

    fn seen<S: Store>(&self, store: &S, layer: &str, files: Option<&String>) -> bool {
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.get(&(store.namespace().to_owned(), layer.to_owned()))
            .is_some_and(|known| known.as_ref() == files)
    }

    fn remember<S: Store>(&self, store: &S, layer: &str, files: Option<String>) {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.insert((store.namespace().to_owned(), layer.to_owned()), files);
    }
}

/// The top layer an image's labels name, whichever project fetched it.
pub(crate) fn top_layer(labels: &BTreeMap<String, String>) -> Option<String> {
    let mut marks = labels.iter().filter(|(key, _)| key.starts_with(MARK));
    marks.next().map(|(_, top)| top.clone())
}

/// Attributes that change what a container sees of a file. The others, such
/// as a security label, can differ without any damage.
const ATTRIBUTES: [&str; 2] = ["security.capability", "trusted.overlay.opaque"];

/// A digest over everything below `root`: names, kinds, modes, owners, links
/// and contents. Times are left out, because nothing runs differently by them.
fn tree(root: &Path) -> io::Result<String> {
    fn field(hash: &mut Context, bytes: &[u8]) {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    let mut hash = Context::new(&SHA256);
    let mut buffer = vec![0; 256 * 1024];
    let mut waiting = vec![PathBuf::new()];
    while let Some(relative) = waiting.pop() {
        let path = root.join(&relative);
        let entry = fs::symlink_metadata(&path)?;
        field(&mut hash, relative.as_os_str().as_bytes());
        for number in [entry.mode(), entry.uid(), entry.gid()] {
            hash.update(&number.to_le_bytes());
        }
        hash.update(&entry.rdev().to_le_bytes());
        for name in ATTRIBUTES {
            let mut value = [0; 256];
            let length = rustix::fs::lgetxattr(&path, name, &mut value).unwrap_or(0);
            field(&mut hash, &value[..length]);
        }
        if entry.is_dir() {
            let mut names = fs::read_dir(&path)?
                .map(|entry| Ok(entry?.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            names.sort();
            hash.update(&(names.len() as u64).to_le_bytes());
            waiting.extend(names.iter().rev().map(|name| relative.join(name)));
        } else if entry.is_symlink() {
            field(&mut hash, fs::read_link(&path)?.as_os_str().as_bytes());
        } else if entry.is_file() {
            hash.update(&entry.size().to_le_bytes());
            let mut file = open(&path)?;
            loop {
                match file.read(&mut buffer)? {
                    0 => break,
                    count => hash.update(&buffer[..count]),
                }
            }
        }
    }
    let digest = hash.finish();
    let hex: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(format!("sha256:{hex}"))
}

fn open(path: &Path) -> io::Result<File> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
}
