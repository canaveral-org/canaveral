//! Room for the images on this machine. One that nothing uses stays for a
//! week, or until a copy needs its room.

use super::*;
use canaveral_domain::ProjectImage;

/// How often the images that nothing uses are counted.
const INTERVAL: Duration = Duration::from_hours(1);
/// Images went before their week was over, for one that did not fit.
const ROOM_MADE: &str = "host_executor_image_room_made";
/// A copy cannot start because its image does not fit on this machine.
const ROOM_SHORT: &str = "host_executor_image_room_short";

/// Removes images nothing used for a week. The runtime is free meanwhile.
pub(super) struct Sweep {
    job: Option<std::thread::JoinHandle<Option<()>>>,
    last: std::time::Instant,
}

impl Default for Sweep {
    fn default() -> Self {
        Self {
            job: None,
            last: std::time::Instant::now(),
        }
    }
}

impl Sweep {
    pub(super) fn idle(&self) -> bool {
        self.job.is_none()
    }

    pub(super) fn poll(&mut self, host: &Host, stopping: bool) -> Result<(), Failure> {
        if self.job.as_ref().is_some_and(|job| job.is_finished()) {
            let _ = self.job.take().expect("finished sweep").join();
        }
        let passed = self.last.elapsed();
        if stopping || !self.idle() || passed < INTERVAL {
            return Ok(());
        }
        let Some(containers) = host.containers.get() else {
            return Ok(());
        };
        // A start can hold the runtime for long, and everything else on this
        // loop goes on meanwhile.
        let unused = match containers.runtime.try_lock() {
            Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
            unused => unused.map_err(engine_unavailable)?,
        };
        self.last = std::time::Instant::now();
        let Some(unused) = unused.unused_images() else {
            return Ok(());
        };
        let sweep = move || match unused.sweep(passed) {
            Ok(0) => {}
            Ok(images) => tracing::info!(
                condition = "host_executor_unused_images_removed",
                images,
                "removed images that nothing used for a week"
            ),
            Err(error) => tracing::debug!(
                condition = "host_executor_image_sweep_failed",
                ?error,
                "unused images stay until the next sweep"
            ),
        };
        let job = threads::spawn("host-executor-images", sweep);
        self.job = Some(job.map_err(engine_unavailable)?);
        Ok(())
    }
}

impl Host {
    /// Unpacks `images` before create, and makes room for them if it has to.
    pub(super) fn prepare_images(
        &self,
        work: PermanentWork,
        execution: containers::Execution,
        images: &[registry::PulledImage],
    ) -> Result<(), Failure> {
        let (preparer, unused) = {
            let runtime = self
                .container_host()?
                .runtime
                .lock()
                .map_err(engine_unavailable)?;
            (runtime.image_preparer(execution), runtime.unused_images())
        };
        // The first replica of an organisation on this host has neither. It
        // unpacks inside create, on a machine without other images.
        let (Some(preparer), Some(unused)) = (preparer, unused) else {
            return Ok(());
        };
        let mut prepared = preparer.prepare(images);
        // Each image that does not fit asks once.
        for _ in images {
            let Err(containers::Error::ImageRoom(bytes)) = prepared else {
                break;
            };
            if !self.make_room(work, &unused, bytes) {
                break;
            }
            prepared = preparer.prepare(images);
        }
        match prepared {
            Ok(()) => Ok(()),
            Err(containers::Error::ImageRoom(bytes)) => {
                tracing::warn!(
                    condition = ROOM_SHORT,
                    permit = work.permit.id,
                    bytes,
                    "the image of this copy does not fit on this machine"
                );
                Err(local(ROOM_SHORT))
            }
            Err(error) => {
                tracing::debug!(
                    condition = "host_executor_image_unpack_in_create",
                    permit = work.permit.id,
                    ?error,
                    "images unpack inside create instead"
                );
                Ok(())
            }
        }
    }

    /// Removes unused images until `bytes` are free. The ones a service may
    /// start from again go last, and stay if control does not say which.
    /// Returns whether to try again: even with nothing removed, another copy
    /// may have made room, or an import that was cut off gave its room back.
    fn make_room(
        &self,
        work: PermanentWork,
        unused: &containers::UnusedImages,
        bytes: u64,
    ) -> bool {
        let removed = unused
            .fetched()
            .map_err(engine_unavailable)
            .and_then(|images| self.pinned_images(images))
            .and_then(|needed| unused.make_room(bytes, &needed).map_err(engine_unavailable));
        match removed {
            Ok(0) => true,
            Ok(images) => {
                tracing::info!(
                    condition = ROOM_MADE,
                    permit = work.permit.id,
                    images,
                    bytes,
                    "removed unused images to make room for a new one"
                );
                true
            }
            Err(error) => {
                tracing::warn!(
                    condition = ROOM_SHORT,
                    permit = work.permit.id,
                    %error,
                    "could not find out which unused images can go"
                );
                false
            }
        }
    }

    /// Those of `images` that a service still has, whether it runs or is
    /// stopped.
    fn pinned_images(
        &self,
        images: BTreeSet<ProjectImage>,
    ) -> Result<BTreeSet<ProjectImage>, Failure> {
        if images.is_empty() {
            return Ok(images);
        }
        let member = self.member()?;
        let (subject, key) = member.local_identity()?;
        if subject != self.queue.subject {
            return Err(local("host_executor_enrolment_changed"));
        }
        placement::pinned_of_all(images, |images| {
            let (probe, _unused) = mesh::probe_channel();
            let nonce = Uuid::new_v4();
            let request = placement::Request::PinnedImages { nonce, images };
            let reply = member::contact_placement(&member, &key, request, probe);
            match self.io.block_on(reply)? {
                placement::Reply::PinnedImages { pinned, .. } => Ok(pinned),
                _ => Err(crypto_error()),
            }
        })
    }
}
