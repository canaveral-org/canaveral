//! Image resolution for the control placement loop: the project-scoped
//! import catalogue that resolves a service's images, and the bounded pool
//! of lookups the loop runs in the background. The loop reaches a resolver
//! only through its image port, a function from a project and a service
//! specification to an optional lookup (see `step_with_resolver`).

use crate::{local, local_cli::Failure, private_file};
use canaveral_container::registry::{
    PullError, PullLimits, RegistryClient, RegistryCredentials, RegistryLogin, RegistryProject,
    RegistryReference,
};
use canaveral_domain::*;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    task::{AbortHandle, Id, JoinSet},
    time::Instant,
};
use uuid::Uuid;

pub(super) const MAX_IMAGE_LOOKUPS: usize = 4;
pub(super) const IMAGE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
pub(super) const IMAGE_RETRY_INITIAL: Duration = Duration::from_secs(4);
pub(super) const IMAGE_RETRY_CAP: Duration = Duration::from_secs(60);
pub(super) const SETTLED_RETRY_INITIAL: Duration = Duration::from_secs(5 * 60);
pub(super) const SETTLED_RETRY_CAP: Duration = Duration::from_secs(60 * 60);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Import {
    project: ProjectScope,
    image_id: Uuid,
    reference: String,
}

struct Anonymous(RegistryProject);

impl RegistryCredentials for Anonymous {
    fn bearer_login(
        &self,
        project: RegistryProject,
        _: &str,
        _: &str,
        _: &url::Url,
    ) -> Result<Option<RegistryLogin>, PullError> {
        if project != self.0 {
            return Err(PullError::Authentication);
        }
        Ok(None)
    }
}

pub(crate) type ImageLookup = Result<ServiceImages, Unresolved>;

/// Why a service's images have no pins.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Unresolved {
    /// Worded for the person who wrote the service.
    pub(crate) message: Option<String>,
    /// Asking again soon gives the same answer. Every question counts
    /// against what a public registry lets this address read.
    pub(crate) settled: bool,
}

impl Unresolved {
    fn settled(message: String) -> Self {
        Self {
            message: Some(bounded(message)),
            settled: true,
        }
    }
}

/// The stored condition takes this many bytes. An image can name directories
/// of any length.
fn bounded(mut message: String) -> String {
    const LIMIT: usize = 512;
    const CUT: &str = "...";
    if message.len() > LIMIT {
        message.truncate(message.floor_char_boundary(LIMIT - CUT.len()));
        message.push_str(CUT);
    }
    message
}

type Imports = BTreeMap<(ProjectScope, Uuid), RegistryReference>;

/// Resolves the images a service names. An image ID also needs a binding in
/// the import file, which only the control node's operator can write.
#[derive(Clone)]
pub(crate) struct ImageResolver {
    pub(super) imports: Arc<Imports>,
    staging: PathBuf,
    #[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
    pub(crate) fixture_ca: Option<Vec<u8>>,
}

fn read_imports(path: &Path) -> Result<Imports, Failure> {
    let mut bytes = Vec::new();
    const LIMIT: u64 = 512 * 1024;
    let file = private_file::open_private(path, false)
        .map_err(|_| local("could not open private registry import catalogue"))?;
    if file.metadata().map_or(true, |metadata| {
        metadata.uid() != rustix::process::geteuid().as_raw()
    }) {
        return Err(local(
            "registry import catalogue must belong to the daemon user",
        ));
    }
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| local("could not read registry import catalogue"))?;
    if bytes.len() as u64 > LIMIT {
        return Err(local("registry import catalogue exceeds its limit"));
    }
    let rows: Vec<Import> =
        serde_json::from_slice(&bytes).map_err(|_| local("invalid registry import catalogue"))?;
    let mut imports = BTreeMap::new();
    for row in rows {
        if !row.reference.contains("@sha256:")
            || row.project.organisation_id.is_nil()
            || row.project.project_id.is_nil()
        {
            return Err(local(
                "registry import requires a project and digest-pinned reference",
            ));
        }
        let reference = RegistryReference::parse(&row.reference)
            .map_err(|_| local("invalid registry import reference"))?;
        if row.image_id.is_nil()
            || imports
                .insert((row.project, row.image_id), reference)
                .is_some()
        {
            return Err(local("invalid or duplicate registry import binding"));
        }
    }
    Ok(imports)
}

impl ImageResolver {
    pub(crate) fn open(imports: Option<&Path>, state: &Path) -> Result<Self, Failure> {
        let imports = imports.map(read_imports).transpose()?.unwrap_or_default();
        let staging = state.join("registry-resolution");
        private_file::private_state_dir(&staging)
            .map_err(|_| local("could not open private registry resolution directory"))?;
        Ok(Self {
            imports: Arc::new(imports),
            staging,
            #[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
            fixture_ca: None,
        })
    }

    fn client(&self, scope: RegistryProject) -> Result<RegistryClient, PullError> {
        let anonymous = std::sync::Arc::new(Anonymous(scope));
        #[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
        if let Some(ca) = &self.fixture_ca {
            return RegistryClient::native_fixture(
                scope,
                anonymous,
                self.staging.clone(),
                PullLimits::default(),
                Some(ca),
            );
        }
        RegistryClient::new(
            scope,
            anonymous,
            self.staging.clone(),
            PullLimits::default(),
        )
    }

    /// The reference to resolve. It always names a digest.
    pub(super) fn reference(
        &self,
        project: ProjectScope,
        image: &ServiceImage,
    ) -> Result<RegistryReference, String> {
        match image {
            ServiceImage::Registry(named) => RegistryReference::parse(&format!(
                "{}/{}@{}",
                named.endpoint(),
                named.repository,
                named.digest
            ))
            .map_err(|_| format!("{image} is not a valid image name.")),
            ServiceImage::Imported(imported) => self
                .imports
                .get(&(project, imported.id))
                .cloned()
                .ok_or_else(|| {
                    format!("This project has no {image}. Name the image by registry, repository and digest instead.")
                }),
        }
    }

    pub(super) async fn resolve(&self, project: ProjectScope, spec: &ServiceSpec) -> ImageLookup {
        let Some(scope) = scope(project) else {
            return Err(Unresolved::default());
        };
        let client = self.client(scope).map_err(|error| {
            tracing::warn!(%error, "the image resolver could not start");
            Unresolved::default()
        })?;
        let mut pinned = BTreeMap::new();
        for container in &spec.containers {
            let image = &container.image;
            if pinned.contains_key(&image.key()) {
                continue;
            }
            let reference = self
                .reference(project, image)
                .map_err(Unresolved::settled)?;
            let (resolved, config) = client
                .resolve_for_architecture(&reference, &spec.architecture)
                .await
                .map_err(|error| Unresolved {
                    message: Some(resolution_failure(image, &spec.architecture, &error)),
                    settled: !matches!(
                        error,
                        PullError::Transport
                            | PullError::Status
                            | PullError::Timeout
                            | PullError::Busy
                    ),
                })?;
            // A host would refuse these when it launches them, where nobody
            // sees the reason. Each member can use the same image its own way.
            for member in &spec.containers {
                if member.image.key() != image.key() {
                    continue;
                }
                if let Some(problem) = config.launch_problem(member) {
                    return Err(Unresolved::settled(format!(
                        "{image} can't start here. {}",
                        problem.detail()
                    )));
                }
            }
            pinned.insert(image.key(), RegistryImageDescriptor::from(&resolved));
        }
        Ok(pinned)
    }
}

impl canaverald::ImageRegistry for ImageResolver {
    fn inspect<'a>(
        &'a self,
        project: ProjectScope,
        image: &'a ImageName,
    ) -> canaverald::ImageInspection<'a> {
        Box::pin(async move {
            let scope = scope(project).ok_or(PullError::Reference)?;
            let reference = RegistryReference::parse(&image.reference())?;
            self.client(scope)?.inspect(&reference).await
        })
    }
}

fn scope(project: ProjectScope) -> Option<RegistryProject> {
    Some(RegistryProject {
        organisation: project.organisation_id.try_into().ok()?,
        project: project.project_id.try_into().ok()?,
    })
}

/// What went wrong with one image, and what helps where something does.
pub(super) fn resolution_failure(
    image: &ServiceImage,
    architecture: &str,
    error: &PullError,
) -> String {
    match error {
        PullError::NotFound => format!("{image} does not exist. Check its name and digest."),
        PullError::Authentication => format!(
            "The registry refused {image} without a login. Either it does not exist or it is private. Only public images work."
        ),
        PullError::Platform => format!("{image} has no version for {architecture}."),
        PullError::RateLimited => {
            format!(
                "The registry is limiting downloads of {image}. Canaveral tries again within the hour."
            )
        }
        PullError::Transport | PullError::Status | PullError::Timeout | PullError::Busy => {
            format!("The registry of {image} could not be reached. Canaveral tries again shortly.")
        }
        PullError::Redirect | PullError::Reference => {
            format!("The registry of {image} is at an address that is not allowed.")
        }
        PullError::LayerCount
        | PullError::LayerSize
        | PullError::TotalSize
        | PullError::ManifestSize
        | PullError::ConfigSize => format!("{image} is larger than Canaveral runs."),
        PullError::DigestMismatch | PullError::SizeMismatch => {
            format!("The registry sent something other than {image}, so it was refused.")
        }
        PullError::MediaType | PullError::InvalidDocument | PullError::UnpackBudget(_) => {
            format!("{image} is not in a format that Canaveral runs.")
        }
        PullError::Limits | PullError::Staging => {
            format!("The control node could not check {image}. Its log says why.")
        }
    }
}

pub(super) async fn bounded_image_lookup(lookup: impl Future<Output = ImageLookup>) -> ImageLookup {
    tokio::time::timeout(IMAGE_LOOKUP_TIMEOUT, lookup)
        .await
        .unwrap_or_else(|_| {
            Err(Unresolved {
                message: Some(
                    "The image registry did not answer in time. Canaveral tries again shortly."
                        .into(),
                ),
                settled: false,
            })
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ImageWork {
    pub(super) object: Object,
    pub(super) generation: Version,
    // A scale-only edit preserves the generation but still resets retry pacing.
    pub(super) replicas: u16,
}

pub(super) struct ImageRetry {
    work: ImageWork,
    pub(super) delay: Duration,
    ready_at: Instant,
    seen: bool,
}

#[derive(Default)]
pub(super) struct ImageResolutions {
    pub(super) tasks: JoinSet<ImageLookup>,
    active: HashMap<Id, (ImageWork, AbortHandle)>,
    pub(super) retries: BTreeMap<Object, ImageRetry>,
}

impl ImageResolutions {
    pub(super) fn eligible(&mut self, work: ImageWork) -> bool {
        let ready = self.retries.get_mut(&work.object).is_none_or(|retry| {
            retry.seen = true;
            retry.work != work || Instant::now() >= retry.ready_at
        });
        if self
            .retries
            .get(&work.object)
            .is_some_and(|retry| retry.work != work)
        {
            self.retries.remove(&work.object);
        }
        let mut already_active = false;
        for (running, handle) in self.active.values() {
            if running.object == work.object {
                already_active = true;
                if *running != work {
                    handle.abort();
                }
            }
        }
        ready && !already_active && self.tasks.len() < MAX_IMAGE_LOOKUPS
    }

    pub(super) fn spawn(
        &mut self,
        work: ImageWork,
        lookup: impl Future<Output = ImageLookup> + Send + 'static,
    ) {
        let handle = self.tasks.spawn(lookup);
        self.active.insert(handle.id(), (work, handle));
    }

    pub(super) fn finish(&mut self) -> Option<(ImageWork, ImageLookup)> {
        while let Some(joined) = self.tasks.try_join_next_with_id() {
            let (id, images) = match joined {
                Ok((id, images)) => (id, images),
                Err(error) if error.is_cancelled() => {
                    self.active.remove(&error.id());
                    continue;
                }
                Err(error) => {
                    tracing::warn!(task = %error.id(), "service image resolution task failed");
                    (error.id(), Err(Unresolved::default()))
                }
            };
            let (work, _) = self.active.remove(&id).expect("tracked image lookup");
            return Some((work, images));
        }
        None
    }

    pub(super) fn forget(&mut self, object: Object) {
        self.pinned(object, Version::MAX);
    }

    /// The images of this generation are known. A copy that stays on earlier
    /// settings says nothing about the lookup for the new ones.
    pub(super) fn pinned(&mut self, object: Object, generation: Version) {
        let done = |work: &ImageWork| work.object == object && work.generation <= generation;
        self.retries.retain(|_, retry| !done(&retry.work));
        for (work, handle) in self.active.values() {
            if done(work) {
                handle.abort();
            }
        }
    }

    pub(super) fn failed(&mut self, work: ImageWork, settled: bool) {
        let (initial, cap) = if settled {
            (SETTLED_RETRY_INITIAL, SETTLED_RETRY_CAP)
        } else {
            (IMAGE_RETRY_INITIAL, IMAGE_RETRY_CAP)
        };
        let delay = self
            .retries
            .get(&work.object)
            .filter(|retry| retry.work == work)
            .map_or(initial, |retry| (2 * retry.delay).clamp(initial, cap));
        self.retries.insert(
            work.object,
            ImageRetry {
                work,
                delay,
                ready_at: Instant::now() + delay,
                seen: true,
            },
        );
    }

    pub(super) fn end_scan(&mut self) {
        // Deleted services no longer appear in scans. Retain only retry
        // state seen on this pass or created by a completion during it.
        self.retries
            .retain(|_, retry| std::mem::take(&mut retry.seen));
    }
}
