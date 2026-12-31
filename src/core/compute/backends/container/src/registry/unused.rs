//! Keeps an image nothing uses for a week, so that a service somebody stopped
//! starts again without its registry. An image goes sooner when a new one
//! needs the room, and one that no service has any more goes first.

use super::MARK;
use super::local::{Checks, Registered, Store};
use crate::Error;
use canaveral_domain_container::ProjectImage;
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::time::Duration;

/// The label with the number of seconds nothing used an image. It counts the
/// time this program ran, because the clock of a machine can be years off
/// until it has reached the network.
pub(crate) const UNUSED: &str = "canaveral.unused";
/// How long an image stays that nothing uses.
const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

impl Registered {
    /// The projects that fetched it, each with the digest it pinned.
    fn fetched(&self) -> impl Iterator<Item = ProjectImage> + '_ {
        self.labels.keys().filter_map(|label| {
            let (project, root) = label.strip_prefix(MARK)?.split_once('.')?;
            Some(ProjectImage {
                project_id: project.parse().ok()?,
                digest: format!("sha256:{root}"),
            })
        })
    }

    fn unused(&self) -> Option<Duration> {
        let seconds = self.labels.get(UNUSED)?.parse().ok()?;
        Some(Duration::from_secs(seconds))
    }
}

/// The images nothing uses. `reserved` names those of replicas this runtime
/// still accounts for, whether or not the engine has a container for them.
async fn unused<S: Store>(
    store: &S,
    checks: &Checks,
    reserved: &BTreeSet<String>,
) -> Result<Vec<Registered>, Error> {
    let mut images = store.images().await?;
    let holds = checks.holds().await;
    images.retain(|image| {
        let name = &image.name;
        !image.used && !reserved.contains(name) && !holds.has(store, name)
    });
    Ok(images)
}

/// What the projects call the images nothing uses.
pub(crate) async fn fetched<S: Store>(
    store: &S,
    checks: &Checks,
    reserved: &BTreeSet<String>,
) -> Result<BTreeSet<ProjectImage>, Error> {
    let images = unused(store, checks, reserved).await?;
    Ok(images.iter().flat_map(Registered::fetched).collect())
}

/// Adds the time that `passed` since the last sweep to every image nothing
/// uses, and removes those that nothing used for a week. Returns how many
/// it removed.
pub(crate) async fn sweep<S: Store>(
    store: &S,
    checks: &Checks,
    reserved: &BTreeSet<String>,
    passed: Duration,
) -> Result<usize, Error> {
    let mut removed = 0;
    for image in unused(store, checks, reserved).await? {
        let Some((image, _holds)) = checks.unused(store, &image.name).await? else {
            continue;
        };
        let unused = image
            .unused()
            .map_or(Duration::ZERO, |unused| unused.saturating_add(passed));
        if unused >= KEEP {
            store.remove(&image.name).await?;
            removed += 1;
        } else {
            let seconds = unused.as_secs().to_string();
            store.label_image(&image.name, UNUSED, &seconds).await?;
        }
    }
    Ok(removed)
}

/// Removes images nothing uses until there is `enough` room, those unused for
/// longest first. The images `needed` names belong to a service that may start
/// here again, so they go only when all the others are gone. Returns how many
/// it removed.
pub(crate) async fn make_room<S: Store>(
    store: &S,
    checks: &Checks,
    reserved: &BTreeSet<String>,
    needed: &BTreeSet<ProjectImage>,
    enough: impl Fn() -> bool,
) -> Result<usize, Error> {
    let _import = checks.importing().await;
    // An import that was cut off holds on to layers no image has.
    store.release().await?;
    let mut images = unused(store, checks, reserved).await?;
    images.sort_by_cached_key(|image| {
        let needed = image.fetched().any(|image| needed.contains(&image));
        (needed, Reverse(image.unused()))
    });
    let mut removed = 0;
    for image in images {
        if enough() {
            break;
        }
        if let Some((image, _holds)) = checks.unused(store, &image.name).await? {
            store.remove(&image.name).await?;
            removed += 1;
        }
    }
    Ok(removed)
}
