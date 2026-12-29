//! Reaches one machine with Canaveral OS without its cluster, with the keys
//! that its installation left on this computer.

use super::{read_credential, Api, Failure, ProfileStore, SessionStore};
use crate::local;
use canaveral_sdk::{ApiOrigin, CanaveralClient, ClientOptions, Credentials, MachineKeys};
use serde::Deserialize;
use std::{
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const PORT: u16 = 7392;

/// What this computer keeps about a machine that it installed.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Saved {
    version: u32,
    id: String,
    name: String,
    /// The public key of the machine.
    machine: String,
    /// The private key that this machine knows.
    operator: String,
}

/// An address, with or without a port.
pub(super) fn address(text: &str) -> Result<SocketAddr, &'static str> {
    text.parse::<IpAddr>()
        .map(|ip| (ip, PORT).into())
        .or_else(|_| text.parse())
        .map_err(|_| "use the IP address of the machine, for example 192.0.2.7")
}

fn folder() -> Result<PathBuf, Failure> {
    let profiles = ProfileStore::shared()?;
    Ok(profiles
        .root()
        .parent()
        .unwrap_or(profiles.root())
        .join("machines"))
}

fn key(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; 32];
    for (byte, digits) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
    }
    Some(bytes)
}

fn parse(text: &str) -> Option<Saved> {
    let saved: Saved = serde_json::from_str(text).ok()?;
    (saved.version == 1).then_some(saved)
}

/// The machines that this computer can reach, for somebody who gave another id.
fn known(folder: &Path) -> String {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut names: Vec<_> = files
        .map(|file| file.path())
        // An installation keeps the earlier keys of a machine beside the new ones.
        .filter(|path| path.extension().is_some_and(|end| end == "json"))
        .filter_map(|path| parse(read_credential(&path).ok()?.expose()))
        .map(|saved| format!("{} ({})", saved.id, saved.name.escape_debug()))
        .collect();
    names.sort();
    if names.is_empty() {
        return "It has none for any machine".into();
    }
    format!("It has them for: {}", names.join(", "))
}

fn keys(folder: &Path, machine: Uuid) -> Result<MachineKeys, Failure> {
    let path = folder.join(format!("{}.json", machine.simple()));
    if !path.exists() {
        return Err(Failure::Direct(format!(
            "this computer has no keys for machine {}. {}",
            machine.simple(),
            known(folder)
        )));
    }
    let text = read_credential(&path).map_err(|_| {
        Failure::Direct(format!(
            "could not read {}, or somebody else can read it too",
            path.display()
        ))
    })?;
    parse(text.expose())
        .filter(|saved| saved.id == machine.simple().to_string())
        .and_then(|saved| {
            Some(MachineKeys {
                machine: key(&saved.machine)?,
                operator: key(&saved.operator)?.into(),
            })
        })
        .ok_or(local("the keys of that machine are damaged"))
}

pub(super) fn open(
    address: SocketAddr,
    machine: Uuid,
    operation_id: Option<Uuid>,
) -> Result<Api, Failure> {
    open_with(keys(&folder()?, machine)?, address, operation_id)
}

pub(super) fn open_with(
    keys: MachineKeys,
    address: SocketAddr,
    operation_id: Option<Uuid>,
) -> Result<Api, Failure> {
    let url = format!("https://{address}").parse();
    let origin = ApiOrigin::new(url.map_err(|_| local("that address cannot be used"))?)?;
    let mut options = ClientOptions::new(origin, Credentials::anonymous());
    options.machine = Some(keys);
    // The person who runs a command decides whether to repeat it.
    options.read_retries = 0;
    options.mutation_retries = 0;
    Ok(Api {
        client: CanaveralClient::new(options)?,
        // Never used: the key of the operator is the sign-in.
        store: SessionStore::new(PathBuf::new()),
        operation_id,
        context: None,
        led: Default::default(),
        person: false,
        direct: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only_owner(path: &Path, only: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if only { 0o600 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn keys_are_for_one_machine_and_an_unknown_one_lists_the_others() {
        let folder = tempfile::tempdir().unwrap();
        let machine = Uuid::from_u128(0xabc);
        let id = machine.simple().to_string();
        let write = |name: &str, content: String| {
            let path = folder.path().join(format!("{name}.json"));
            std::fs::write(&path, content).unwrap();
            only_owner(&path, true);
        };
        let Err(failure) = keys(folder.path(), machine) else {
            panic!("there are no keys yet");
        };
        assert!(failure.to_string().ends_with("none for any machine"));
        let (one, two) = ("11".repeat(32), "22".repeat(32));
        let saved = format!(
            r#"{{"version":1,"id":"{id}","name":"node-1","machine":"{one}","operator":"{two}"}}"#
        );
        write(&id, saved.clone());
        let found = keys(folder.path(), machine).ok().unwrap();
        assert_eq!((found.machine, *found.operator), ([0x11; 32], [0x22; 32]));
        // A private key that others can read is not used.
        let path = folder.path().join(format!("{id}.json"));
        only_owner(&path, false);
        let failure = keys(folder.path(), machine).err().unwrap().to_string();
        assert!(failure.contains("somebody else"), "{failure}");
        only_owner(&path, true);

        let earlier = folder.path().join(format!("{id}.previous"));
        std::fs::copy(&path, &earlier).unwrap();
        only_owner(&earlier, true);
        let other = Uuid::from_u128(0xdef);
        let failure = keys(folder.path(), other).err().unwrap().to_string();
        assert!(
            failure.ends_with(&format!("for: {id} (node-1)")),
            "{failure}"
        );
        // A copy under another name is not for that machine.
        write(&other.simple().to_string(), saved.clone());
        assert!(keys(folder.path(), other).is_err());
        write(&id, saved.replace(&two, "22"));
        assert!(keys(folder.path(), machine).is_err());
    }

    #[test]
    fn an_address_gets_the_port_of_the_machine() {
        let port = |text| address(text).map(|address| address.port());
        assert_eq!(port("192.0.2.7"), Ok(PORT));
        assert_eq!(port("192.0.2.7:9"), Ok(9));
        assert_eq!(port("2001:db8::7"), Ok(PORT));
        assert_eq!(port("[2001:db8::7]:9"), Ok(9));
        assert!(port("machine.example").is_err());
    }
}
