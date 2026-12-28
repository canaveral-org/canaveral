use super::*;
use canaveral_store::Identity;
use uuid::Uuid;

pub(super) const INSTALLATION: Uuid = Uuid::from_u128(1);

pub(super) fn write(directory: &Path, installation: Uuid, at: u64) -> PathBuf {
    write_content(directory, installation, at, b"content")
}

pub(super) fn write_content(
    directory: &Path,
    installation: Uuid,
    at: u64,
    content: &[u8],
) -> PathBuf {
    let recipient = ed25519_dalek::SigningKey::from_bytes(&[7; 32])
        .verifying_key()
        .to_bytes();
    let (request, key) = BackupKeyRequest::seal(installation, at, recipient, [9; 32]).unwrap();
    let path = directory.join(format!("{installation}-{}", name(at)));
    let mut sealer = Sealer::new(
        File::create(&path).unwrap(),
        &Header {
            request,
            state_format: STATE_FORMAT_VERSION,
        },
        &key,
    )
    .unwrap();
    sealer.write_all(content).unwrap();
    sealer.finish().unwrap();
    path
}

/// One backup of the control node that keeps its state in `state`.
pub(crate) fn fixture(state: &Path, identity: Identity) -> PathBuf {
    let directory = state.join(DIRECTORY);
    private_file::private_state_dir(&directory).unwrap();
    write(&directory, identity.installation_id, 60)
}

#[test]
fn keeps_the_newest_and_the_last_of_each_day() {
    let now = 20 * DAY + DAY / 2;
    // One every six hours for ten days, newest first.
    let times: Vec<_> = (0..40).map(|step| now - step * DAY / 4).collect();
    let kept: Vec<_> = times
        .iter()
        .zip(kept(&times, now))
        .filter_map(|(at, keep)| keep.then_some(*at))
        .collect();
    // The newest four reach back to 18:00 yesterday, the last of that day.
    // Of the six days before, the last one at 18:00 stays.
    let mut expected = times[..RECENT].to_vec();
    expected.extend((13..=18).rev().map(|day| day * DAY + DAY * 3 / 4));
    assert_eq!(kept, expected);
}

#[test]
fn removes_only_old_backups_of_this_installation() {
    let directory = tempfile::tempdir().unwrap();
    let now = 20 * DAY + DAY / 2;
    let old: Vec<_> = (0..6)
        .map(|minutes| write(directory.path(), INSTALLATION, now - minutes * 60))
        .collect();
    let other = write(directory.path(), Uuid::from_u128(2), 1);
    let unrelated = directory.path().join(format!("notes{SUFFIX}"));
    fs::write(&unrelated, b"not a backup").unwrap();
    prune(directory.path(), INSTALLATION, now).unwrap();
    for (index, path) in old.iter().enumerate() {
        assert_eq!(path.exists(), index < RECENT, "{index}");
    }
    assert!(other.exists() && unrelated.exists());
    let left = list(directory.path(), INSTALLATION).unwrap();
    assert_eq!(left.first().unwrap(), &(now, old[0].clone()));
}

#[test]
fn copies_only_into_a_folder_that_is_there() {
    let directory = tempfile::tempdir().unwrap();
    let file = write(directory.path(), INSTALLATION, 60);
    let folder = directory.path().join("mounted");
    assert!(copy(&file, &folder).is_err());
    assert!(!folder.exists());
    fs::create_dir(&folder).unwrap();
    copy(&file, &folder).unwrap();
    let copied = folder.join(file.file_name().unwrap());
    assert_eq!(fs::read(copied).unwrap(), fs::read(file).unwrap());
}

#[test]
fn a_backup_is_named_after_its_time() {
    assert_eq!(
        name(1_000_000_000),
        "canaveral-20010909T014640Z.canaveral-backup"
    );
}
