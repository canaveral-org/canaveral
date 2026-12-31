//! What a volume's disk holds, as recorded beside its data.
//!
//! A filesystem is made with the ID of the copy it is made on. A copy that was
//! moved or restored carries the filesystem of another one. The engine's record
//! of its origin names that copy, also for later snapshots and moves.
use canaveral_volume::{CopyId, Error, snapshot};
use rustix::{
    fs::{self, XattrFlags},
    io::Errno,
};
use std::{fs::File, io};
use uuid::Uuid;

#[cfg(target_os = "linux")]
const ABSENT_XATTR: Errno = Errno::NODATA;
#[cfg(target_os = "macos")]
const ABSENT_XATTR: Errno = Errno::NOATTR;

const MARKER: &str = "user.canaveral.service-filesystem";
#[cfg(any(target_os = "linux", test))]
const FORMATTING: &[u8] = b"ext4-v1:formatting";
const FORMATTED: &[u8] = b"ext4-v1:ready";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::storage_host) enum Filesystem {
    Absent,
    /// It was never finished, or this version does not know it.
    Uncertain,
    /// Ready, with the ID it was made with.
    Ready(Uuid),
}

/// The filesystem on the disk of copy `id`.
pub(in crate::storage_host) fn filesystem(disk: &File, id: Uuid) -> io::Result<Filesystem> {
    let mut buffer = [0; 32];
    match fs::fgetxattr(disk, MARKER, &mut buffer[..]) {
        Ok(length) if &buffer[..length] == FORMATTED => {}
        Ok(_) => return Ok(Filesystem::Uncertain),
        Err(error) if error == ABSENT_XATTR => return Ok(Filesystem::Absent),
        Err(error) => return Err(error.into()),
    }
    match snapshot::origin(disk) {
        Ok(origin) => Ok(Filesystem::Ready(origin.map_or(id, Uuid::from))),
        Err(Error::Journal) => Ok(Filesystem::Uncertain),
        Err(error) => Err(failed(error)),
    }
}

fn failed(error: Error) -> io::Error {
    match error {
        Error::Io(error) => error,
        other => io::Error::other(other.to_string()),
    }
}

/// Record that a filesystem is about to be made on an unmarked disk.
#[cfg(any(target_os = "linux", test))]
pub(in crate::storage_host) fn formatting(disk: &File) -> io::Result<()> {
    fs::fsetxattr(disk, MARKER, FORMATTING, XattrFlags::CREATE)?;
    disk.sync_all()
}

/// Record that the filesystem is whole and on the disk.
#[cfg(any(target_os = "linux", test))]
pub(in crate::storage_host) fn formatted(disk: &File) -> io::Result<()> {
    disk.sync_all()?;
    fs::fsetxattr(disk, MARKER, FORMATTED, XattrFlags::REPLACE)?;
    disk.sync_all()
}

/// The label under which a copy of this disk travels: the filesystem's ID,
/// or nothing for a disk without one.
pub(in crate::storage_host) fn origin(disk: &File, id: Uuid) -> io::Result<Option<Uuid>> {
    match filesystem(disk, id)? {
        Filesystem::Absent => Ok(None),
        Filesystem::Ready(origin) => Ok(Some(origin)),
        Filesystem::Uncertain => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the volume's filesystem is not finished",
        )),
    }
}

/// Record what a complete, verified copy holds. The marker comes last, so a
/// crash before it leaves a disk that nothing mounts or formats.
pub(in crate::storage_host) fn adopt(disk: &File, origin: Option<Uuid>) -> io::Result<()> {
    let Some(origin) = origin else { return Ok(()) };
    snapshot::set_origin(disk, CopyId::try_from(origin).map_err(failed)?).map_err(failed)?;
    disk.sync_all()?;
    fs::fsetxattr(disk, MARKER, FORMATTED, XattrFlags::empty())?;
    disk.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_filesystem_keeps_the_id_it_was_made_with() {
        let (first, second, third) = (
            tempfile::tempfile().unwrap(),
            tempfile::tempfile().unwrap(),
            tempfile::tempfile().unwrap(),
        );
        let [a, b, c] = [1, 2, 3].map(Uuid::from_u128);
        assert_eq!(origin(&first, a).unwrap(), None);
        formatting(&first).unwrap();
        assert!(origin(&first, a).is_err());
        formatted(&first).unwrap();
        adopt(&second, origin(&first, a).unwrap()).unwrap();
        assert_eq!(filesystem(&second, b).unwrap(), Filesystem::Ready(a));
        // A second move carries the same filesystem on.
        adopt(&third, origin(&second, b).unwrap()).unwrap();
        assert_eq!(filesystem(&third, c).unwrap(), Filesystem::Ready(a));
        // An empty disk stays one that may be formatted.
        let empty = tempfile::tempfile().unwrap();
        adopt(&empty, None).unwrap();
        assert_eq!(filesystem(&empty, c).unwrap(), Filesystem::Absent);
    }

    #[test]
    fn an_interrupted_adoption_is_not_mistaken_for_a_filesystem() {
        let disk = tempfile::tempfile().unwrap();
        let origin = Uuid::from_u128(9);
        snapshot::set_origin(&disk, CopyId::try_from(origin).unwrap()).unwrap();
        assert_eq!(
            filesystem(&disk, Uuid::from_u128(1)).unwrap(),
            Filesystem::Absent
        );
        adopt(&disk, Some(origin)).unwrap();
        assert_eq!(
            filesystem(&disk, Uuid::from_u128(1)).unwrap(),
            Filesystem::Ready(origin)
        );
        let record = "user.canaveral.origin-v1";
        fs::fsetxattr(&disk, record, b"short", XattrFlags::REPLACE).unwrap();
        assert_eq!(
            filesystem(&disk, Uuid::from_u128(1)).unwrap(),
            Filesystem::Uncertain
        );
    }
}
