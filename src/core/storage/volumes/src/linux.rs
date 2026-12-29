mod writes;

pub use writes::{locked_down, DiskWrites};

use crate::{disk::Root, Error};
use linux_raw_sys::{ioctl, loop_device as loopdev};
use rustix::fs::{self, Mode, OFlags};
use std::{
    fs::File,
    io,
    os::fd::{AsRawFd, BorrowedFd},
    path::Path,
};

/// Open an existing, absolute mount root through trusted ancestors.
pub fn open_mount_root(path: &Path) -> Result<File, Error> {
    Ok(Root::open(path)?.directory)
}

/// Whether writes of a volume may go around the page cache of its node. With
/// them in it, all data is in memory twice, both times on the account of the
/// service, and a service with little memory waits long for its writes.
///
/// Btrfs stays with the page cache: it checks what it stored against a sum,
/// which can differ when a page changes during a direct write. So does a disk
/// that checks sums itself, which the kernel calls stable writes. The loop
/// device does not pass that on.
fn takes_direct_io(disk: BorrowedFd<'_>) -> io::Result<bool> {
    const EXT4: u64 = 0xef53;
    const XFS: u64 = 0x5846_5342;
    if !matches!(fs::fstatfs(disk)?.f_type as u64, EXT4 | XFS) {
        return Ok(false);
    }
    let device = fs::fstat(disk)?.st_dev;
    let device =
        Path::new("/sys/dev/block").join(format!("{}:{}", fs::major(device), fs::minor(device)));
    // A partition has the settings of its disk.
    let Some(disk) = [device.clone(), device.join("..")]
        .into_iter()
        .find(|disk| disk.join("queue").is_dir())
    else {
        return Ok(false);
    };
    let read = |file| std::fs::read_to_string(disk.join(file));
    let integrity = match read("integrity/format") {
        Ok(format) => Some(format),
        // A kernel that knows no such disks has no such file.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some("none".into()),
        Err(_) => None,
    };
    Ok(pages_may_change(
        read("queue/stable_writes").ok().as_deref(),
        integrity.as_deref(),
    ))
}

/// Whether a page may change while this disk writes it. Before Linux 6.11,
/// `stable_writes` also covers disks with protection information. Since then
/// only their integrity format tells.
fn pages_may_change(stable_writes: Option<&str>, integrity: Option<&str>) -> bool {
    stable_writes.is_some_and(|value| value.trim() == "0")
        && integrity.is_some_and(|format| matches!(format.trim(), "none" | "nop"))
}

/// Bind a Linux loop device to the original locked disk description. The
/// mount keeps the lock if its owner dies before unmounting.
pub fn loop_device(disk: BorrowedFd<'_>) -> io::Result<File> {
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let direct = takes_direct_io(disk)?;
    let control = fs::open("/dev/loop-control", flags, Mode::empty())?;
    for _ in 0..8 {
        // LOOP_CONFIGURE atomically binds the same open file description.
        // Autoclear releases it once the mount and loop FD are both gone.
        // SAFETY: LOOP_CTL_GET_FREE on loop-control takes no input buffer.
        let number = unsafe { libc::ioctl(control.as_raw_fd(), loopdev::LOOP_CTL_GET_FREE as _) };
        if number < 0 {
            return Err(io::Error::last_os_error());
        }
        let device = fs::open(format!("/dev/loop{number}"), flags, Mode::empty())?;
        // SAFETY: The kernel ABI struct contains only integers and byte arrays.
        let mut config: loopdev::loop_config = unsafe { std::mem::zeroed() };
        config.fd = disk.as_raw_fd() as u32;
        config.info.lo_flags = loopdev::LO_FLAGS_AUTOCLEAR as u32;
        // The size that every volume was formatted on. On a disk with larger
        // sectors the kernel then goes on through its page cache.
        config.block_size = 512;
        if direct {
            config.info.lo_flags |= loopdev::LO_FLAGS_DIRECT_IO as u32;
        }
        // SAFETY: LOOP_CONFIGURE reads one initialized loop_config for this FD.
        if unsafe { libc::ioctl(device.as_raw_fd(), loopdev::LOOP_CONFIGURE as _, &config) } == 0 {
            return Ok(device.into());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EBUSY) {
            return Err(error);
        }
    }
    Err(io::Error::from_raw_os_error(libc::EBUSY))
}

/// Complete the filesystem mounted at `directory` on its disk and hold back
/// every write to it. It stays that way until [`thaw`], also when this
/// process ends.
pub fn freeze(directory: BorrowedFd<'_>) -> io::Result<()> {
    freeze_request(directory, ioctl::FIFREEZE)
}

/// Let writes continue. `InvalidInput` when they were not held back.
pub fn thaw(directory: BorrowedFd<'_>) -> io::Result<()> {
    freeze_request(directory, ioctl::FITHAW)
}

fn freeze_request(directory: BorrowedFd<'_>, request: u32) -> io::Result<()> {
    // SAFETY: Neither request reads or writes its argument.
    if unsafe { libc::ioctl(directory.as_raw_fd(), request as _, 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The device and inode of the file behind a loop device.
pub fn loop_backing(device: BorrowedFd<'_>) -> io::Result<(u64, u64)> {
    // SAFETY: The kernel ABI struct contains only integers and byte arrays.
    let mut info: loopdev::loop_info64 = unsafe { std::mem::zeroed() };
    // SAFETY: LOOP_GET_STATUS64 writes one loop_info64 for this FD.
    if unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            loopdev::LOOP_GET_STATUS64 as _,
            &mut info,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((info.lo_device, info.lo_inode))
}

/// Let a mounted ext4 filesystem fill the first `bytes` of the file behind
/// its loop device. The file must already be that large. The kernel does this
/// under a running writer and journals it, and it never makes the filesystem
/// smaller. Repeating it is harmless.
pub fn grow_ext4(device: BorrowedFd<'_>, mount: BorrowedFd<'_>, bytes: u64) -> io::Result<()> {
    // _IOW('f', 16, __u64), from the kernel's fs/ext4/ext4.h.
    const EXT4_IOC_RESIZE_FS: u32 = 0x4008_6610;
    // SAFETY: LOOP_SET_CAPACITY takes no argument.
    if unsafe { libc::ioctl(device.as_raw_fd(), loopdev::LOOP_SET_CAPACITY as _, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stat = fs::fstatfs(mount)?;
    let blocks: u64 = bytes / u64::try_from(stat.f_bsize).map_err(io::Error::other)?;
    // SAFETY: EXT4_IOC_RESIZE_FS reads one u64 for this FD.
    if unsafe { libc::ioctl(mount.as_raw_fd(), EXT4_IOC_RESIZE_FS as _, &blocks) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::pages_may_change;

    #[test]
    fn pages_stay_still_for_a_disk_that_checks_sums_or_does_not_say() {
        assert!(pages_may_change(Some("0\n"), Some("none\n")));
        // Metadata without a sum.
        assert!(pages_may_change(Some("0\n"), Some("nop\n")));
        assert!(!pages_may_change(Some("1\n"), Some("none\n")));
        // Linux 6.11 and later show such a disk only here.
        assert!(!pages_may_change(Some("0\n"), Some("T10-DIF-TYPE1-CRC\n")));
        assert!(!pages_may_change(
            Some("0\n"),
            Some("EXT-DIF-TYPE1-CRC64\n")
        ));
        assert!(!pages_may_change(None, Some("none\n")));
        assert!(!pages_may_change(Some("0\n"), None));
    }
}
