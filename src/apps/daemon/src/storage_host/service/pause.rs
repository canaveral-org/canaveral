//! Hold back a service's writes while a snapshot takes its last look.
//!
//! The kernel cannot kill a process that waits to write to a paused
//! filesystem. So whoever stops a service ends its pause first, and that
//! gives up the snapshot instead of the stop.
use crate::storage_host::local::MountedAt;
use canaveral_domain::PermanentWork;
use canaveral_volume::{
    linux::{self, DiskWrites},
    snapshot::{Freeze, Writes},
};
use std::{
    fs::File,
    io,
    os::fd::AsFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError, Weak,
    },
};

/// The one snapshot that is being made, and the services that must end.
#[derive(Default)]
pub(crate) struct Pauses {
    current: Weak<Pause>,
    ending: Vec<PermanentWork>,
}

impl Pauses {
    /// None for a service that ends. It has a few seconds for its last writes,
    /// which a snapshot that starts again must not hold back.
    pub(crate) fn start(
        &mut self,
        work: PermanentWork,
        mounted: MountedAt,
        stop: &Arc<AtomicBool>,
    ) -> Option<Arc<Pause>> {
        if self.ending.contains(&work) {
            return None;
        }
        let pause = Arc::new(Pause::new(work, mounted, Arc::clone(stop)));
        self.current = Arc::downgrade(&pause);
        Some(pause)
    }

    /// No new pause holds back the writes of `work`. The caller has to end the
    /// one that is there, which can take a moment.
    #[must_use]
    pub(crate) fn ending(&mut self, work: PermanentWork) -> Option<Arc<Pause>> {
        if !self.ending.contains(&work) {
            self.ending.push(work);
        }
        self.current.upgrade().filter(|pause| pause.work == work)
    }

    /// Forget the ended services that have no volume here any more.
    pub(crate) fn keep(&mut self, here: impl Fn(&PermanentWork) -> bool) {
        self.ending.retain(here);
    }
}

pub(crate) struct Pause {
    work: PermanentWork,
    mounted: MountedAt,
    stop: Arc<AtomicBool>,
    /// The mount while its writes wait.
    paused: Mutex<Option<File>>,
}

impl Pause {
    fn new(work: PermanentWork, mounted: MountedAt, stop: Arc<AtomicBool>) -> Self {
        Self {
            work,
            mounted,
            stop,
            paused: Mutex::default(),
        }
    }

    /// Let the writes continue and give up the snapshot. A pause that is
    /// starting is waited for, and ended.
    pub(crate) fn end(&self) {
        self.stop.store(true, Ordering::Release);
        if let Err(error) = self.resume() {
            tracing::error!(%error, "could not resume a volume before its service is stopped");
        }
    }

    /// True when it was paused.
    fn resume(&self) -> io::Result<bool> {
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(directory) = paused.as_ref() else {
            return Ok(false);
        };
        linux::thaw(directory.as_fd())?;
        *paused = None;
        Ok(true)
    }
}

impl Freeze for Pause {
    fn flush(&self) -> io::Result<()> {
        Ok(rustix::fs::syncfs(self.mounted.open()?)?)
    }

    fn freeze(&self) -> io::Result<()> {
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        if self.stop.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let directory = self.mounted.open()?;
        linux::freeze(directory.as_fd())?;
        *paused = Some(directory);
        Ok(())
    }

    fn thaw(&self) -> io::Result<()> {
        match self.resume()? {
            true => Ok(()),
            // `end` was first, so the copy can hold later writes.
            false => Err(io::ErrorKind::Interrupted.into()),
        }
    }

    fn follow(&self) -> io::Result<Box<dyn Writes>> {
        let writes = DiskWrites::new(self.mounted.open()?.as_fd()).inspect_err(|error| {
            tracing::info!(%error, "a snapshot cannot follow its volume, so the pause takes longer");
        })?;
        Ok(Box::new(writes))
    }
}

impl Drop for Pause {
    fn drop(&mut self) {
        let _ = self.resume();
    }
}
