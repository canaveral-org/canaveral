//! The keys that open the encrypted data of a machine when its security chip
//! does not. Each is made here and saved before the machine gets it, so that
//! there is never a disk whose key nobody has.

use super::{Failure, problem, save_private};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// The letters that systemd uses, because they are in the same place on most
/// keyboards.
const LETTERS: &[u8; 16] = b"cbdefghijklnrtuv";
/// The installer tries no more than this.
const MOST: usize = 8;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    version: u32,
    /// What the operator called the machine.
    name: String,
    disk: String,
    recovery_key: String,
}

/// The key for a new installation, and the file that it is saved in. An order
/// that is sent again gets the same key: the first one may have arrived.
pub(super) fn create(
    directory: &Path,
    approval: &str,
    name: &str,
    disk: &str,
) -> Result<(String, PathBuf), Failure> {
    let path = directory.join(format!("{approval}.json"));
    if path.exists() {
        return Ok((read(&path)?, path));
    }
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| problem(format!("this computer gives no random numbers: {error}")))?;
    let saved = Saved {
        version: 1,
        name: name.to_owned(),
        disk: disk.to_owned(),
        recovery_key: letters(&bytes),
    };
    save_private(&path, &saved).map_err(|error| {
        problem(format!(
            "cannot save the recovery key in {}: {error}",
            path.display()
        ))
    })?;
    Ok((saved.recovery_key, path))
}

fn letters(bytes: &[u8]) -> String {
    let groups: Vec<String> = bytes
        .chunks(4)
        .map(|group| {
            group
                .iter()
                .flat_map(|byte| [byte >> 4, byte & 15])
                .map(|half| char::from(LETTERS[usize::from(half)]))
                .collect()
        })
        .collect();
    groups.join("-")
}

fn is_key(text: &str) -> bool {
    let groups: Vec<_> = text.split('-').collect();
    groups.len() == 8
        && groups
            .iter()
            .all(|group| group.len() == 8 && group.bytes().all(|byte| LETTERS.contains(&byte)))
}

/// Reads a file from here, or one with nothing but the key in it.
pub(super) fn read(path: &Path) -> Result<String, Failure> {
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(1 << 16).read_to_string(&mut text))
        .map_err(|error| {
            problem(format!(
                "cannot read the recovery key in {}: {error}",
                path.display()
            ))
        })?;
    let key = serde_json::from_str::<Saved>(&text)
        .map_or_else(|_| text.trim().to_owned(), |saved| saved.recovery_key);
    if is_key(&key) {
        Ok(key)
    } else {
        Err(problem(format!("{} holds no recovery key", path.display())))
    }
}

/// The keys that were made here for a disk, the newest first. A disk that was
/// installed more than once has more of them.
pub(super) fn for_disk(directory: &Path, disk: &str) -> Vec<String> {
    let mut found: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let saved: Saved = serde_json::from_slice(&fs::read(entry.path()).ok()?).ok()?;
            let written = entry.metadata().ok()?.modified().ok()?;
            (saved.disk == disk && is_key(&saved.recovery_key))
                .then_some((written, saved.recovery_key))
        })
        .collect();
    found.sort_by(|one, other| other.cmp(one));
    found.truncate(MOST);
    found.into_iter().map(|(_, key)| key).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_saved_for_its_user_only_and_stays_the_same_for_one_order() {
        let directory = tempfile::tempdir().unwrap();
        let keys = directory.path().join("keys");
        let (key, path) = create(&keys, "0011", "node-1", "SN1").unwrap();
        assert!(is_key(&key), "{key}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&keys), mode(&path)), (0o700, 0o600));
        }
        assert_eq!(
            create(&keys, "0011", "node-1", "SN1").unwrap(),
            (key.clone(), path.clone())
        );
        assert_ne!(create(&keys, "0022", "node-1", "SN1").unwrap().0, key);
        assert_eq!(read(&path).unwrap(), key);
    }

    #[test]
    fn a_disk_gets_only_its_own_keys_and_the_newest_first() {
        let directory = tempfile::tempdir().unwrap();
        let mut made = Vec::new();
        for number in 0..10_u64 {
            let (key, path) =
                create(directory.path(), &format!("{number}"), "node-1", "SN1").unwrap();
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 + number);
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(time)
                .unwrap();
            made.insert(0, key);
        }
        create(directory.path(), "other", "node-2", "SN2").unwrap();
        fs::write(directory.path().join("notes.json"), "{}").unwrap();
        assert_eq!(for_disk(directory.path(), "SN1"), made[..8]);
        assert!(for_disk(directory.path(), "SN3").is_empty());
        assert!(for_disk(&directory.path().join("missing"), "SN1").is_empty());
    }

    #[test]
    fn a_key_can_come_from_a_file_with_only_the_key() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("key");
        let key = letters(&[0x1f; 32]);
        assert_eq!(key, ["bvbvbvbv"; 8].join("-"));
        fs::write(&path, format!("{key}\n")).unwrap();
        assert_eq!(read(&path).unwrap(), key);
        fs::write(&path, "correct horse battery staple").unwrap();
        assert!(
            read(&path)
                .unwrap_err()
                .to_string()
                .contains("holds no recovery key")
        );
    }
}
