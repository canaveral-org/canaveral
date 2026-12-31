//! The keys that reach one machine directly, also when its cluster is down.
//!
//! Each machine gets a key pair of its own, so whoever finds one file can reach
//! one machine. The private half is saved before the machine hears of it.

use super::{Failure, hex, problem, save_private, save_private_bytes};
use base64::{Engine, engine::general_purpose::STANDARD};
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
    pub(super) fn create(directory: &Path, approval: &str) -> Result<Self, Failure> {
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
    pub(super) fn line(&self) -> String {
        let public = STANDARD.encode(self.operator.verifying_key().as_bytes());
        format!("ed25519 {public} canaveral")
    }

    /// Saves what the machine said about itself together with the key. Without
    /// a name, the machine keeps the one that it had here. The key also stays
    /// where it was, for an order that is sent again, until [`Self::finish`].
    pub(super) fn save(
        &self,
        id: &str,
        machine: &str,
        name: Option<&str>,
    ) -> Result<PathBuf, Failure> {
        // It becomes a file name here, and comes from another computer.
        let is_id = id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !is_id || super::link::from_hex(machine).is_none() {
            return Err(problem(
                "the machine gave no usable key, so it can be reached through its cluster only"
                    .to_owned(),
            ));
        }
        let (path, new) = (self.place(id, "json"), self.place(id, "new"));
        let before = self.saved(id);
        let again = before.as_ref().is_some_and(|before| self.is_mine(before));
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
            if !again && path.exists() {
                self.copy_to_previous(id)?;
            }
            fs::rename(&new, &path)
        };
        replaced().map_err(|error| {
            problem(format!(
                "cannot save the key for direct access in {}: {error}",
                path.display()
            ))
        })?;
        Ok(path)
    }

    /// The machine was not installed, so the key before this one counts again.
    pub(super) fn take_back(&self, id: &str) -> Result<(), Failure> {
        if !self.saved(id).is_some_and(|saved| self.is_mine(&saved)) {
            return Ok(());
        }
        let path = self.place(id, "json");
        let back = match fs::rename(self.place(id, "previous"), &path) {
            Err(error) if error.kind() == ErrorKind::NotFound => remove(&path),
            back => back,
        };
        back.map_err(|error| {
            problem(format!(
                "cannot put the key before this one back in {}: {error}",
                path.display()
            ))
        })
    }

    /// The machine is installed, so nobody sends this order again.
    pub(super) fn finish(&self) -> Result<(), Failure> {
        remove(&self.started)
            .map_err(|error| problem(format!("cannot remove {}: {error}", self.started.display())))
    }

    /// The file itself stays as it is, so that it still works when this program
    /// stops here. That is why this is no second name for it: whoever reads a
    /// key refuses a file with two names.
    fn copy_to_previous(&self, id: &str) -> io::Result<()> {
        let previous = self.place(id, "previous");
        let contents = fs::read(self.place(id, "json"))?;
        remove(&previous)?;
        save_private_bytes(&previous, &contents)
    }

    fn place(&self, id: &str, kind: &str) -> PathBuf {
        self.directory.join(format!("{id}.{kind}"))
    }

    fn saved(&self, id: &str) -> Option<Access> {
        serde_json::from_slice(&fs::read(self.place(id, "json")).ok()?).ok()
    }

    fn is_mine(&self, access: &Access) -> bool {
        access.operator == hex(self.operator.as_bytes())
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
        // Until the end, the same order gets the same key.
        assert_eq!(
            Reach::create(&machines, "0011").unwrap().line(),
            first.line()
        );
        first.finish().unwrap();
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
        first.finish().unwrap();
        // This one was cut off halfway.
        for kind in ["new", "previous"] {
            fs::write(folder.path().join(format!("{id}.{kind}")), "{").unwrap();
        }
        let second = Reach::create(folder.path(), "2").unwrap();
        // A machine that was not installed after all has the key before it.
        let path = second.save(&id, &key, None).unwrap();
        second.take_back(&id).unwrap();
        assert_eq!(read(&path).operator, hex(first.operator.as_bytes()));
        assert_eq!(second.save(&id, &key, None).unwrap(), path);
        // Saving it again does not push out the key before it.
        second.save(&id, &key, None).unwrap();
        second.finish().unwrap();
        assert_eq!(read(&path).name, "node-1");
        assert_eq!(read(&path).operator, hex(second.operator.as_bytes()));
        let previous = folder.path().join(format!("{id}.previous"));
        assert_eq!(read(&previous).operator, hex(first.operator.as_bytes()));
        assert_eq!(files(folder.path()).len(), 2);

        // A file that this version cannot read is not lost either.
        fs::write(&path, "{\"version\":2}").unwrap();
        let third = Reach::create(folder.path(), "4").unwrap();
        third.save(&id, &key, Some("node-1")).unwrap();
        third.finish().unwrap();
        assert_eq!(fs::read(&previous).unwrap(), b"{\"version\":2}");
        // Nor is the only one that is left.
        fs::remove_file(&path).unwrap();
        third.save(&id, &key, Some("node-1")).unwrap();
        assert_eq!(fs::read(&previous).unwrap(), b"{\"version\":2}");

        // On another computer nobody knows the name.
        let other = "ef".repeat(16);
        let path = Reach::create(folder.path(), "3")
            .unwrap()
            .save(&other, &key, None)
            .unwrap();
        assert_eq!(read(&path).name, other);
    }

    #[cfg(unix)]
    #[test]
    fn the_key_still_works_when_saving_the_next_one_stops_halfway() {
        use std::os::unix::fs::MetadataExt;
        let folder = tempfile::tempdir().unwrap();
        let (id, key) = ("ab".repeat(16), "cd".repeat(32));
        let reach = Reach::create(folder.path(), "1").unwrap();
        let path = reach.save(&id, &key, Some("node-1")).unwrap();
        let before = fs::read(&path).unwrap();
        reach.copy_to_previous(&id).unwrap();
        let previous = folder.path().join(format!("{id}.previous"));
        for path in [&path, &previous] {
            let about = fs::metadata(path).unwrap();
            // Whoever reads a key refuses a file with two names.
            assert_eq!((about.nlink(), about.mode() & 0o777), (1, 0o600));
            assert_eq!(fs::read(path).unwrap(), before);
        }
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
