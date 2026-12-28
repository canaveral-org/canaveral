//! Disks that outlive the instances booted from them.
//!
//! A disk is complete once it has its final name: it is written and synced
//! under another name first, so a crash or a full disk leaves nothing a
//! guest could boot from. The whole size is reserved up front, so a guest
//! cannot run out of space that its disk appears to have. One call works on
//! a directory at a time, and a finished disk is never replaced.
use super::{disk, process, quiet_command, wait_tool_until, wire::BootInstant, QemuDriver};
use crate::{Boot, BootDisk, LastingBoot, VmSpec};
use rustix::fs::{fallocate, renameat_with, FallocateFlags, OFlags, RenameFlags, CWD};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
    time::Duration,
};

pub(super) const DISK: &str = "disk.raw";
const PARTIAL: &str = "disk.partial";
const LOCK: &str = "disk.lock";
const VARIABLES_PARTIAL: &str = "firmware-vars.partial";
/// Partition tables and guests align to this. A disk is a multiple of it.
const ALIGNMENT: u64 = 1 << 20;
const COPY_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LastingDisk {
    /// Written from the image just now.
    Created,
    /// It existed. The image was neither needed nor read.
    Kept,
}

impl QemuDriver {
    /// Make sure `boot` has a disk of `bytes` and firmware settings. Only a
    /// disk that does not exist yet is written from the qcow2 `image`. An
    /// existing disk keeps its contents and can grow, never shrink. No guest
    /// may be using it. While another call works on the same directory, this
    /// one fails with `TimedOut` and changes nothing.
    pub fn provision(
        &self,
        boot: &LastingBoot,
        image: &BootDisk,
        bytes: u64,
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
                self.write_disk(&boot.directory, image, bytes)?;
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

    fn write_disk(&self, directory: &Path, image: &BootDisk, bytes: u64) -> io::Result<()> {
        let (base, stamp) = disk::open_base(&image.base, &image.sha256, None, directory)?;
        self_contained(&base)?;
        let partial = directory.join(PARTIAL);
        let file = fresh(&partial)?;
        let write = || -> io::Result<()> {
            fallocate(&file, FallocateFlags::empty(), 0, bytes)?;
            let inherited = base.try_clone()?;
            let mut tool = quiet_command(&self.config.qemu_img);
            process::configure_child(&mut tool);
            tool.args(["convert", "-n", "--target-is-zero", "-f", "qcow2"])
                .args(["-O", "raw"])
                .arg(format!("/proc/self/fd/{}", inherited.as_raw_fd()))
                .arg(&partial);
            let child = process::spawn_with_base(&mut tool, Some(inherited), false)?;
            wait_tool_until(child, BootInstant::after(COPY_TIMEOUT))?;
            stamp.verify(&base)?;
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
}

/// A qcow2 header can name other files for its contents. The digest does not
/// cover those, and they could be any file this process can read.
fn self_contained(image: &File) -> io::Result<()> {
    const EXTERNAL_DATA: u8 = 1 << 2;
    let mut header = [0; 80];
    image.read_exact_at(&mut header, 0)?;
    let version = &header[4..8];
    let backing_file = &header[8..16];
    let external = version == [0, 0, 0, 3] && header[79] & EXTERNAL_DATA != 0;
    if &header[..4] != b"QFI\xfb"
        || !matches!(version, [0, 0, 0, 2 | 3])
        || backing_file != [0; 8]
        || external
    {
        return Err(io::ErrorKind::InvalidData.into());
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
