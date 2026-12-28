//! The image lookup: what a name leads to, before a service uses it.
//!
//! The name comes from a person and the registry from the name, so both are
//! hostile. The registry client refuses private addresses and bounds every
//! answer. This side admits a caller first, then bounds how often and how
//! many at once, because every lookup also counts against what a public
//! registry lets this installation's address read.

use crate::api::*;
use canaveral_container::registry::{ImageSummary, PlatformSummary, PullError};
use serde::Serialize;
use std::{collections::BTreeMap, collections::BTreeSet, future::Future, pin::Pin};
use tokio::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(12);
const SLOTS: usize = 4;
const PROJECT_SLOTS: usize = 2;
/// Below [`SLOTS`], so one organisation's silent registries never hold up all
/// the others.
const ORGANISATION_SLOTS: usize = 3;
const WINDOW: Duration = Duration::from_secs(60);
const LOOKUPS_PER_WINDOW: usize = 60;
const PROJECT_LOOKUPS_PER_WINDOW: usize = 20;
const ORGANISATION_LOOKUPS_PER_WINDOW: usize = 40;
/// How long a registry that asked for fewer requests is left alone.
const REGISTRY_REST: Duration = Duration::from_secs(5 * 60);
const REMEMBERED: usize = 128;
/// A tag can move, a digest cannot.
const TAG_FRESH: Duration = Duration::from_secs(60);
const DIGEST_FRESH: Duration = Duration::from_secs(60 * 60);

pub type ImageInspection<'a> =
    Pin<Box<dyn Future<Output = Result<ImageSummary, PullError>> + Send + 'a>>;

/// The public registries, as this control node reaches them.
pub trait ImageRegistry: Send + Sync {
    fn inspect<'a>(&'a self, project: ProjectScope, image: &'a ImageName) -> ImageInspection<'a>;
}

pub(in crate::api) struct Lookups {
    registry: Option<Arc<dyn ImageRegistry>>,
    admitted: Mutex<Admitted>,
}

#[derive(Default)]
struct Admitted {
    running: Vec<ProjectScope>,
    /// Lookups that reached a registry in the last window, oldest first.
    recent: std::collections::VecDeque<(Instant, ProjectScope)>,
    known: BTreeMap<(ProjectScope, ImageName), (Instant, ImageSummary)>,
    /// Registries that limit this installation, and since when. A host still
    /// needs them to start a service, so lookups give way.
    resting: BTreeMap<String, Instant>,
}

impl Admitted {
    fn known(&mut self, now: Instant, key: &(ProjectScope, ImageName)) -> Option<ImageSummary> {
        self.known.retain(|(_, image), (at, _)| {
            let fresh = if image.digest.is_some() {
                DIGEST_FRESH
            } else {
                TAG_FRESH
            };
            now.duration_since(*at) < fresh
        });
        self.known.get(key).map(|(_, summary)| summary.clone())
    }

    fn admit(&mut self, now: Instant, project: ProjectScope, registry: &str) -> bool {
        self.resting
            .retain(|_, since| now.duration_since(*since) < REGISTRY_REST);
        if self.resting.contains_key(registry) {
            return false;
        }
        while self
            .recent
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= WINDOW)
        {
            self.recent.pop_front();
        }
        let within = |all: &[ProjectScope], total, organisation, own| {
            let same = |other: &&ProjectScope| other.organisation_id == project.organisation_id;
            all.len() < total
                && all.iter().filter(same).count() < organisation
                && all.iter().filter(|other| **other == project).count() < own
        };
        let recent: Vec<_> = self.recent.iter().map(|(_, project)| *project).collect();
        if !within(&self.running, SLOTS, ORGANISATION_SLOTS, PROJECT_SLOTS)
            || !within(
                &recent,
                LOOKUPS_PER_WINDOW,
                ORGANISATION_LOOKUPS_PER_WINDOW,
                PROJECT_LOOKUPS_PER_WINDOW,
            )
        {
            return false;
        }
        self.running.push(project);
        self.recent.push_back((now, project));
        true
    }

    fn remember(&mut self, now: Instant, key: (ProjectScope, ImageName), summary: ImageSummary) {
        if self.known.len() >= REMEMBERED {
            let oldest = self
                .known
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone());
            oldest.map(|key| self.known.remove(&key));
        }
        self.known.insert(key, (now, summary));
    }
}

struct Slot<'a>(&'a Lookups, ProjectScope);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut admitted = self.0.lock();
        if let Some(index) = admitted.running.iter().position(|other| *other == self.1) {
            admitted.running.swap_remove(index);
        }
    }
}

impl Lookups {
    pub(in crate::api) fn new(registry: Option<Arc<dyn ImageRegistry>>) -> Self {
        Self {
            registry,
            admitted: Mutex::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Admitted> {
        self.admitted.lock().expect("image lookup admission")
    }

    async fn inspect(
        &self,
        project: ProjectScope,
        image: ImageName,
    ) -> Result<ImageSummary, ErrorCode> {
        let registry = self
            .registry
            .as_ref()
            .ok_or(ErrorCode::ImageRegistryUnavailable)?;
        let key = (project, image);
        let slot = {
            let mut admitted = self.lock();
            let now = Instant::now();
            if let Some(summary) = admitted.known(now, &key) {
                return Ok(summary);
            }
            if !admitted.admit(now, project, &key.1.registry) {
                return Err(ErrorCode::RateLimited);
            }
            Slot(self, project)
        };
        let summary = tokio::time::timeout(TIMEOUT, registry.inspect(project, &key.1))
            .await
            .unwrap_or(Err(PullError::Timeout))
            .map_err(|error| {
                if error == PullError::RateLimited {
                    let registry = key.1.registry.clone();
                    self.lock().resting.insert(registry, Instant::now());
                }
                refusal(&error)
            })?;
        drop(slot);
        self.lock().remember(Instant::now(), key, summary.clone());
        Ok(summary)
    }
}

fn refusal(error: &PullError) -> ErrorCode {
    match error {
        PullError::Reference => ErrorCode::ImageNameInvalid,
        PullError::NotFound => ErrorCode::ImageNotFound,
        PullError::Authentication => ErrorCode::ImageAccessDenied,
        PullError::RateLimited => ErrorCode::RateLimited,
        PullError::Transport
        | PullError::Status
        | PullError::Redirect
        | PullError::Timeout
        | PullError::Busy
        | PullError::Limits
        | PullError::Staging => ErrorCode::ImageRegistryUnavailable,
        PullError::Platform
        | PullError::MediaType
        | PullError::ManifestSize
        | PullError::ConfigSize
        | PullError::LayerCount
        | PullError::LayerSize
        | PullError::TotalSize
        | PullError::SizeMismatch
        | PullError::DigestMismatch
        | PullError::InvalidDocument
        | PullError::UnpackBudget(_) => ErrorCode::ImageUnsupported,
    }
}

#[derive(Deserialize)]
struct Options {
    image: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Body {
    image: RegistryImageRef,
    platforms: Vec<Platform>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Platform {
    architecture: &'static str,
    available: bool,
    download_bytes: u64,
    command: Vec<String>,
    args: Vec<String>,
    ports: Vec<u16>,
    problems: Vec<Problem>,
}

#[derive(Serialize)]
struct Problem {
    code: &'static str,
    blocking: bool,
    detail: String,
}

impl Platform {
    fn new(platform: PlatformSummary, architectures: &BTreeSet<String>) -> Self {
        Self {
            architecture: platform.architecture,
            available: architectures.contains(platform.architecture),
            download_bytes: platform.download_bytes,
            command: platform.entrypoint,
            args: platform.cmd,
            ports: platform.ports,
            problems: platform
                .problems
                .iter()
                .map(|problem| Problem {
                    code: problem.code(),
                    blocking: problem.blocking(),
                    detail: problem.detail(),
                })
                .collect(),
        }
    }
}

pub(super) async fn get<S: Store>(
    state: &State<S>,
    actor: Actor,
    project: ProjectScope,
    query: Option<&str>,
) -> ApiResult<Response> {
    // Nothing about the name is looked at before the caller may create a
    // service here.
    let View::ServiceArchitectures(architectures) = state
        .read(actor, QueryKind::ServiceArchitectures { project })
        .await?
        .value
    else {
        return Err(ErrorCode::Internal.into());
    };
    let Options { image } = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let name = ImageName::parse(&image).ok_or(ErrorCode::ImageNameInvalid)?;
    let summary = state.image_lookups.inspect(project, name.clone()).await?;
    let body = Body {
        image: name.pinned(summary.digest),
        platforms: summary
            .platforms
            .into_iter()
            .map(|platform| Platform::new(platform, &architectures))
            .collect(),
    };
    Ok(Json(body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: u128) -> ProjectScope {
        ProjectScope {
            organisation_id: Uuid::from_u128(id / 10),
            project_id: Uuid::from_u128(id),
        }
    }

    fn summary() -> ImageSummary {
        ImageSummary {
            digest: format!("sha256:{}", "a".repeat(64)),
            platforms: Vec::new(),
        }
    }

    /// Counts what reaches the registry, and stalls on the tag `slow`.
    #[derive(Default)]
    struct Fake(std::sync::atomic::AtomicUsize);

    impl ImageRegistry for Fake {
        fn inspect<'a>(&'a self, _: ProjectScope, image: &'a ImageName) -> ImageInspection<'a> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::pin(async move {
                match image.tag.as_deref() {
                    Some("slow") => std::future::pending().await,
                    Some("missing") => Err(PullError::NotFound),
                    Some("limited") => Err(PullError::RateLimited),
                    _ => Ok(summary()),
                }
            })
        }
    }

    fn lookups() -> (Arc<Fake>, Arc<Lookups>) {
        let registry = Arc::new(Fake::default());
        let lookups = Lookups::new(Some(Arc::clone(&registry) as _));
        (registry, Arc::new(lookups))
    }

    fn image(text: &str) -> ImageName {
        ImageName::parse(text).unwrap()
    }

    fn sent(registry: &Fake) -> usize {
        registry.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[tokio::test(start_paused = true)]
    async fn a_known_answer_is_reused_while_it_is_fresh() {
        let (registry, lookups) = lookups();
        let digest = format!("app@sha256:{}", "a".repeat(64));
        for name in ["app:1", "app:1", &digest, &digest] {
            assert_eq!(
                lookups.inspect(project(20), image(name)).await,
                Ok(summary())
            );
        }
        assert_eq!(sent(&registry), 2);
        // Another project learns nothing from the timing of its own lookup.
        lookups.inspect(project(30), image("app:1")).await.unwrap();
        assert_eq!(sent(&registry), 3);
        tokio::time::advance(TAG_FRESH).await;
        lookups.inspect(project(20), image("app:1")).await.unwrap();
        lookups.inspect(project(20), image(&digest)).await.unwrap();
        assert_eq!(sent(&registry), 4);
        // A failure is asked again.
        for _ in 0..2 {
            assert_eq!(
                lookups.inspect(project(20), image("app:missing")).await,
                Err(ErrorCode::ImageNotFound)
            );
        }
        assert_eq!(sent(&registry), 6);
    }

    #[tokio::test(start_paused = true)]
    async fn lookups_are_limited_for_a_project_and_for_the_installation() {
        let (registry, lookups) = lookups();
        let mut admitted = 0;
        for (index, id) in [20, 30, 40, 50].into_iter().enumerate() {
            for n in 0..=PROJECT_LOOKUPS_PER_WINDOW {
                let result = lookups
                    .inspect(project(id), image(&format!("app:{n}")))
                    .await;
                match result {
                    Ok(_) => admitted += 1,
                    Err(code) => assert_eq!(code, ErrorCode::RateLimited),
                }
            }
            assert_eq!(
                admitted,
                LOOKUPS_PER_WINDOW.min((index + 1) * PROJECT_LOOKUPS_PER_WINDOW)
            );
        }
        assert_eq!(sent(&registry), LOOKUPS_PER_WINDOW);
        tokio::time::advance(WINDOW).await;
        lookups.inspect(project(50), image("app:0")).await.unwrap();
    }

    /// More projects do not give an organisation a larger share.
    #[tokio::test(start_paused = true)]
    async fn an_organisation_cannot_use_up_what_others_need() {
        let (registry, lookups) = lookups();
        for id in 20..24 {
            for n in 0..PROJECT_LOOKUPS_PER_WINDOW {
                let name = image(&format!("app:{n}"));
                let _ = lookups.inspect(project(id), name).await;
            }
        }
        assert_eq!(sent(&registry), ORGANISATION_LOOKUPS_PER_WINDOW);
        lookups.inspect(project(30), image("app:0")).await.unwrap();
        tokio::time::advance(WINDOW).await;
        let stalled = [20, 20, 21, 21, 22].map(|id| {
            let lookups = Arc::clone(&lookups);
            tokio::spawn(async move { lookups.inspect(project(id), image("app:slow")).await })
        });
        tokio::task::yield_now().await;
        lookups.inspect(project(30), image("app:1")).await.unwrap();
        let mut waited = 0;
        for lookup in stalled {
            waited +=
                usize::from(lookup.await.unwrap() == Err(ErrorCode::ImageRegistryUnavailable));
        }
        assert_eq!(waited, ORGANISATION_SLOTS);
    }

    #[tokio::test(start_paused = true)]
    async fn a_registry_that_limits_is_left_alone_for_a_while() {
        let (registry, lookups) = lookups();
        let limited = Err(ErrorCode::RateLimited);
        for (id, name) in [(20, "app:limited"), (20, "app:1"), (30, "other:1")] {
            assert_eq!(lookups.inspect(project(id), image(name)).await, limited);
        }
        assert_eq!(sent(&registry), 1);
        lookups
            .inspect(project(20), image("ghcr.io/acme/app:1"))
            .await
            .unwrap();
        tokio::time::advance(REGISTRY_REST).await;
        lookups.inspect(project(30), image("app:1")).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_registry_times_out_and_frees_its_slot() {
        let (_, lookups) = lookups();
        let slow = |id| {
            let lookups = Arc::clone(&lookups);
            tokio::spawn(async move { lookups.inspect(project(id), image("app:slow")).await })
        };
        let stalled = [slow(20), slow(20), slow(30), slow(40)];
        tokio::task::yield_now().await;
        for id in [20, 50] {
            assert_eq!(
                lookups.inspect(project(id), image("app:1")).await,
                Err(ErrorCode::RateLimited)
            );
        }
        for lookup in stalled {
            assert_eq!(
                lookup.await.unwrap(),
                Err(ErrorCode::ImageRegistryUnavailable)
            );
        }
        for id in [20, 50] {
            lookups.inspect(project(id), image("app:1")).await.unwrap();
        }
        // A caller that goes away frees its slot too.
        for _ in 0..=SLOTS {
            let gone = slow(60);
            tokio::task::yield_now().await;
            gone.abort();
            assert!(gone.await.unwrap_err().is_cancelled());
        }
        lookups.inspect(project(60), image("app:1")).await.unwrap();
    }
}
