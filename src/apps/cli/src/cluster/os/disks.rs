//! The disks of this computer, and which of them an install medium may go on.
//!
//! Whatever is chosen gets erased, so a disk is offered only when it can be
//! taken out of the computer, nothing uses it, and it can be told apart.

use super::hex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Disk {
    /// Different as soon as another disk gets this device name, or this one
    /// gets other partitions. The device name alone never chooses a disk.
    pub id: String,
    /// The same without the partitions.
    #[serde(skip)]
    pub hardware: String,
    pub device: PathBuf,
    pub model: String,
    pub bytes: u64,
    pub connection: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub serial: String,
    /// Names of what is on it, for the person who has to recognise it.
    pub volumes: Vec<String>,
    /// Why this disk cannot be chosen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// What the system says about a disk.
#[derive(Clone, Debug, Default)]
pub(super) struct Facts {
    pub device: PathBuf,
    pub model: String,
    pub bytes: u64,
    pub connection: String,
    /// Empty where the system does not know it, as on macOS.
    pub serial: String,
    /// The port that the disk is in.
    pub place: String,
    /// The system gives a disk another number each time it appears. Without
    /// it, a stick could pass for one that was in the same port before.
    pub appeared: String,
    /// The computer keeps working when somebody pulls this disk out.
    pub removable: bool,
    pub writable: bool,
    pub sector: u64,
    pub partitions: Vec<Partition>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Partition {
    /// Everything that tells it apart, also its size.
    pub id: String,
    pub name: String,
    /// Where it is mounted, or what else holds it.
    pub used: Option<String>,
}

/// The disks with a reason for each one that cannot be chosen.
pub(super) fn judge(facts: Vec<Facts>) -> Vec<Disk> {
    // By everything that the person who chooses can see.
    let alike = |one: &Facts| {
        facts
            .iter()
            .filter(|other| {
                other.removable
                    && (&other.model, other.bytes, &other.serial)
                        == (&one.model, one.bytes, &one.serial)
                    && names(other) == names(one)
            })
            .count()
            > 1
    };
    facts
        .iter()
        .map(|facts| {
            let used: Vec<_> = facts
                .partitions
                .iter()
                .filter_map(|partition| partition.used.as_deref())
                .collect();
            let refused = if !facts.removable {
                Some("it is built into this computer".to_owned())
            } else if !used.is_empty() {
                Some(format!(
                    "it is in use ({}). {}",
                    used.join(", "),
                    how_to_free(&facts.device)
                ))
            } else if !facts.writable {
                Some("it is write-protected".to_owned())
            } else if facts.sector != 512 {
                Some("it has sectors of an unusual size".to_owned())
            } else if alike(facts) {
                Some("another disk looks exactly like it. Take one of them out".to_owned())
            } else {
                None
            };
            Disk {
                id: id(facts, &facts.partitions),
                hardware: id(facts, &[]),
                device: facts.device.clone(),
                model: facts.model.clone(),
                bytes: facts.bytes,
                connection: facts.connection.clone(),
                serial: facts.serial.clone(),
                volumes: names(facts),
                refused,
            }
        })
        .collect()
}

/// Not by ejecting it: that takes the disk off the list.
pub(super) fn how_to_free(device: &Path) -> String {
    if cfg!(target_os = "macos") {
        format!(
            "Run `diskutil unmountDisk {}` first, and do not eject it",
            device.display()
        )
    } else {
        "Unmount it first, or stop what uses it".to_owned()
    }
}

/// Whether the disk has left this computer. Linux does not need that.
#[cfg(target_os = "macos")]
pub(super) fn let_go(device: &Path) -> Option<bool> {
    Some(system::eject(device))
}

#[cfg(not(target_os = "macos"))]
pub(super) fn let_go(_: &Path) -> Option<bool> {
    None
}

fn names(facts: &Facts) -> Vec<String> {
    let mut names: Vec<_> = facts
        .partitions
        .iter()
        .map(|partition| partition.name.clone())
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

fn id(facts: &Facts, partitions: &[Partition]) -> String {
    let mut digest = Sha256::new();
    let mut add = |text: &str| {
        digest.update((text.len() as u64).to_le_bytes());
        digest.update(text);
    };
    add(&facts.device.to_string_lossy());
    add(&facts.model);
    add(&facts.serial);
    add(&facts.place);
    add(&facts.appeared);
    add(&facts.bytes.to_string());
    add(&facts.connection);
    for partition in partitions {
        add(&partition.id);
        add(&partition.name);
    }
    hex(&digest.finalize()[..6])
}

pub(super) fn list() -> io::Result<Vec<Disk>> {
    system::facts().map(judge)
}

/// Whether the chosen disk is still there, now that this program has it open.
pub(super) fn still(disks: &[Disk], chosen: &Disk) -> bool {
    // macOS takes the partitions of a disk off the list as long as a program
    // has the whole disk open.
    let partitions = !cfg!(target_os = "macos");
    disks
        .iter()
        .any(|disk| disk.hardware == chosen.hardware && (!partitions || disk.id == chosen.id))
}

/// What the system says about an attached disk image, which is no real disk.
#[cfg(all(test, target_os = "macos"))]
pub(super) fn list_image(device: &Path) -> io::Result<Vec<Disk>> {
    system::facts_of(Some(device)).map(judge)
}

#[cfg(target_os = "macos")]
pub(super) mod system {
    use super::{Facts, Partition};
    use serde::Deserialize;
    use std::{
        io::{self, Write},
        path::{Path, PathBuf},
        process::{Command, Stdio},
    };

    const DISKUTIL: &str = "/usr/sbin/diskutil";

    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    pub(in super::super) struct List {
        all_disks_and_partitions: Vec<Whole>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Whole {
        #[serde(flatten)]
        itself: Part,
        #[serde(default)]
        partitions: Vec<Part>,
        #[serde(default, rename = "APFSVolumes")]
        volumes: Vec<Part>,
        /// The partitions that an APFS container is made of.
        #[serde(default, rename = "APFSPhysicalStores")]
        stores: Vec<Part>,
    }

    impl Whole {
        /// The raw device does not go through the cache of the system.
        fn device(&self) -> PathBuf {
            Path::new("/dev").join(format!("r{}", self.itself.device_identifier))
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Part {
        device_identifier: String,
        #[serde(default)]
        content: String,
        #[serde(default)]
        volume_name: String,
        #[serde(default)]
        mount_point: String,
        #[serde(default, rename = "DiskUUID")]
        uuid: String,
        /// The only one of a FAT partition.
        #[serde(default, rename = "VolumeUUID")]
        volume: String,
        #[serde(default)]
        size: u64,
    }

    #[derive(Deserialize)]
    struct Media {
        #[serde(default, rename = "BSD Name")]
        name: String,
        #[serde(rename = "IORegistryEntryID")]
        number: u64,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    pub(in super::super) struct Info {
        #[serde(default)]
        media_name: String,
        #[serde(default, rename = "IORegistryEntryName")]
        full_name: String,
        #[serde(default)]
        bus_protocol: String,
        #[serde(default)]
        virtual_or_physical: String,
        #[serde(default)]
        device_tree_path: String,
        #[serde(default)]
        device_block_size: u64,
        #[serde(default)]
        size: u64,
        #[serde(default)]
        removable_media_or_external_device: bool,
        #[serde(default)]
        writable_media: bool,
    }

    fn unreadable() -> io::Error {
        io::Error::other("macOS did not list the disks")
    }

    /// The plist that a program prints, as JSON.
    fn read(program: &str, arguments: &[&str]) -> io::Result<Vec<u8>> {
        let list = Command::new(program)
            .args(arguments)
            .stderr(Stdio::null())
            .output()?;
        if !list.status.success() {
            return Err(unreadable());
        }
        let mut convert = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        // plutil reads all of its input before it writes.
        convert
            .stdin
            .take()
            .ok_or_else(unreadable)?
            .write_all(&list.stdout)?;
        let json = convert.wait_with_output()?;
        json.status
            .success()
            .then_some(json.stdout)
            .ok_or_else(unreadable)
    }

    pub(super) fn facts() -> io::Result<Vec<Facts>> {
        facts_of(None)
    }

    /// Of the real disks, or of one attached disk image in a test.
    pub(super) fn facts_of(image: Option<&Path>) -> io::Result<Vec<Facts>> {
        let list: List = serde_json::from_slice(&read(DISKUTIL, &["list", "-plist"])?)?;
        let media = read("/usr/sbin/ioreg", &["-a", "-r", "-c", "IOMedia", "-d", "1"])?;
        let media: Vec<Media> = serde_json::from_slice(&media)?;
        list.all_disks_and_partitions
            .iter()
            .filter(|disk| disk.stores.is_empty())
            .filter(|disk| image.is_none_or(|image| image == disk.device()))
            .map(|disk| {
                let name = &disk.itself.device_identifier;
                let info: Info =
                    serde_json::from_slice(&read(DISKUTIL, &["info", "-plist", name])?)?;
                let appeared = media.iter().find(|media| media.name == *name);
                let appeared = appeared.ok_or_else(unreadable)?.number.to_string();
                Ok(combine(disk, info, appeared, &list, image.is_some()))
            })
            .filter_map(Result::transpose)
            .collect()
    }

    /// Takes the disk off this computer, so that nobody has to wonder when it
    /// can be pulled out. That also empties the cache in the disk.
    pub(super) fn eject(device: &Path) -> bool {
        Command::new(DISKUTIL)
            .arg("eject")
            .arg(device)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// `None` for an attached disk image, unless a test asks for it.
    fn combine(
        disk: &Whole,
        info: Info,
        appeared: String,
        list: &List,
        images: bool,
    ) -> Option<Facts> {
        if info.virtual_or_physical == "Virtual" && !images {
            return None;
        }
        // A container on this disk shows up as a disk of its own.
        let inside = |store: &Part| {
            let id = &store.device_identifier;
            *id == disk.itself.device_identifier
                || disk
                    .partitions
                    .iter()
                    .any(|part| part.device_identifier == *id)
        };
        let containers = list
            .all_disks_and_partitions
            .iter()
            .filter(|other| other.stores.iter().any(inside))
            .flat_map(|other| &other.volumes);
        let partitions = std::iter::once(&disk.itself)
            .chain(&disk.partitions)
            .chain(containers)
            .map(|part| {
                let set = ["Apple_RAID", "Apple_CoreStorage"]
                    .iter()
                    .any(|kind| part.content.starts_with(kind));
                Partition {
                    id: format!(
                        "{} {} {} {}",
                        part.uuid, part.volume, part.size, part.content
                    ),
                    name: part.volume_name.clone(),
                    used: if !part.mount_point.is_empty() {
                        Some(part.mount_point.clone())
                    } else {
                        set.then(|| "a set of several disks".to_owned())
                    },
                }
            })
            .collect();
        Some(Facts {
            device: disk.device(),
            model: match info.full_name.trim_end_matches(" Media").trim() {
                "" => info.media_name.trim().to_owned(),
                name => name.to_owned(),
            },
            bytes: info.size,
            connection: info.bus_protocol,
            serial: String::new(),
            place: info.device_tree_path,
            appeared,
            removable: info.removable_media_or_external_device,
            writable: info.writable_media,
            sector: info.device_block_size,
            partitions,
        })
    }

    #[cfg(test)]
    pub(super) fn from_json(list: &str, info: impl Fn(&str) -> String) -> Vec<Facts> {
        let list: List = serde_json::from_str(list).unwrap();
        list.all_disks_and_partitions
            .iter()
            .filter(|disk| disk.stores.is_empty())
            .filter_map(|disk| {
                let info = info(&disk.itself.device_identifier);
                let info = serde_json::from_str(&info).unwrap();
                combine(disk, info, "7".to_owned(), &list, false)
            })
            .collect()
    }
}

#[cfg(target_os = "linux")]
pub(super) mod system {
    use super::{Facts, Partition};
    use std::{
        collections::BTreeMap,
        fs, io,
        path::{Path, PathBuf},
    };

    pub(super) fn facts() -> io::Result<Vec<Facts>> {
        facts_below(Path::new("/"))
    }

    fn text(path: PathBuf) -> String {
        fs::read_to_string(path)
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    }

    fn names(directory: PathBuf) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// `root` is another directory in tests.
    pub(super) fn facts_below(root: &Path) -> io::Result<Vec<Facts>> {
        // Without these two lists no disk is safe to write.
        let mounts = fs::read_to_string(root.join("proc/self/mountinfo"))?;
        let swaps = fs::read_to_string(root.join("proc/swaps"))?;
        let mut mounted = BTreeMap::new();
        for line in mounts.lines() {
            let mut fields = line.split(' ').skip(2);
            if let (Some(number), Some(_), Some(place)) =
                (fields.next(), fields.next(), fields.next())
            {
                mounted.entry(number.to_owned()).or_insert(place.to_owned());
                // Btrfs has a number of its own, so go by the device too.
                if let Some(device) = fields.skip_while(|field| *field != "-").nth(2) {
                    mounted.entry(device.to_owned()).or_insert(place.to_owned());
                }
            }
        }
        let used = |device: &Path, name: &str| {
            let holders = names(device.join("holders"));
            let number = text(device.join("dev"));
            let mount = mounted
                .get(&number)
                .or_else(|| mounted.get(&format!("/dev/{name}")));
            if let Some(place) = mount {
                Some(place.clone())
            } else if swaps
                .lines()
                .any(|line| line.split_whitespace().next() == Some(&format!("/dev/{name}")))
            {
                Some("swap space".to_owned())
            } else {
                holders.first().map(|holder| format!("held by {holder}"))
            }
        };
        let about = |device: &Path| -> BTreeMap<String, String> {
            let file = root.join(format!("run/udev/data/b{}", text(device.join("dev"))));
            fs::read(file)
                .map(|data| {
                    String::from_utf8_lossy(&data)
                        .lines()
                        .filter_map(|line| line.strip_prefix("E:")?.split_once('='))
                        .map(|(name, value)| (name.to_owned(), value.to_owned()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let blocks = root.join("sys/block");
        let mut disks = Vec::new();
        for name in names(blocks.clone()) {
            let device = blocks.join(&name);
            let bytes = text(device.join("size")).parse::<u64>().unwrap_or(0) * 512;
            // Only real hardware has a `device`.
            if bytes == 0 || !device.join("device").exists() {
                continue;
            }
            let own = about(&device);
            let property = |name: &str| own.get(name).cloned().unwrap_or_default();
            let path = device.canonicalize()?;
            let usb = path
                .components()
                .any(|part| part.as_os_str().to_string_lossy().starts_with("usb"));
            let card = text(device.join("device/type")) == "SD";
            let partition = |device: &Path, name: &str| {
                let about = about(device);
                let property = |name: &str| about.get(name).cloned().unwrap_or_default();
                let ids = ["ID_PART_TABLE_UUID", "ID_PART_ENTRY_UUID", "ID_FS_UUID"];
                let label = property("ID_FS_LABEL");
                Partition {
                    id: format!(
                        "{} {}",
                        ids.map(property).join(" "),
                        text(device.join("size"))
                    ),
                    name: if label.is_empty() {
                        property("ID_PART_ENTRY_NAME")
                    } else {
                        label
                    },
                    used: used(device, name),
                }
            };
            let mut partitions = vec![partition(&device, &name)];
            for part in names(device.clone()) {
                if device.join(&part).join("partition").exists() {
                    partitions.push(partition(&device.join(&part), &part));
                }
            }
            let model = [
                text(device.join("device/vendor")),
                text(device.join("device/model")),
            ];
            disks.push(Facts {
                device: Path::new("/dev").join(&name),
                model: model.join(" ").trim().to_owned(),
                bytes,
                connection: if usb {
                    "USB".to_owned()
                } else if card {
                    "SD card".to_owned()
                } else {
                    property("ID_BUS")
                },
                serial: property("ID_SERIAL"),
                place: path.to_string_lossy().into_owned(),
                appeared: text(device.join("diskseq")),
                // Not what the kernel calls removable: that can be a disk in
                // the computer, on a port that allows changing it.
                removable: usb || card,
                writable: text(device.join("ro")) == "0",
                sector: text(device.join("queue/logical_block_size"))
                    .parse()
                    .unwrap_or(0),
                partitions,
            });
        }
        Ok(disks)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) mod system {
    pub(super) fn facts() -> std::io::Result<Vec<super::Facts>> {
        Err(std::io::Error::other(
            "this system cannot list its disks. Write the medium to a file with --file",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stick() -> Facts {
        Facts {
            device: "/dev/sdb".into(),
            model: "Example Stick".into(),
            bytes: 16_000_000_000,
            connection: "USB".into(),
            serial: "0001".into(),
            place: "port-1".into(),
            appeared: "7".into(),
            removable: true,
            writable: true,
            sector: 512,
            partitions: vec![Partition {
                id: "aa".into(),
                name: "HOLIDAY".into(),
                used: None,
            }],
        }
    }

    fn refused(facts: Facts) -> String {
        judge(vec![facts]).remove(0).refused.unwrap_or_default()
    }

    #[test]
    fn only_a_loose_disk_that_nothing_uses_can_be_chosen() {
        let disk = judge(vec![stick()]).remove(0);
        assert_eq!(disk.refused, None);
        assert_eq!(disk.volumes, ["HOLIDAY"]);

        let built_in = Facts {
            removable: false,
            ..stick()
        };
        assert!(refused(built_in).contains("built into"));
        let protected = Facts {
            writable: false,
            ..stick()
        };
        assert!(refused(protected).contains("write-protected"));
        let large_sectors = Facts {
            sector: 4096,
            ..stick()
        };
        assert!(refused(large_sectors).contains("sectors"));
        // An external disk with somebody's files is as loose as a stick.
        let mut mounted = stick();
        mounted.partitions[0].used = Some("/media/holiday".into());
        assert!(refused(mounted).contains("in use (/media/holiday)"));
    }

    #[test]
    fn two_disks_that_look_the_same_are_both_refused() {
        let other = Facts {
            device: "/dev/sdc".into(),
            place: "port-2".into(),
            ..stick()
        };
        let disks = judge(vec![stick(), other.clone()]);
        assert!(disks.iter().all(|disk| {
            disk.refused
                .as_ref()
                .unwrap()
                .contains("looks exactly like it")
        }));

        let known = Facts {
            serial: "0002".into(),
            ..other
        };
        assert!(
            judge(vec![stick(), known])
                .iter()
                .all(|disk| disk.refused.is_none())
        );
    }

    #[test]
    fn the_id_belongs_to_this_disk_with_these_contents() {
        let id = |facts: Facts| judge(vec![facts]).remove(0).id;
        let first = id(stick());
        assert_eq!(first, id(stick()));
        let mut changed = vec![stick(), stick(), stick(), stick()];
        // Another stick in the same port gets the same device name.
        changed[0].serial = "0002".into();
        changed[1].partitions[0].id = "bb".into();
        changed[2].place = "port-2".into();
        // The system may not see any difference between two sticks.
        changed[3].appeared = "8".into();
        for facts in changed {
            assert_ne!(first, id(facts));
        }
    }

    #[test]
    fn an_open_disk_has_to_be_the_chosen_one() {
        let chosen = judge(vec![stick()]).remove(0);
        let with = |change: fn(&mut Facts)| {
            let mut facts = stick();
            change(&mut facts);
            still(&judge(vec![facts]), &chosen)
        };
        assert!(with(|_| ()));
        assert!(!with(|facts| facts.appeared = "8".into()));
        assert!(!with(|facts| facts.serial = "0002".into()));
        assert!(!with(|facts| facts.device = "/dev/sdc".into()));
        // Only macOS hides them, so elsewhere somebody changed the disk.
        let hidden = with(|facts| facts.partitions.clear());
        assert_eq!(hidden, cfg!(target_os = "macos"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_container_in_use_protects_the_external_disk_that_it_is_on() {
        let list = r#"{"AllDisksAndPartitions":[
            {"DeviceIdentifier":"disk0","Content":"GUID_partition_scheme","Partitions":[
                {"DeviceIdentifier":"disk0s2","Content":"Apple_APFS","DiskUUID":"A"}]},
            {"DeviceIdentifier":"disk4","Content":"GUID_partition_scheme","Partitions":[
                {"DeviceIdentifier":"disk4s1","Content":"Apple_APFS","DiskUUID":"B"}]},
            {"DeviceIdentifier":"disk5","APFSPhysicalStores":[{"DeviceIdentifier":"disk4s1"}],
             "APFSVolumes":[{"DeviceIdentifier":"disk5s1","VolumeName":"Photos",
                             "MountPoint":"/Volumes/Photos"}]},
            {"DeviceIdentifier":"disk6","Content":"FDisk_partition_scheme","Partitions":[
                {"DeviceIdentifier":"disk6s1","Content":"DOS_FAT_32","VolumeName":"STICK"}]},
            {"DeviceIdentifier":"disk7","Content":"GUID_partition_scheme"}]}"#;
        let info = |name: &str| {
            let (outside, kind) = match name {
                "disk0" => (false, "Physical"),
                "disk7" => (true, "Virtual"),
                _ => (true, "Physical"),
            };
            format!(
                r#"{{"MediaName":"M","IORegistryEntryName":"Example {name} Media","Size":8000000000,
                    "DeviceBlockSize":512,"BusProtocol":"USB","WritableMedia":true,
                    "VirtualOrPhysical":"{kind}","RemovableMediaOrExternalDevice":{outside}}}"#
            )
        };
        let disks = judge(system::from_json(list, info));
        let seen: Vec<_> = disks
            .iter()
            .map(|disk| (disk.model.as_str(), disk.refused.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                ("Example disk0", Some("it is built into this computer")),
                (
                    "Example disk4",
                    Some(
                        "it is in use (/Volumes/Photos). Run `diskutil unmountDisk /dev/rdisk4` \
                         first, and do not eject it"
                    )
                ),
                ("Example disk6", None),
            ]
        );
        assert_eq!(disks[1].volumes, ["Photos"]);
        assert_eq!(disks[2].device, PathBuf::from("/dev/rdisk6"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_kernel_says_which_disks_are_loose_and_in_use() {
        use std::{fs, os::unix::fs::symlink};
        let root = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(
            "proc/self/mountinfo",
            "20 1 8:1 / / rw - ext4 /dev/sda1 rw\n21 1 8:33 / /media/photos rw - ext4 /dev/sdc1 rw\n\
             22 1 0:52 / /media/films rw shared:9 - btrfs /dev/sde1 rw\n",
        );
        write(
            "proc/swaps",
            "Filename Type Size Used Priority\n/dev/sdd partition 9 0 -2\n",
        );
        fs::create_dir_all(root.path().join("sys/block")).unwrap();
        for (name, port, number, kind) in [
            ("sda", "ata1", "8:0", ""),
            ("sdb", "usb2/2-1", "8:16", ""),
            ("sdc", "usb2/2-2", "8:32", ""),
            ("sdd", "usb2/2-3", "8:48", ""),
            ("sde", "usb2/2-4", "8:64", ""),
            ("sdf", "ata2", "8:80", ""),
            ("mmcblk0", "mmc0", "179:0", "MMC"),
            ("mmcblk1", "mmc1", "179:8", "SD"),
        ] {
            let device = format!("sys/devices/{port}/block/{name}");
            write(&format!("{device}/dev"), number);
            write(&format!("{device}/size"), "31250000");
            write(&format!("{device}/ro"), "0");
            // As the kernel says it of a disk in a bay for changing disks.
            write(&format!("{device}/removable"), "1");
            write(&format!("{device}/diskseq"), "7");
            write(&format!("{device}/queue/logical_block_size"), "512");
            write(
                &format!("{device}/device/model"),
                &format!("Example {name}"),
            );
            if !kind.is_empty() {
                write(&format!("{device}/device/type"), kind);
            }
            symlink(
                root.path().join(&device),
                root.path().join(format!("sys/block/{name}")),
            )
            .unwrap();
        }
        for (part, number) in [
            ("sda/sda1", "8:1"),
            ("sdb/sdb1", "8:17"),
            ("sdc/sdc1", "8:33"),
            ("sde/sde1", "8:65"),
        ] {
            write(&format!("sys/block/{part}/dev"), number);
            write(&format!("sys/block/{part}/partition"), "1");
        }
        write("run/udev/data/b8:16", "E:ID_SERIAL=Example_0001\n");
        write("run/udev/data/b8:17", "E:ID_FS_LABEL=HOLIDAY\n");

        let disks = judge(system::facts_below(root.path()).unwrap());
        let refused = |name: &str| {
            let device = PathBuf::from("/dev").join(name);
            let disk = disks.iter().find(|disk| disk.device == device).unwrap();
            disk.refused.clone().unwrap_or_default()
        };
        assert!(refused("sda").contains("built into"));
        assert_eq!(refused("sdb"), "");
        assert!(refused("sdc").contains("in use (/media/photos)"));
        assert!(refused("sdd").contains("in use (swap space)"));
        assert!(refused("sde").contains("in use (/media/films)"));
        assert!(refused("sdf").contains("built into"));
        assert!(refused("mmcblk0").contains("built into"));
        assert_eq!(refused("mmcblk1"), "");
        let stick = disks
            .iter()
            .find(|disk| disk.volumes == ["HOLIDAY"])
            .unwrap();
        assert_eq!(
            (&*stick.serial, stick.bytes),
            ("Example_0001", 16_000_000_000)
        );

        // The same stick again, and another partition of the same size.
        let first = stick.id.clone();
        for (path, text) in [
            ("sys/block/sdb/diskseq", "8"),
            (
                "run/udev/data/b8:17",
                "E:ID_FS_LABEL=HOLIDAY\nE:ID_FS_UUID=1234-ABCD\n",
            ),
            ("sys/block/sdb/sdb1/size", "2048"),
        ] {
            let before = fs::read(root.path().join(path)).unwrap_or_default();
            write(path, text);
            let disks = judge(system::facts_below(root.path()).unwrap());
            assert!(disks.iter().all(|disk| disk.id != first), "{path}");
            fs::write(root.path().join(path), before).unwrap();
        }

        fs::remove_file(root.path().join("proc/swaps")).unwrap();
        assert!(system::facts_below(root.path()).is_err());
    }
}
