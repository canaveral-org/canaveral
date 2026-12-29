//! Disks that outlive the instances booted from them.
//!
//! A disk is complete once it has its final name: it is written and synced
//! under another name first, so a crash or a full disk leaves nothing a
//! guest could boot from. The whole size is reserved up front, so a guest
//! cannot run out of space that its disk appears to have. One call works on
//! a directory at a time, and a finished disk is never replaced.
use super::{disk, wire::BootInstant, QemuDriver};
use crate::{Boot, LastingBoot, VmSpec};
use rustix::fs::{
    fallocate, renameat_with, seek, FallocateFlags, OFlags, RenameFlags, SeekFrom, CWD,
};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};

pub(super) const DISK: &str = "disk.raw";
const PARTIAL: &str = "disk.partial";
const LOCK: &str = "disk.lock";
const VARIABLES_PARTIAL: &str = "firmware-vars.partial";
/// Partition tables and guests align to this. A disk is a multiple of it.
const ALIGNMENT: u64 = 1 << 20;
const COPY: usize = 1 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LastingDisk {
    /// Written from the image just now.
    Created,
    /// It existed. The image was neither needed nor read.
    Kept,
}

impl QemuDriver {
    /// Make sure `boot` has a disk of `bytes` and firmware settings. Only a
    /// disk that does not exist yet asks for the `image`: a file with the
    /// plain contents of a disk, which the caller has verified. An existing
    /// disk keeps its contents and can grow, never shrink. No guest may be
    /// using it. While another call works on the same directory, this one
    /// fails with `TimedOut` and changes nothing.
    pub fn provision(
        &self,
        boot: &LastingBoot,
        bytes: u64,
        image: impl FnOnce() -> io::Result<File>,
    ) -> io::Result<LastingDisk> {
        super::args::clean_path(&boot.directory)?;
        let firmware = self
            .config
            .firmware
            .as_ref()
            .ok_or(io::ErrorKind::Unsupported)?;
        if bytes == 0 || !bytes.is_multiple_of(ALIGNMENT) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // A caller can give up on a long copy and try again while the first
        // call still writes.
        let _lock = disk::lock_path(
            &boot.directory.join(LOCK),
            BootInstant::after(Duration::ZERO),
        )?;
        let outcome = match open_existing(&boot.directory.join(DISK), true) {
            Ok(disk) => {
                grow(&disk, bytes)?;
                LastingDisk::Kept
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                write_disk(&boot.directory, image()?, bytes)?;
                LastingDisk::Created
            }
            Err(error) => return Err(error),
        };
        let variables = boot.directory.join(super::FIRMWARE_VARS);
        match open_existing(&variables, false) {
            Ok(_) => {}
            // They hold no more than the boot order. The firmware finds the
            // disk without it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let partial = boot.directory.join(VARIABLES_PARTIAL);
                let mut file = fresh(&partial)?;
                io::copy(&mut File::open(&firmware.variables_template)?, &mut file)?;
                file.sync_all()?;
                fs::rename(partial, variables)?;
            }
            Err(error) => return Err(error),
        }
        disk::sync(&boot.directory)?;
        Ok(outcome)
    }
}

fn write_disk(directory: &Path, image: File, bytes: u64) -> io::Result<()> {
    let length = image.metadata()?.len();
    if length == 0 || length > bytes {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let partial = directory.join(PARTIAL);
    let file = fresh(&partial)?;
    let write = || -> io::Result<()> {
        fallocate(&file, FallocateFlags::empty(), 0, bytes)?;
        copy_contents(image, &file, length)?;
        file.sync_all()?;
        renameat_with(
            CWD,
            &partial,
            CWD,
            directory.join(DISK),
            RenameFlags::NOREPLACE,
        )?;
        Ok(())
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })
}

/// Copy `length` bytes into a new file that reads as zeroes. Most of a system
/// image is empty, and its empty parts are skipped.
fn copy_contents(image: File, file: &File, length: u64) -> io::Result<()> {
    // The kernel's own copy may share the blocks of the image. The guest's
    // first writes would then need room that nothing reserved.
    let mut buffer = vec![0; COPY];
    let mut at = 0;
    while at < length {
        at = match seek(&image, SeekFrom::Data(at)) {
            Ok(data) => data,
            // Nothing but empty space is left.
            Err(rustix::io::Errno::NXIO) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let end = seek(&image, SeekFrom::Hole(at))?.min(length);
        if end <= at {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        while at < end {
            let part = &mut buffer[..COPY.min((end - at) as usize)];
            image.read_exact_at(part, at)?;
            file.write_all_at(part, at)?;
            at += part.len() as u64;
        }
    }
    Ok(())
}

fn fresh(path: &Path) -> io::Result<File> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn open_existing(path: &Path, write: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

fn grow(disk: &File, bytes: u64) -> io::Result<()> {
    let current = disk.metadata()?.len();
    if bytes < current {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if bytes > current {
        fallocate(disk, FallocateFlags::empty(), current, bytes - current)
            .map_err(io::Error::from)
            .and_then(|()| disk.sync_all())
            .inspect_err(|_| {
                // A partly grown disk would refuse the size it had before.
                let _ = disk.set_len(current);
            })?;
    }
    Ok(())
}

/// A guest needs both files. Refuse before a launch is recorded.
pub(super) fn verify(spec: &VmSpec) -> io::Result<()> {
    if let Boot::Lasting(boot) = &spec.boot {
        for name in [DISK, super::FIRMWARE_VARS] {
            open_existing(&boot.directory.join(name), false)?;
        }
    }
    Ok(())
}
