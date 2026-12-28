//! Decides which unused images make place for a new one.

use super::Stored;
use crate::{Error, ImageId, Limits, ProjectUsage};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;
use uuid::Uuid;

pub(super) type Row = (SystemTime, ImageId, Stored);

/// What a new image needs. A download needs only room on the disk.
#[derive(Clone, Copy)]
pub(super) struct Need {
    pub(super) scope: Uuid,
    /// The image itself, once its digest is known. It never makes place.
    pub(super) image: Option<ImageId>,
    pub(super) size: u64,
    pub(super) disk: u64,
}

/// The room that may still be used, after `keep_free`.
pub(super) fn available(folder: &Path, keep_free: u64) -> std::io::Result<u64> {
    let mount = rustix::fs::statvfs(folder)?;
    Ok(mount
        .f_bavail
        .saturating_mul(mount.f_frsize)
        .saturating_sub(keep_free))
}

/// How far bytes and entries are over a limit.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct Over(u64, usize);

impl Over {
    fn free(&mut self, bytes: u64) {
        self.0 = self.0.saturating_sub(bytes);
        self.1 = self.1.saturating_sub(1);
    }
}

/// Picks the longest unused images from `rows`, which start with those. When
/// a project is over its own limit, only its own images help. Picks nothing
/// when even all of them would not make enough room.
pub(super) fn choose<'a>(
    need: Need,
    limits: &Limits,
    usage: &BTreeMap<Uuid, ProjectUsage>,
    available: u64,
    rows: &'a [Row],
) -> Result<Vec<&'a Stored>, Error> {
    let entry = usize::from(need.size != 0);
    let mine = usage.get(&need.scope).cloned().unwrap_or_default();
    let (bytes, entries) = usage.values().fold((0_u64, 0), |(bytes, entries), used| {
        (bytes.saturating_add(used.bytes), entries + used.entries)
    });
    let over = |bytes: u64, entries: usize, most: u64, count: usize| {
        if entry == 0 {
            return Over::default();
        }
        Over(
            bytes.saturating_add(need.size).saturating_sub(most),
            (entries + entry).saturating_sub(count),
        )
    };
    let own = limits.per_project;
    let mut project = over(mine.bytes, mine.entries, own.total_bytes, own.entries);
    let mut node = over(bytes, entries, limits.total_bytes, limits.entries);
    let mut disk = need.disk.saturating_sub(available);

    let mut chosen = Vec::new();
    let unused = |(_, id, row): &&Row| row.users.is_empty() && Some(*id) != need.image;
    let (local, others): (Vec<_>, Vec<_>) = rows
        .iter()
        .filter(unused)
        .partition(|(_, id, _)| id.project == need.scope);
    let mut left = Vec::new();
    for row in local {
        if project == Over::default() {
            left.push(row);
            continue;
        }
        project.free(row.2.size);
        node.free(row.2.size);
        disk = disk.saturating_sub(row.2.used);
        chosen.push(&row.2);
    }
    left.extend(others);
    left.sort_by_key(|(used, ..)| *used);
    for (_, _, row) in left {
        if node == Over::default() && disk == 0 {
            break;
        }
        node.free(row.size);
        disk = disk.saturating_sub(row.used);
        chosen.push(row);
    }
    if project != Over::default() || node != Over::default() {
        return Err(Error::Quota);
    }
    if disk != 0 {
        return Err(Error::DiskFull);
    }
    Ok(chosen)
}
