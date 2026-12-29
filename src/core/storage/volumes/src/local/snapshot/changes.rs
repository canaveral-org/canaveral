//! Keep a copy up to date with a volume that a service writes to, without
//! reading all of the volume again.
use super::{
    clear, digest, frozen, read_chunk, written, Digest, Freeze, Result, SnapshotError, To, CHUNK,
};
use std::{fs::File, io, ops::Range, os::unix::fs::FileExt, time::Duration};

/// A volume is followed in parts of this size.
const PART: u64 = 64 << 10;
const PARTS: usize = (CHUNK / PART) as usize;
/// So little can wait for the pause: half a second on a slow SD card.
const SHORT: u64 = if cfg!(test) { 2 * PART } else { 32 << 20 };
/// A service that writes faster than the disk copies would go on forever.
const ROUNDS: usize = 8;

/// Follows what is written to the disk of a mounted filesystem.
pub trait Writes {
    /// Start. It is called while writes are held back.
    fn begin(&self) -> io::Result<()>;
    /// Name bytes that were written, each after they reached the disk: a copy
    /// made earlier may miss them. A write may be named late.
    fn read(&mut self, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()>;
    /// Name the rest, while writes are held back again. It must be an error
    /// when a write was never named.
    fn finish(self: Box<Self>, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()>;
}

/// The parts of a volume that the copy has to read again.
pub(super) struct Changes {
    /// None when only reading the whole volume can tell.
    writes: Option<Box<dyn Writes>>,
    parts: Vec<bool>,
}

impl Changes {
    /// Also returns how long writes had to wait for the start.
    pub(super) fn follow(
        freeze: &dyn Freeze,
        limit: Duration,
        length: u64,
    ) -> Result<(Self, Duration)> {
        let mut changes = Self {
            writes: freeze.follow().ok(),
            parts: vec![false; length.div_ceil(PART) as usize],
        };
        let Some(writes) = &changes.writes else {
            return Ok((changes, Duration::ZERO));
        };
        freeze.flush()?;
        let (begun, pause) = frozen(freeze, limit, |_| Ok(writes.begin()))?;
        if begun?.is_err() {
            changes.writes = None;
        }
        Ok((changes, pause))
    }

    /// Learn what was written until now.
    pub(super) fn read(&mut self) {
        let Self { writes, parts } = self;
        if let Some(following) = writes {
            if following.read(&mut |range| mark(parts, range)).is_err() {
                *writes = None;
            }
        }
    }

    /// Copy what changed while the service goes on, until little is left.
    pub(super) fn catch_up(
        &mut self,
        from: &File,
        to: &To<'_>,
        digests: &mut [Digest],
        going: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let mut last = u64::MAX;
        for _ in 0..ROUNDS {
            self.read();
            let left = PART * self.parts.iter().filter(|changed| **changed).count() as u64;
            if self.writes.is_none() || left <= SHORT || left >= last {
                break;
            }
            last = left;
            let parts = self.take();
            copy_parts(from, to, &parts, || {
                self.read();
                going()
            })?;
            rehash(to.file, &parts, digests, || {
                self.read();
                going()
            })?;
        }
        Ok(())
    }

    fn take(&mut self) -> Vec<bool> {
        let none = vec![false; self.parts.len()];
        std::mem::replace(&mut self.parts, none)
    }

    /// Every part that changed since it was copied, or None when that is not
    /// certain. Writes must be held back.
    pub(super) fn finish(&mut self) -> Option<Vec<bool>> {
        let writes = self.writes.take()?;
        let parts = &mut self.parts;
        writes.finish(&mut |range| mark(parts, range)).ok()?;
        Some(self.take())
    }
}

fn mark(parts: &mut [bool], range: Range<u64>) {
    let part = |at: u64| {
        usize::try_from(at / PART)
            .unwrap_or(usize::MAX)
            .min(parts.len())
    };
    let changed = part(range.start)..part(range.end.saturating_add(PART - 1));
    if let Some(changed) = parts.get_mut(changed) {
        changed.fill(true);
    }
}

/// Copy the marked parts, whatever the copy has there. The digests of their
/// chunks are wrong until `rehash`.
pub(super) fn copy_parts(
    from: &File,
    to: &To<'_>,
    parts: &[bool],
    mut before: impl FnMut() -> Result<()>,
) -> Result<()> {
    let length = from.metadata()?.len();
    if length.div_ceil(PART) != parts.len() as u64 {
        return Err(SnapshotError::Changed);
    }
    let mut buffer = vec![0; CHUNK as usize];
    let mut next = 0;
    while let Some(skip) = parts[next..].iter().position(|changed| *changed) {
        before()?;
        let first = next + skip;
        let run = parts[first..].iter().take(PARTS);
        next = first + run.take_while(|changed| **changed).count();
        let start = first as u64 * PART;
        let end = length.min(next as u64 * PART);
        let bytes = &mut buffer[..(end - start) as usize];
        from.read_exact_at(bytes, start)?;
        (to.take)(written(bytes).map(|part| part.len() as u64).sum())?;
        let mut done = 0;
        for part in written(bytes) {
            empty(to.file, start, done..part.start)?;
            to.file
                .write_all_at(&bytes[part.clone()], start + part.start as u64)?;
            done = part.end;
        }
        empty(to.file, start, done..bytes.len())?;
    }
    Ok(())
}

/// The volume has only zeros here. Keep the copy sparse, and leave a hole that
/// is there already alone.
fn empty(to: &File, start: u64, gap: Range<usize>) -> Result<()> {
    if gap.is_empty() {
        return Ok(());
    }
    let mut old = vec![0; gap.len()];
    let start = start + gap.start as u64;
    to.read_exact_at(&mut old, start)?;
    if old.iter().any(|byte| *byte != 0) {
        clear(to, start, gap.len() as u64)?;
    }
    Ok(())
}

/// Bring the digests of the chunks with marked parts up to date with the copy.
pub(super) fn rehash(
    copy: &File,
    parts: &[bool],
    digests: &mut [Digest],
    mut going: impl FnMut() -> Result<()>,
) -> Result<()> {
    let length = copy.metadata()?.len();
    let mut buffer = vec![0; CHUNK as usize];
    for (index, (digest_of, parts)) in digests.iter_mut().zip(parts.chunks(PARTS)).enumerate() {
        if parts.contains(&true) {
            going()?;
            *digest_of = digest(read_chunk(copy, index as u64 * CHUNK, length, &mut buffer)?);
        }
    }
    Ok(())
}
