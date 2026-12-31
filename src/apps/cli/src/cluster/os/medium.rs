//! Makes an install medium: the image of a release, with keys of its own.
//!
//! The medium gets no login, join code or secret of a cluster. Its key shows
//! that a machine started from it, and the operator's key on this computer
//! shows who may tell that machine what to do.

use super::{
    Failure, SUDO,
    disks::{self, Disk},
    hex, private_file, problem, save_private,
};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const SECTOR: u64 = 512;
/// Raw disks take whole sectors, and large steps are much faster.
const STEP: usize = 4 << 20;
/// The partition that the settings of a medium go in.
const SETTINGS: &str = "canaveral-medium";

/// What this computer keeps about a medium.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Record {
    pub version: u32,
    pub id: String,
    pub release: String,
    /// Public key of the medium.
    pub medium: String,
    /// Private key that gives orders to machines that started from it.
    pub operator: String,
}

/// What the medium gets. The installer in Canaveral OS reads it.
#[derive(Serialize)]
struct Settings<'a> {
    version: u32,
    id: &'a str,
    operator: String,
    key: String,
}

#[derive(Debug, PartialEq)]
struct Layout {
    release: String,
    bytes: u64,
    settings: u64,
    room: u64,
}

fn number(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0, |number, byte| number << 8 | u64::from(*byte))
}

/// Finds the place for the settings in the partition table of an image.
fn layout(image: &mut (impl Read + Seek)) -> io::Result<Option<Layout>> {
    let bytes = image.seek(SeekFrom::End(0))?;
    let mut header = [0; SECTOR as usize];
    image.seek(SeekFrom::Start(SECTOR))?;
    if let Err(error) = image.read_exact(&mut header) {
        return match error.kind() {
            ErrorKind::UnexpectedEof => Ok(None),
            _ => Err(error),
        };
    }
    let (table, count, size) = (
        number(&header[72..80]),
        number(&header[80..84]),
        number(&header[84..88]),
    );
    if &header[..8] != b"EFI PART"
        || bytes % SECTOR != 0
        || !(1..=1024).contains(&count)
        || !(128..=4096).contains(&size)
        || table >= bytes / SECTOR
    {
        return Ok(None);
    }
    image.seek(SeekFrom::Start(table * SECTOR))?;
    let (mut release, mut settings) = (None, None);
    for _ in 0..count {
        let mut entry = vec![0; size as usize];
        if image.read_exact(&mut entry).is_err() {
            return Ok(None);
        }
        let name: Vec<_> = entry[56..128]
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .take_while(|&letter| letter != 0)
            .collect();
        let name = String::from_utf16_lossy(&name);
        if name == SETTINGS {
            let (first, last) = (number(&entry[32..40]), number(&entry[40..48]));
            if first < 34 || last < first || last >= bytes / SECTOR || settings.is_some() {
                return Ok(None);
            }
            settings = Some((first * SECTOR, (last - first + 1) * SECTOR));
        } else if let Some(version) = name.strip_prefix("canaveral_") {
            release = Some(version.to_owned());
        }
    }
    Ok(match (release, settings) {
        (Some(release), Some((settings, room))) => Some(Layout {
            release,
            bytes,
            settings,
            room,
        }),
        _ => None,
    })
}

fn random<const N: usize>() -> Result<[u8; N], Failure> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)
        .map_err(|_| problem("this computer could not make a key".to_owned()))?;
    Ok(bytes)
}

/// Copies the image with `settings` in their place and zeros after them, and
/// returns the digest of what the medium has to hold.
fn copy(
    image: &mut File,
    layout: &Layout,
    settings: &[u8],
    medium: &mut impl Write,
) -> io::Result<[u8; 32]> {
    image.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut step = vec![0; STEP];
    let mut position = 0;
    while position < layout.bytes {
        let length = (layout.bytes - position).min(STEP as u64) as usize;
        let part = &mut step[..length];
        image.read_exact(part)?;
        let start = layout.settings.max(position);
        let end = (layout.settings + layout.room).min(position + length as u64);
        if start < end {
            let place = (start - layout.settings) as usize;
            let rest = settings.get(place..).unwrap_or_default();
            let part = &mut part[(start - position) as usize..(end - position) as usize];
            let text = rest.len().min(part.len());
            part[..text].copy_from_slice(&rest[..text]);
            part[text..].fill(0);
        }
        medium.write_all(part)?;
        digest.update(&*part);
        position += length as u64;
    }
    Ok(digest.finalize().into())
}

/// Waits until everything is on the medium, and not only in this computer.
fn settle(medium: &File, target: &Target) -> io::Result<()> {
    // `sync_all` asks macOS for something that it only does for files.
    #[cfg(target_os = "macos")]
    if matches!(target, Target::Disk { .. }) {
        return Ok(rustix::fs::fsync(medium)?);
    }
    let _ = target;
    medium.sync_all()?;
    // Otherwise Linux reads what it remembers, and not what the medium holds.
    #[cfg(target_os = "linux")]
    rustix::fs::fadvise(medium, 0, None, rustix::fs::Advice::DontNeed)?;
    Ok(())
}

fn read_back(medium: &mut File, bytes: u64) -> io::Result<[u8; 32]> {
    medium.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut step = vec![0; STEP];
    let mut position = 0;
    while position < bytes {
        let length = (bytes - position).min(STEP as u64) as usize;
        medium.read_exact(&mut step[..length])?;
        digest.update(&step[..length]);
        position += length as u64;
    }
    Ok(digest.finalize().into())
}

pub(super) enum Target {
    File(PathBuf),
    /// The `id` of a disk, and whether what is on it may be lost.
    Disk {
        id: String,
        erase: bool,
    },
}

/// The disk with this id, if a medium of this size may go on it.
fn choose(disks: Vec<Disk>, id: &str, erase: bool, bytes: u64) -> Result<Disk, Failure> {
    let Some(disk) = disks.into_iter().find(|disk| disk.id == id) else {
        return Err(problem(format!(
            "no disk has the id {id}. A disk gets another id when it is plugged in again or its \
             partitions change. List the disks again with `canaveral os disks`"
        )));
    };
    let name = disk.device.display();
    if let Some(reason) = &disk.refused {
        return Err(problem(format!("{name} cannot be used: {reason}")));
    }
    if disk.bytes < bytes + SECTOR {
        return Err(problem(format!(
            "{name} is too small: the medium needs {} MB",
            bytes.div_ceil(1_000_000)
        )));
    }
    if !erase {
        let holds = match &disk.volumes[..] {
            [] => String::new(),
            names => format!(", which holds {}", names.join(", ")),
        };
        return Err(problem(format!(
            "this erases everything on {name} ({}, {} GB){holds}. Add --erase if that is right",
            disk.model,
            disk.bytes / 1_000_000_000
        )));
    }
    Ok(disk)
}

fn is_administrator() -> bool {
    #[cfg(unix)]
    return rustix::process::geteuid().is_root();
    #[cfg(not(unix))]
    false
}

/// Opens the disk for this program alone. The system refuses that for a disk
/// that is mounted, and refuses to mount it until this program is done.
fn open(disk: &Disk) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_EXLOCK and O_NONBLOCK, which rustix does not name on macOS.
        #[cfg(target_os = "macos")]
        let alone = 0x20 | 0x4;
        #[cfg(not(target_os = "macos"))]
        let alone = rustix::fs::OFlags::EXCL.bits() as i32;
        options.custom_flags(alone);
    }
    // The system itself looks at a disk for a moment when it appears.
    for _ in 0..10 {
        match options.open(&disk.device) {
            Err(error) if error.kind() == ErrorKind::ResourceBusy => {
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            opened => return opened,
        }
    }
    options.open(&disk.device)
}

/// Writes the medium and returns what to show. `directory` keeps the keys.
pub(super) fn create(image: &Path, target: Target, directory: &Path) -> Result<Value, Failure> {
    create_on(image, &target, directory, disks::list)
}

/// The disks come from `list`, because a test has no real one.
fn create_on(
    image: &Path,
    target: &Target,
    directory: &Path,
    list: impl Fn() -> io::Result<Vec<Disk>>,
) -> Result<Value, Failure> {
    let unreadable =
        |error: io::Error| problem(format!("cannot read {}: {error}", image.display()));
    let mut source = File::open(image).map_err(unreadable)?;
    let layout = layout(&mut source).map_err(unreadable)?.ok_or_else(|| {
        problem(format!(
            "{} is not the image of an install medium",
            image.display()
        ))
    })?;

    let id: String = hex(&random::<16>()?);
    let key = SigningKey::from_bytes(&random()?);
    let operator = SigningKey::from_bytes(&random()?);
    let settings = serde_json::to_vec(&Settings {
        version: 1,
        id: &id,
        operator: hex(operator.verifying_key().as_bytes()),
        key: hex(key.as_bytes()),
    })
    .expect("text becomes JSON");
    if settings.len() as u64 >= layout.room {
        return Err(problem(format!(
            "{} has no room for the settings of a medium",
            image.display()
        )));
    }

    let (mut medium, path, disk) = match target {
        Target::File(path) => {
            // The key of the medium is in it.
            let file = private_file(path)
                .map_err(|error| problem(format!("cannot create {}: {error}", path.display())))?;
            (file, path.clone(), None)
        }
        Target::Disk { id, erase } => {
            let list = || {
                list().map_err(|error| {
                    problem(format!("cannot list the disks of this computer: {error}"))
                })
            };
            let disk = choose(list()?, id, *erase, layout.bytes)?;
            let device = disk.device.clone();
            let file = open(&disk).map_err(|error| {
                problem(match error.kind() {
                    ErrorKind::PermissionDenied if is_administrator() => format!(
                        "this system does not let even an administrator write to {}. {}",
                        device.display(),
                        if cfg!(target_os = "macos") {
                            "Allow it for your terminal in System Settings, Privacy & Security, \
                             Full Disk Access"
                        } else {
                            "Its rules for security forbid it"
                        }
                    ),
                    ErrorKind::PermissionDenied => format!(
                        "writing to {} needs administrator rights. Run this command again with \
                         `{SUDO}`",
                        device.display()
                    ),
                    ErrorKind::ResourceBusy => format!(
                        "{} is in use. {}",
                        device.display(),
                        disks::how_to_free(&device)
                    ),
                    _ => format!("cannot open {}: {error}", device.display()),
                })
            })?;
            // The name stays with this disk now that it is open. Make sure that
            // it already was the chosen one.
            if !disks::still(&list()?, &disk) {
                return Err(problem(format!(
                    "{} is no longer the disk that you chose. Nothing was written. List the \
                     disks again with `canaveral os disks`",
                    device.display()
                )));
            }
            (file, device, Some(disk))
        }
    };
    let leave_no_file = || {
        if disk.is_none() {
            let _ = fs::remove_file(&path);
        }
    };

    // First, so that no medium exists without the key that it listens to.
    let record = keep(
        directory,
        &Record {
            version: 1,
            id: id.clone(),
            release: layout.release.clone(),
            medium: hex(key.verifying_key().as_bytes()),
            operator: hex(operator.as_bytes()),
        },
    )
    .inspect_err(|_| leave_no_file())?;

    // A slow stick needs minutes, and somebody may think that nothing happens.
    let megabytes = layout.bytes.div_ceil(1_000_000);
    eprintln!("writing {megabytes} MB to {}", path.display());
    let written = copy(&mut source, &layout, &settings, &mut medium)
        .and_then(|digest| {
            if let Some(disk) = &disk {
                // Drop the spare partition table of whatever was on the disk.
                medium.seek(SeekFrom::Start((disk.bytes / SECTOR - 1) * SECTOR))?;
                medium.write_all(&[0; SECTOR as usize])?;
            }
            settle(&medium, target)?;
            Ok(digest)
        })
        .and_then(|digest| {
            eprintln!("checking {}", path.display());
            if read_back(&mut medium, layout.bytes)? == digest {
                Ok(())
            } else {
                Err(io::Error::other("it does not hold what was written to it"))
            }
        });
    if let Err(error) = written {
        let _ = fs::remove_file(&record);
        leave_no_file();
        return Err(problem(format!(
            "could not write the medium to {}: {error}",
            path.display()
        )));
    }
    drop(medium);
    let mut said = json!({
        "medium": id,
        "release": layout.release,
        "written": path,
        "keyFile": record,
    });
    if let Some(ejected) = disk.and_then(|_| disks::let_go(&path)) {
        said["ejected"] = json!(ejected);
        if !ejected {
            said["warning"] = json!("Eject the disk before you take it out");
        }
    }
    Ok(said)
}

/// Saves the record where only this user can read it.
fn keep(directory: &Path, record: &Record) -> Result<PathBuf, Failure> {
    let path = directory.join(format!("{}.json", record.id));
    save_private(&path, record).map_err(|error| {
        problem(format!(
            "cannot keep the key of the medium in {}: {error}",
            path.display()
        ))
    })?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: u64 = 40;
    const ROOM: u64 = 128;

    /// An image with the partition table that Canaveral OS gives its medium.
    fn image(names: &[&str]) -> Vec<u8> {
        let mut image = vec![7; 300 * SECTOR as usize];
        let header = &mut image[SECTOR as usize..2 * SECTOR as usize];
        header[..8].copy_from_slice(b"EFI PART");
        header[72..80].copy_from_slice(&2u64.to_le_bytes());
        header[80..84].copy_from_slice(&128u32.to_le_bytes());
        header[84..88].copy_from_slice(&128u32.to_le_bytes());
        image[2 * SECTOR as usize..34 * SECTOR as usize].fill(0);
        for (index, name) in names.iter().enumerate() {
            let entry = &mut image[2 * SECTOR as usize + index * 128..][..128];
            entry[32..40].copy_from_slice(&PLACE.to_le_bytes());
            entry[40..48].copy_from_slice(&(PLACE + ROOM - 1).to_le_bytes());
            for (letter, place) in name.encode_utf16().zip(entry[56..].chunks_mut(2)) {
                place.copy_from_slice(&letter.to_le_bytes());
            }
        }
        image
    }

    #[test]
    fn a_medium_is_the_image_with_keys_of_its_own() {
        let directory = tempfile::tempdir().unwrap();
        let (source, keys) = (
            directory.path().join("image"),
            directory.path().join("keys"),
        );
        let original = image(&["esp", "canaveral_7", SETTINGS]);
        fs::write(&source, &original).unwrap();
        let make = |name: &str| {
            let path = directory.path().join(name);
            let said = create(&source, Target::File(path.clone()), &keys);
            (path, said)
        };
        let (path, said) = make("first");
        let said = said.ok().unwrap();
        assert_eq!(said["release"], "7");

        let medium = fs::read(&path).unwrap();
        let (start, end) = (
            (PLACE * SECTOR) as usize,
            ((PLACE + ROOM) * SECTOR) as usize,
        );
        assert_eq!(medium.len(), original.len());
        assert!(medium[..start] == original[..start] && medium[end..] == original[end..]);
        let text = medium[start..end].split(|&byte| byte == 0).next().unwrap();
        assert!(
            medium[start + text.len()..end]
                .iter()
                .all(|&byte| byte == 0)
        );
        let settings: Value = serde_json::from_slice(text).unwrap();

        let file = PathBuf::from(said["keyFile"].as_str().unwrap());
        let record: Record = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let public = |private: &str| {
            let bytes: Vec<_> = (0..64)
                .step_by(2)
                .map(|index| u8::from_str_radix(&private[index..index + 2], 16).unwrap())
                .collect();
            hex(SigningKey::from_bytes(&bytes.try_into().unwrap())
                .verifying_key()
                .as_bytes())
        };
        assert_eq!(settings["id"], record.id);
        assert_eq!(settings["operator"], public(&record.operator));
        assert_eq!(record.medium, public(settings["key"].as_str().unwrap()));
        // What gives orders to a machine never leaves this computer.
        assert!(!String::from_utf8_lossy(&medium).contains(&record.operator));
        assert!(!said.to_string().contains(&record.operator));
        #[cfg(unix)]
        for path in [&path, &file] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        let (other, _) = make("second");
        assert_ne!(fs::read(other).unwrap()[start..end], medium[start..end]);
        let (_, again) = make("first");
        assert!(again.err().unwrap().to_string().contains("cannot create"));
        assert_eq!(fs::read(&path).unwrap(), medium);
        assert_eq!(fs::read_dir(&keys).unwrap().count(), 2);
    }

    /// A disk image that macOS shows as a disk without mounting it.
    #[cfg(target_os = "macos")]
    struct Attached(PathBuf);

    #[cfg(target_os = "macos")]
    impl Attached {
        /// A new image, with a file system on it if it gets a format.
        fn new(image: &Path, format: Option<&str>) -> Self {
            if let Some(format) = format {
                let made = std::process::Command::new("/usr/bin/hdiutil")
                    .args(["create", "-quiet", "-size", "48m", "-volname", "HOLIDAY"])
                    .args(["-fs", format])
                    .arg(image)
                    .status()
                    .unwrap();
                assert!(made.success());
            } else {
                fs::write(image, vec![9; 1 << 20]).unwrap();
            }
            let said = std::process::Command::new("/usr/bin/hdiutil")
                .args(["attach", "-nomount", "-nobrowse", "-imagekey"])
                .arg("diskimage-class=CRawDiskImage")
                .arg(image)
                .output()
                .unwrap();
            let said = String::from_utf8(said.stdout).unwrap();
            // An APFS container shows up as a disk of its own, maybe first.
            let whole = said.lines().find(|line| line.contains("_scheme"));
            let name = whole.unwrap_or(&said).split_whitespace().next().unwrap();
            Self(name.replace("/dev/", "/dev/r").into())
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for Attached {
        fn drop(&mut self) {
            // Only when the test failed before it was ejected.
            if self.0.exists() {
                disks::let_go(&self.0);
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_disk_gets_the_whole_medium_and_is_ejected() {
        let original = image(&["esp", "canaveral_7", SETTINGS]);
        for format in [None, Some("FAT32"), Some("APFS")] {
            let directory = tempfile::tempdir().unwrap();
            let (source, disk, keys) = (
                directory.path().join("image"),
                directory.path().join("disk.dmg"),
                directory.path().join("keys"),
            );
            fs::write(&source, &original).unwrap();
            let attached = Attached::new(&disk, format);
            // What macOS really says of it, also while the medium is written.
            let list = || disks::list_image(&attached.0);
            let chosen = list().unwrap().remove(0);
            assert_eq!(chosen.refused, None);
            assert_eq!(chosen.volumes.is_empty(), format.is_none());
            let target = Target::Disk {
                id: chosen.id,
                erase: true,
            };
            let said = create_on(&source, &target, &keys, list).unwrap_or_else(|error| {
                panic!("{format:?}: {error}");
            });
            assert_eq!(said["ejected"], true);
            assert!(!attached.0.exists());
            assert!(Path::new(said["keyFile"].as_str().unwrap()).exists());
            let holds = fs::read(&disk).unwrap();
            let place = (PLACE * SECTOR) as usize..((PLACE + ROOM) * SECTOR) as usize;
            assert!(holds[..place.start] == original[..place.start]);
            assert!(holds[place.end..original.len()] == original[place.end..]);
            assert!(holds[place].starts_with(b"{\"version\":1,"));
            // The rest stays, except for the spare partition table at the end.
            let end = holds.len() - SECTOR as usize;
            assert!(holds[end..].iter().all(|&byte| byte == 0));
            if format.is_none() {
                assert!(holds[original.len()..end].iter().all(|&byte| byte == 9));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn another_disk_with_the_same_name_is_not_written() {
        let directory = tempfile::tempdir().unwrap();
        let (source, device, keys) = (
            directory.path().join("image"),
            directory.path().join("disk"),
            directory.path().join("keys"),
        );
        let original = image(&["esp", "canaveral_7", SETTINGS]);
        fs::write(&source, &original).unwrap();
        fs::write(&device, vec![9; 1 << 20]).unwrap();
        // The system lists another disk once this one is open.
        let opened = std::cell::Cell::new(false);
        let list = || {
            Ok(vec![Disk {
                id: "0a1b".into(),
                hardware: if opened.replace(true) { "0b" } else { "0a" }.into(),
                device: device.clone(),
                model: "Example Stick".into(),
                bytes: 1 << 20,
                connection: "USB".into(),
                serial: String::new(),
                volumes: Vec::new(),
                refused: None,
            }])
        };
        let target = Target::Disk {
            id: "0a1b".into(),
            erase: true,
        };
        let said = create_on(&source, &target, &keys, list);
        assert!(said.err().unwrap().to_string().contains("no longer"));
        assert!(fs::read(&device).unwrap().iter().all(|&byte| byte == 9));
        assert!(!keys.exists());
    }

    #[test]
    fn a_medium_without_a_key_on_this_computer_leaves_nothing_behind() {
        let directory = tempfile::tempdir().unwrap();
        let (source, path, keys) = (
            directory.path().join("image"),
            directory.path().join("medium"),
            directory.path().join("keys"),
        );
        fs::write(&source, image(&["esp", "canaveral_7", SETTINGS])).unwrap();
        // A file where the folder for the keys has to be.
        fs::write(&keys, "").unwrap();
        let said = create(&source, Target::File(path.clone()), &keys);
        assert!(said.err().unwrap().to_string().contains("cannot keep"));
        assert!(!path.exists());
    }

    #[test]
    fn another_image_is_not_written() {
        let directory = tempfile::tempdir().unwrap();
        let (source, path) = (
            directory.path().join("image"),
            directory.path().join("medium"),
        );
        let mut outside = image(&["canaveral_7", SETTINGS]);
        outside.truncate(100 * SECTOR as usize);
        for bytes in [
            Vec::new(),
            vec![0; 4096],
            image(&["esp", "canaveral_7", "canaveral-var"]),
            image(&["canaveral_7", SETTINGS, SETTINGS]),
            outside,
        ] {
            fs::write(&source, bytes).unwrap();
            let said = create(&source, Target::File(path.clone()), directory.path());
            assert!(said.err().unwrap().to_string().contains("not the image"));
            assert!(!path.exists());
        }
    }

    #[test]
    fn a_disk_is_written_only_when_it_is_the_one_that_was_agreed_to() {
        let disk = |refused: Option<&str>| {
            vec![Disk {
                id: "0a1b".into(),
                hardware: "0a".into(),
                device: "/dev/sdb".into(),
                model: "Example Stick".into(),
                bytes: 16_000_000_000,
                connection: "USB".into(),
                serial: String::new(),
                volumes: vec!["HOLIDAY".into()],
                refused: refused.map(str::to_owned),
            }]
        };
        let refusal =
            |disks, id, erase, bytes| choose(disks, id, erase, bytes).err().unwrap().to_string();
        assert!(choose(disk(None), "0a1b", true, 1 << 30).is_ok());
        assert!(refusal(disk(None), "ffff", true, 1 << 30).contains("no disk has the id"));
        assert!(refusal(disk(None), "/dev/sdb", true, 1 << 30).contains("no disk has the id"));
        assert!(refusal(disk(Some("it is in use")), "0a1b", true, 1 << 30).contains("in use"));
        assert!(refusal(disk(None), "0a1b", true, 16_000_000_000).contains("too small"));
        let question = refusal(disk(None), "0a1b", false, 1 << 30);
        assert!(
            question.contains("HOLIDAY") && question.contains("--erase"),
            "{question}"
        );
    }
}
