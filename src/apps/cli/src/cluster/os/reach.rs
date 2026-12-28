//! The keys that reach one machine directly, also when its cluster is down.
//!
//! Each machine gets a key pair of its own, so whoever finds one file can reach
//! one machine. The private half is saved before the machine hears of it.

use super::{hex, problem, save_private, Failure};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

/// `canaveral node` reads this file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Access {
    version: u32,
    id: String,
    name: String,
    /// Public key of the machine.
    machine: String,
    /// Private key of the operator for this machine.
    operator: String,
}

/// A key that no machine has confirmed yet.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Started {
    version: u32,
    operator: String,
}

pub(super) struct Reach {
    directory: PathBuf,
    started: PathBuf,
    operator: SigningKey,
}

impl Reach {
    /// An order that is sent again gets the same key: the first one may have
    /// arrived.
    pub fn create(directory: &Path, approval: &str) -> Result<Self, Failure> {
        let started = directory.join(format!("{approval}.started"));
        let unsaved = |error: io::Error| {
            problem(format!(
                "cannot save the key for direct access in {}: {error}",
                started.display()
            ))
        };
        let seed = match fs::read(&started) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .ok()
                .and_then(|started: Started| super::link::from_hex(&started.operator))
                .ok_or_else(|| problem(format!("{} is damaged. Remove it", started.display())))?,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let mut seed = [0; 32];
                getrandom::fill(&mut seed).map_err(|error| {
                    problem(format!("this computer gives no random numbers: {error}"))
                })?;
                let contents = Started {
                    version: 1,
                    operator: hex(&seed),
                };
                save_private(&started, &contents).map_err(unsaved)?;
                seed
            }
            Err(error) => return Err(unsaved(error)),
        };
        Ok(Self {
            directory: directory.to_owned(),
            started,
            operator: SigningKey::from_bytes(&seed),
        })
    }

    /// The line that lets this key in, as the machine stores it.
    pub fn line(&self) -> String {
        let public = STANDARD.encode(self.operator.verifying_key().as_bytes());
        format!("ed25519 {public} canaveral")
    }

    /// Saves what the machine said about itself together with the key. Without
    /// a name, the machine keeps the one that it had here.
    pub fn save(&self, id: &str, machine: &str, name: Option<&str>) -> Result<PathBuf, Failure> {
        // It becomes a file name here, and comes from another computer.
        let is_id = id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !is_id || super::link::from_hex(machine).is_none() {
            return Err(problem(
                "the machine gave no usable key, so it can be reached through its cluster only"
                    .to_owned(),
            ));
        }
        let place = |kind: &str| self.directory.join(format!("{id}.{kind}"));
        let (path, new) = (place("json"), place("new"));
        let before = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Access>(&bytes).ok());
        let access = Access {
            version: 1,
            id: id.to_owned(),
            name: name
                .map(str::to_owned)
                .or(before.map(|before| before.name))
                .unwrap_or_else(|| id.to_owned()),
            machine: machine.to_owned(),
            operator: hex(self.operator.as_bytes()),
        };
        let replaced = || {
            remove(&new)?;
            save_private(&new, &access)?;
            // Any machine can claim this id. If it was not this one, the key
            // of the right one is still there.
            match fs::rename(&path, place("previous")) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            fs::rename(&new, &path)?;
            remove(&self.started)
        };
        replaced().map_err(|error| {
            problem(format!(
                "cannot save the key for direct access in {}: {error}",
                path.display()
            ))
        })?;
        Ok(path)
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> Access {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn files(directory: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_key_is_saved_before_its_machine_is_known_and_opens_that_machine_only() {
        let folder = tempfile::tempdir().unwrap();
        let machines = folder.path().join("machines");
        let first = Reach::create(&machines, "0011").unwrap();
        assert_eq!(files(&machines), ["0011.started"]);
        assert_eq!(
            Reach::create(&machines, "0011").unwrap().line(),
            first.line()
        );
        assert_ne!(
            Reach::create(&machines, "0022").unwrap().line(),
            first.line()
        );

        let (id, key) = ("ab".repeat(16), "cd".repeat(32));
        let path = first.save(&id, &key, Some("node-1")).unwrap();
        assert_eq!(path, machines.join(format!("{id}.json")));
        assert_eq!(
            files(&machines),
            ["0022.started".to_owned(), format!("{id}.json")]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let saved = read(&path);
        assert_eq!(
            (&*saved.id, &*saved.name, &*saved.machine),
            (&*id, "node-1", &*key)
        );
        let operator =
            SigningKey::from_bytes(&super::super::link::from_hex(&saved.operator).unwrap());
        let public = STANDARD.encode(operator.verifying_key().as_bytes());
        assert_eq!(first.line(), format!("ed25519 {public} canaveral"));
    }

    #[test]
    fn a_machine_that_keeps_its_data_keeps_its_name_and_the_key_before_stays() {
        let folder = tempfile::tempdir().unwrap();
        let (id, key) = ("ab".repeat(16), "cd".repeat(32));
        let first = Reach::create(folder.path(), "1").unwrap();
        first.save(&id, &key, Some("node-1")).unwrap();
        // This one was cut off halfway.
        fs::write(folder.path().join(format!("{id}.new")), "{").unwrap();
        let second = Reach::create(folder.path(), "2").unwrap();
        let path = second.save(&id, &key, None).unwrap();
        assert_eq!(read(&path).name, "node-1");
        assert_eq!(read(&path).operator, hex(second.operator.as_bytes()));
        let previous = folder.path().join(format!("{id}.previous"));
        assert_eq!(read(&previous).operator, hex(first.operator.as_bytes()));
        assert_eq!(files(folder.path()).len(), 2);

        // On another computer nobody knows the name.
        let other = "ef".repeat(16);
        let path = Reach::create(folder.path(), "3")
            .unwrap()
            .save(&other, &key, None)
            .unwrap();
        assert_eq!(read(&path).name, other);
    }

    #[test]
    fn what_a_machine_says_does_not_choose_another_file() {
        let folder = tempfile::tempdir().unwrap();
        let reach = Reach::create(folder.path(), "1").unwrap();
        let key = "cd".repeat(32);
        for (id, machine) in [
            ("../profiles/default/0123456789abc", &*key),
            ("", &*key),
            (&"ab".repeat(16), "cd"),
        ] {
            assert!(reach.save(id, machine, Some("node-1")).is_err(), "{id}");
        }
        assert_eq!(files(folder.path()), ["1.started"]);
    }
}
