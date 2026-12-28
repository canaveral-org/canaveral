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

/// Bind a Linux loop device to the original locked disk description. The
/// mount keeps the lock if its owner dies before unmounting.
pub fn loop_device(disk: BorrowedFd<'_>) -> io::Result<File> {
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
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
