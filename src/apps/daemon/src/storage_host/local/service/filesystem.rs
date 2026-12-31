use crate::storage_host::local::content::{self, Filesystem};
use rustix::{
    fs::{self, SeekFrom},
    io::Errno,
};
use std::{
    fs::File,
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Every service volume is mounted on its own directory of this name.
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
pub(super) const MOUNT_PREFIX: &str = "service-volume-";

/// Make sure that the disk of copy `uuid` holds a filesystem. Only a disk
/// that was never written gets a new one.
pub(super) fn prepare_ext4(
    disk: &File,
    uuid: Uuid,
    format: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match content::filesystem(disk, uuid)? {
        Filesystem::Ready(origin) => return check_ext4(disk, origin),
        Filesystem::Absent => {}
        Filesystem::Uncertain => {
            return Err(invalid(
                "service volume filesystem initialization is uncertain",
            ));
        }
    }
    // A missing marker on a previously written disk cannot authorize formatting.
    match fs::seek(disk, SeekFrom::Data(0)) {
        Err(Errno::NXIO) => {}
        Ok(_) => return Err(invalid("unmarked volume has data")),
        Err(error) => return Err(error.into()),
    }
    content::formatting(disk)?;
    format()?;
    check_ext4(disk, uuid)?;
    content::formatted(disk)
}

fn check_ext4(disk: &File, uuid: Uuid) -> io::Result<()> {
    // Primary superblock magic and UUID. The kernel checks the full filesystem.
    let mut superblock = [0; 0x78];
    disk.read_exact_at(&mut superblock, 1024)?;
    if superblock[0x38..0x3a] != [0x53, 0xef] || &superblock[0x68..0x78] != uuid.as_bytes() {
        return Err(invalid("service volume filesystem identity changed"));
    }
    // ext2 and ext3 share the magic and UUID fields. Require the ext4
    // extent feature selected at format time, also on an existing copy.
    // s_feature_incompat is little-endian at offset 0x60.
    const EXT4_FEATURE_INCOMPAT_EXTENTS: u8 = 0x40;
    if superblock[0x60] & EXT4_FEATURE_INCOMPAT_EXTENTS == 0 {
        return Err(invalid("service volume filesystem lacks ext4 extents"));
    }
    Ok(())
}

pub(super) fn private_mount(info: &str, id: u64) -> bool {
    info.lines()
        .filter_map(|line| line.split_once(" - "))
        .any(|(mount, _)| {
            let mut fields = mount.split_ascii_whitespace();
            fields.next().and_then(|value| value.parse().ok()) == Some(id)
                && !fields.skip(5).any(|field| {
                    field.starts_with("shared:")
                        || field.starts_with("master:")
                        || field.starts_with("propagate_from:")
                        || field == "unbindable"
                })
        })
}

/// The volume mounts right under mount `parent`: each mount's ID, its
/// directory name and its device numbers.
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
pub(super) fn volume_mounts(info: &str, parent: u64) -> Vec<(u64, &str, &str)> {
    info.lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let id = fields.next()?.parse().ok()?;
            let above: u64 = fields.next()?.parse().ok()?;
            let device = fields.next()?;
            let whole = fields.next()? == "/";
            let (_, name) = fields.next()?.rsplit_once('/')?;
            (above == parent && whole && name.starts_with(MOUNT_PREFIX))
                .then_some((id, name, device))
        })
        .collect()
}

/// Flush the volume mounted at `mount`, or hold it for good.
///
/// The kernel reports lost writes to one flush only. The next flush succeeds,
/// also in a new process, so only a file outside the volume can remember it.
/// The file exists before the flush: a crash during it counts as a failure,
/// and a disk without room for the file refuses before anything is lost.
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
pub(super) fn flush_or_hold(
    mount: &Path,
    flush: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    not_held(mount)?;
    let hold = hold_file(mount);
    let failed = |step: &str, error: io::Error| {
        let (mount, hold) = (mount.display(), hold.display());
        let message = format!("this volume stays mounted at {mount}. Could not {step} {hold}");
        io::Error::new(error.kind(), format!("{message}: {error}"))
    };
    File::create_new(&hold).map_err(|error| failed("create", error))?;
    if let Err(error) = flush() {
        tracing::warn!(%error, "could not flush a service volume");
        return Err(held(mount));
    }
    std::fs::remove_file(&hold)
        .map_err(|error| failed("remove (nothing was lost, so you can delete it)", error))
}

/// Refuse a volume with lost writes until an operator deletes its hold file.
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, unreachable_pub, reason = "only Linux uses it")
)]
pub fn not_held(mount: &Path) -> io::Result<()> {
    if hold_file(mount).try_exists()? {
        return Err(held(mount));
    }
    Ok(())
}

fn held(mount: &Path) -> io::Error {
    io::Error::other(format!(
        "the last writes to this volume may be lost, so it stays mounted at {}. Free space on \
         the disk and copy what you still need from there. To release the volume without those \
         writes, delete {}",
        mount.display(),
        hold_file(mount).display(),
    ))
}

fn hold_file(mount: &Path) -> PathBuf {
    mount.with_extension("unflushed")
}

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_header(disk: &File, uuid: Uuid) -> io::Result<()> {
        disk.write_all_at(&[0x53, 0xef], 1024 + 0x38)?;
        disk.write_all_at(uuid.as_bytes(), 1024 + 0x68)
    }

    #[test]
    fn a_failed_flush_holds_the_volume_until_an_operator_accepts_the_loss() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("service-volume-a1");
        flush_or_hold(&mount, || Ok(())).unwrap();
        not_held(&mount).unwrap();

        let error = flush_or_hold(&mount, || Err(Errno::IO.into())).unwrap_err();
        // The next flush would succeed, so it must not be tried.
        let again = flush_or_hold(&mount, || panic!("flushed a held volume")).unwrap_err();
        assert_eq!(error.to_string(), again.to_string());
        assert!(not_held(&mount).is_err());
        not_held(&root.path().join("service-volume-b2")).unwrap();

        // The message names the one step that accepts the loss.
        let message = again.to_string();
        std::fs::remove_file(message.rsplit_once("delete ").unwrap().1).unwrap();
        flush_or_hold(&mount, || Ok(())).unwrap();
    }

    #[test]
    fn a_volume_without_room_for_its_hold_is_not_flushed() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("missing/service-volume-a1");
        let error = flush_or_hold(&mount, || panic!("nothing would remember a failure"));
        let message = error.unwrap_err().to_string();
        assert!(
            message.contains(&*mount.to_string_lossy()) && message.contains("Could not create"),
            "{message}"
        );
    }

    #[test]
    fn initialized_filesystem_is_reused_and_never_reformatted() {
        let disk = tempfile::tempfile().unwrap();
        disk.set_len(1 << 20).unwrap();
        let uuid = Uuid::from_u128(77);
        prepare_ext4(&disk, uuid, || {
            write_header(&disk, uuid)?;
            // File type and extents, as on a freshly formatted service disk.
            disk.write_all_at(&0x42_u32.to_le_bytes(), 1024 + 0x60)
        })
        .unwrap();
        prepare_ext4(&disk, uuid, || panic!("existing filesystem must be reused")).unwrap();
        assert!(prepare_ext4(&disk, Uuid::from_u128(78), || panic!("wrong copy")).is_err());
    }

    #[test]
    fn a_moved_filesystem_is_accepted_only_with_the_id_it_came_with() {
        let disk = tempfile::tempfile().unwrap();
        disk.set_len(1 << 20).unwrap();
        let (old, new) = (Uuid::from_u128(77), Uuid::from_u128(78));
        write_header(&disk, old).unwrap();
        disk.write_all_at(&0x42_u32.to_le_bytes(), 1024 + 0x60)
            .unwrap();
        let never = || panic!("a moved filesystem must not be formatted");
        // Without the record of its origin the disk is unmarked data.
        assert!(prepare_ext4(&disk, new, never).is_err());
        content::adopt(&disk, Some(old)).unwrap();
        prepare_ext4(&disk, new, never).unwrap();
        content::adopt(&disk, Some(new)).unwrap();
        assert!(prepare_ext4(&disk, new, never).is_err());
    }

    #[test]
    fn matching_ext2_is_neither_accepted_nor_reformatted() {
        let disk = tempfile::tempfile().unwrap();
        disk.set_len(1 << 20).unwrap();
        let uuid = Uuid::from_u128(77);
        // mke2fs without an explicit type can write ext2 with the same magic,
        // UUID and directory entry file types, but no extents.
        let result = prepare_ext4(&disk, uuid, || {
            write_header(&disk, uuid)?;
            disk.write_all_at(&0x02_u32.to_le_bytes(), 1024 + 0x60)
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            content::filesystem(&disk, uuid).unwrap(),
            Filesystem::Uncertain
        );

        // A previous writer could have marked this disk ready. Hold its data.
        content::formatted(&disk).unwrap();
        let result = prepare_ext4(&disk, uuid, || {
            panic!("existing disk must not be formatted")
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn failed_format_and_unmarked_data_are_held() {
        let disk = tempfile::tempfile().unwrap();
        disk.set_len(1 << 20).unwrap();
        let uuid = Uuid::from_u128(77);
        let err = prepare_ext4(&disk, uuid, || Err(Errno::NOSPC.into())).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOSPC));
        assert!(prepare_ext4(&disk, uuid, || panic!("interrupted format")).is_err());
        let disk = tempfile::tempfile().unwrap();
        disk.set_len(1 << 20).unwrap();
        write_header(&disk, uuid).unwrap();
        assert!(prepare_ext4(&disk, uuid, || panic!("unmarked disk contains data")).is_err());
    }

    #[test]
    fn only_whole_volume_mounts_right_under_the_root_are_found() {
        let info = "\
14 1 0:12 / /srv/mounts rw - ext4 /dev/test rw
20 14 7:3 / /srv/mounts/service-volume-a1 rw - ext4 /dev/loop3 rw
21 14 7:4 / /srv/mounts/cache rw - ext4 /dev/loop4 rw
22 14 7:5 /data /srv/mounts/service-volume-b2 rw - ext4 /dev/loop5 rw
23 20 7:6 / /srv/mounts/service-volume-a1/service-volume-c3 rw - ext4 /dev/loop6 rw
";
        assert_eq!(volume_mounts(info, 14), [(20, "service-volume-a1", "7:3")]);
    }

    #[test]
    fn a_propagating_or_missing_mount_cannot_host_the_disk() {
        let row = "14 1 0:12 / /srv/state rw";
        assert!(private_mount(&format!("{row} - ext4 /dev/test rw"), 14));
        for option in ["shared:4", "master:5", "propagate_from:6", "unbindable"] {
            assert!(!private_mount(
                &format!("{row} {option} - ext4 /dev/test rw"),
                14
            ));
        }
        assert!(!private_mount(&format!("{row} - ext4 /dev/test rw"), 15));
    }
}
