//! The read-only settings disk a Linux cloud image reads when it boots.
//!
//! cloud-init looks for a disk labelled `CIDATA` with three files. The disk
//! is a FAT12 volume of fixed size, written here so that a host needs no
//! image tools. The files hold JSON, which every YAML reader accepts, so no
//! value can change the structure around it.

use serde_json::json;
use std::{io, net::Ipv4Addr};
use uuid::Uuid;

/// Settings for one guest. `instance` must stay the same for the life of its
/// disk: a guest that sees a new one repeats its first boot and makes new
/// SSH host keys. The network settings are applied on every boot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirstBoot {
    pub instance: Uuid,
    pub host_name: String,
    pub ssh_keys: Vec<String>,
    pub mac: [u8; 6],
    pub address: Ipv4Addr,
    pub prefix: u8,
    /// Resolver, and next hop for `routes`.
    pub gateway: Ipv4Addr,
    pub routes: Vec<(Ipv4Addr, u8)>,
    pub search: String,
}

const SECTOR: usize = 512;
const SECTORS: usize = 2880;
const FAT_SECTORS: usize = 9;
const ROOT_ENTRIES: usize = 224;
const ROOT: usize = 1 + 2 * FAT_SECTORS;
const DATA: usize = ROOT + ROOT_ENTRIES * 32 / SECTOR;
const LAST: u16 = 0xfff;
const LABEL: &[u8; 11] = b"CIDATA     ";
/// 1 January 1980. The contents alone decide the bytes of the disk.
const DATE: [u8; 2] = 0x0021_u16.to_le_bytes();

pub fn mac_text(mac: [u8; 6]) -> String {
    mac.map(|byte| format!("{byte:02x}")).join(":")
}

impl FirstBoot {
    pub fn disk(&self) -> io::Result<Vec<u8>> {
        let label = |value: &str| {
            (1..=63).contains(&value.len())
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && !value.starts_with('-')
                && !value.ends_with('-')
        };
        if !label(&self.host_name)
            || !self.search.split('.').all(label)
            || !(1..=30).contains(&self.prefix)
            || self.routes.iter().any(|(_, prefix)| *prefix > 32)
            || self
                .ssh_keys
                .iter()
                .any(|key| key.trim().is_empty() || key.chars().any(char::is_control))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let routes: Vec<_> = self
            .routes
            .iter()
            .map(|(to, prefix)| json!({"to": format!("{to}/{prefix}"), "via": self.gateway}))
            .collect();
        let files = [
            (
                "meta-data",
                b"METADA~1   ",
                json!({"instance-id": self.instance, "local-hostname": self.host_name}).to_string(),
            ),
            (
                "user-data",
                b"USERDA~1   ",
                format!(
                    "#cloud-config\n{}",
                    json!({
                        "ssh_authorized_keys": self.ssh_keys,
                        "ssh_pwauth": false,
                        "updates": {"network": {"when": ["boot"]}},
                    })
                ),
            ),
            (
                "network-config",
                b"NETWOR~1   ",
                json!({
                    "version": 2,
                    "ethernets": {"project": {
                        "match": {"macaddress": mac_text(self.mac)},
                        "dhcp4": false,
                        "dhcp6": false,
                        "link-local": [],
                        "addresses": [format!("{}/{}", self.address, self.prefix)],
                        "routes": routes,
                        "nameservers": {"addresses": [self.gateway], "search": [self.search]},
                    }},
                })
                .to_string(),
            ),
        ];
        volume(&files)
    }
}

fn volume(files: &[(&str, &[u8; 11], String)]) -> io::Result<Vec<u8>> {
    let mut disk = vec![0; SECTORS * SECTOR];
    boot_sector(&mut disk[..SECTOR]);
    let mut table = vec![0_u16; SECTORS - DATA + 2];
    table[0] = 0xff0;
    table[1] = LAST;
    let mut entries: Vec<[u8; 32]> = vec![directory_entry(LABEL, 0x08, 0, 0)];
    let mut next = 2;
    for (name, short, contents) in files {
        let clusters = contents.len().div_ceil(SECTOR);
        if clusters == 0 || next + clusters > table.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let last = next + clusters - 1;
        for (cluster, entry) in table.iter_mut().enumerate().take(last).skip(next) {
            *entry = (cluster + 1) as u16;
        }
        table[last] = LAST;
        let start = (DATA + next - 2) * SECTOR;
        disk[start..start + contents.len()].copy_from_slice(contents.as_bytes());
        entries.extend(long_name(name, short));
        entries.push(directory_entry(
            short,
            0x20,
            next as u16,
            contents.len() as u32,
        ));
        next += clusters;
    }
    for (index, entry) in entries.iter().enumerate() {
        let start = ROOT * SECTOR + index * 32;
        disk[start..start + 32].copy_from_slice(entry);
    }
    let mut packed = vec![0; FAT_SECTORS * SECTOR];
    for (index, value) in table.iter().enumerate() {
        // Two 12-bit entries share three bytes.
        let at = index * 3 / 2;
        let shifted = if index % 2 == 0 { *value } else { *value << 4 };
        packed[at] |= shifted as u8;
        packed[at + 1] |= (shifted >> 8) as u8;
    }
    for copy in 0..2 {
        let start = (1 + copy * FAT_SECTORS) * SECTOR;
        disk[start..start + packed.len()].copy_from_slice(&packed);
    }
    Ok(disk)
}

fn boot_sector(sector: &mut [u8]) {
    sector[..11].copy_from_slice(b"\xeb\x3c\x90CANAVERL");
    sector[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
    sector[13] = 1; // sectors per cluster
    sector[14] = 1; // reserved sectors
    sector[16] = 2; // copies of the table
    sector[17..19].copy_from_slice(&(ROOT_ENTRIES as u16).to_le_bytes());
    sector[19..21].copy_from_slice(&(SECTORS as u16).to_le_bytes());
    sector[21] = 0xf0;
    sector[22..24].copy_from_slice(&(FAT_SECTORS as u16).to_le_bytes());
    sector[24] = 18;
    sector[26] = 2;
    sector[38] = 0x29; // serial number, label and type follow
    sector[39..43].copy_from_slice(b"CNVL");
    sector[43..54].copy_from_slice(LABEL);
    sector[54..62].copy_from_slice(b"FAT12   ");
    sector[510..].copy_from_slice(&[0x55, 0xaa]);
}

fn directory_entry(name: &[u8; 11], attributes: u8, cluster: u16, size: u32) -> [u8; 32] {
    let mut entry = [0; 32];
    entry[..11].copy_from_slice(name);
    entry[11] = attributes;
    for at in [16, 18, 24] {
        entry[at..at + 2].copy_from_slice(&DATE);
    }
    entry[26..28].copy_from_slice(&cluster.to_le_bytes());
    entry[28..].copy_from_slice(&size.to_le_bytes());
    entry
}

/// The entries that carry a name in lower case, last part first.
fn long_name(name: &str, short: &[u8; 11]) -> Vec<[u8; 32]> {
    const PLACES: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    let checksum = short
        .iter()
        .fold(0_u8, |sum, byte| sum.rotate_right(1).wrapping_add(*byte));
    let units: Vec<u16> = name.encode_utf16().collect();
    let parts: Vec<_> = units.chunks(PLACES.len()).collect();
    let mut entries: Vec<_> = parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            let mut entry = [0; 32];
            entry[0] = index as u8 + 1;
            entry[11] = 0x0f;
            entry[13] = checksum;
            for (slot, at) in PLACES.into_iter().enumerate() {
                let unit = match slot.cmp(&part.len()) {
                    std::cmp::Ordering::Less => part[slot],
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 0xffff,
                };
                entry[at..at + 2].copy_from_slice(&unit.to_le_bytes());
            }
            entry
        })
        .collect();
    if let Some(last) = entries.last_mut() {
        last[0] |= 0x40;
    }
    entries.reverse();
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::BTreeMap;

    fn settings() -> FirstBoot {
        FirstBoot {
            instance: Uuid::from_u128(7),
            host_name: "builder".into(),
            ssh_keys: vec!["ssh-ed25519 AAAA someone \"quoted\" #1".into()],
            mac: [2, 0, 0, 0, 7, 0x1f],
            address: Ipv4Addr::new(192, 0, 2, 9),
            prefix: 24,
            gateway: Ipv4Addr::new(192, 0, 2, 1),
            routes: vec![(Ipv4Addr::new(198, 51, 100, 0), 24)],
            search: "cvl".into(),
        }
    }

    /// Read the volume back by following its own geometry and table.
    fn files(disk: &[u8]) -> BTreeMap<String, String> {
        let word = |at: usize| usize::from(u16::from_le_bytes([disk[at], disk[at + 1]]));
        let (sector, reserved) = (word(11), word(14));
        let fat = reserved * sector;
        let root = fat + 2 * word(22) * sector;
        let data = root + word(17) * 32;
        let mut names = BTreeMap::new();
        let mut long = String::new();
        for entry in disk[root..data]
            .chunks(32)
            .take_while(|entry| entry[0] != 0)
        {
            if entry[11] == 0x0f {
                let part: Vec<u16> = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30]
                    .iter()
                    .map(|at| u16::from_le_bytes([entry[*at], entry[at + 1]]))
                    .take_while(|unit| *unit != 0)
                    .collect();
                long = String::from_utf16(&part).unwrap() + &long;
                continue;
            }
            if entry[11] == 0x08 {
                assert_eq!(&entry[..11], LABEL);
                continue;
            }
            let size = u32::from_le_bytes(entry[28..32].try_into().unwrap()) as usize;
            let mut cluster = usize::from(u16::from_le_bytes([entry[26], entry[27]]));
            let mut bytes = Vec::new();
            while cluster < 0xff8 {
                let start = data + (cluster - 2) * sector;
                bytes.extend_from_slice(&disk[start..start + sector]);
                let pair = word(fat + cluster * 3 / 2);
                cluster = if cluster % 2 == 0 {
                    pair & 0xfff
                } else {
                    pair >> 4
                };
            }
            bytes.truncate(size);
            names.insert(std::mem::take(&mut long), String::from_utf8(bytes).unwrap());
        }
        names
    }

    #[test]
    fn settings_disk_holds_exactly_the_given_values() {
        let mut settings = settings();
        // More than one cluster, and enough keys to cross a table boundary.
        settings
            .ssh_keys
            .extend((0..40).map(|n| format!("ssh-ed25519 {} key-{n}", "A".repeat(68))));
        let disk = settings.disk().unwrap();
        assert_eq!(disk.len(), 1_474_560);
        assert_eq!(disk, settings.disk().unwrap());
        let files = files(&disk);
        assert_eq!(
            files.keys().collect::<Vec<_>>(),
            ["meta-data", "network-config", "user-data"]
        );
        let meta: Value = serde_json::from_str(&files["meta-data"]).unwrap();
        assert_eq!(meta["instance-id"], settings.instance.to_string());
        assert_eq!(meta["local-hostname"], "builder");
        let user = files["user-data"].strip_prefix("#cloud-config\n").unwrap();
        let user: Value = serde_json::from_str(user).unwrap();
        assert_eq!(user["ssh_authorized_keys"], json!(settings.ssh_keys));
        assert_eq!(user["ssh_pwauth"], false);
        assert_eq!(user["updates"]["network"]["when"], json!(["boot"]));
        let network: Value = serde_json::from_str(&files["network-config"]).unwrap();
        let link = &network["ethernets"]["project"];
        assert_eq!(link["match"]["macaddress"], "02:00:00:00:07:1f");
        assert_eq!(link["addresses"], json!(["192.0.2.9/24"]));
        assert_eq!(
            link["routes"],
            json!([{"to": "198.51.100.0/24", "via": "192.0.2.1"}])
        );
        assert_eq!(
            link["nameservers"],
            json!({"addresses": ["192.0.2.1"], "search": ["cvl"]})
        );
    }

    #[test]
    fn settings_that_a_guest_would_misread_are_refused() {
        let refused = |change: fn(&mut FirstBoot)| {
            let mut settings = settings();
            change(&mut settings);
            assert_eq!(
                settings.disk().unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        };
        refused(|value| value.host_name = "two words".into());
        refused(|value| value.host_name = "-name".into());
        refused(|value| value.host_name.clear());
        refused(|value| value.search = "cvl..".into());
        refused(|value| value.prefix = 31);
        refused(|value| value.routes[0].1 = 33);
        refused(|value| value.ssh_keys.push("key\nsecond".into()));
        refused(|value| value.ssh_keys.push(" ".into()));
        refused(|value| value.ssh_keys = vec!["k".repeat(2_000_000)]);
    }
}
