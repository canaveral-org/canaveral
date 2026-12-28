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
fn backups_from_a_clock_that_was_ahead_do_not_push_out_the_others() {
    let directory = tempfile::tempdir().unwrap();
    let now = 20 * DAY + DAY / 2;
    // More than are kept, hours ahead on the same day.
    let ahead: Vec<_> = (0..=RECENT as u64)
        .map(|step| write(directory.path(), INSTALLATION, now + 8 * 3600 - step * 900))
        .collect();
    let mut made = Vec::new();
    for step in 0..=RECENT as u64 {
        let at = now + step * 900;
        made.push(write(directory.path(), INSTALLATION, at));
        prune(directory.path(), INSTALLATION, at).unwrap();
        for (age, path) in made.iter().rev().enumerate() {
            assert_eq!(path.exists(), age < RECENT, "{step} {age}");
        }
    }
    for (index, path) in ahead.iter().enumerate() {
        assert_eq!(path.exists(), index < RECENT, "{index}");
    }
    // They go like any other once their time has passed.
    prune(directory.path(), INSTALLATION, now + 9 * DAY).unwrap();
    assert_eq!(list(directory.path(), INSTALLATION).unwrap().len(), RECENT);
    assert!(!made[1].exists());
}

#[test]
fn a_clock_that_is_behind_removes_no_good_backup() {
    let now = 120 * DAY + DAY / 2;
    let mut times: Vec<_> = (0..RECENT as u64).map(|step| now - step * 900).collect();
    times.extend((1..DAYS).map(|days| now - days * DAY));
    assert!(kept(&times, now).into_iter().all(|keep| keep));
    // The machine starts with an old time and makes one before it is set.
    for behind in [3 * DAY + 60, 90 * DAY] {
        let early = now - behind;
        let mut all = times.clone();
        all.push(early);
        all.sort_by(|a, b| b.cmp(a));
        let kept = kept(&all, early);
        for (at, keep) in all.iter().zip(kept) {
            assert!(keep, "{behind} {at}");
        }
    }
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
fn a_start_removes_what_a_crash_left_of_a_backup() {
    let directory = tempfile::tempdir().unwrap();
    let kept = write(directory.path(), INSTALLATION, 60);
    let image = directory.path().join(format!("{IMAGE}x"));
    fs::create_dir(&image).unwrap();
    fs::write(image.join("state.sqlite3"), b"not encrypted").unwrap();
    partial(directory.path(), PARTIAL).unwrap().keep().unwrap();
    let (_, fetching) = partial(directory.path(), FETCHED).unwrap().keep().unwrap();
    let left = || {
        let mut left: Vec<_> = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        left.sort();
        left
    };
    // The host role of the same machine cleans up after its own copies only,
    // and the other way round.
    remove_unfinished(directory.path(), &[IMAGE, PARTIAL]);
    assert_eq!(left(), [fetching, kept.clone()]);
    remove_unfinished(directory.path(), &[FETCHED]);
    assert_eq!(left(), [kept]);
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
fn a_backup_never_fills_the_disk() {
    let state = tempfile::tempdir().unwrap();
    let store = state.path().join(STORE);
    fs::create_dir(store.parent().unwrap()).unwrap();
    fs::write(&store, [0; 5000]).unwrap();
    assert_eq!(store_size(state.path()).unwrap(), 5000);
    // What is written but not yet moved into the store counts too.
    fs::write(store.with_extension("sqlite3-wal"), [0; 300]).unwrap();
    assert_eq!(store_size(state.path()).unwrap(), 5300);
    assert!(free(state.path()).unwrap() > 0);

    let needed = 2_000_000_000 + LEFT_FREE;
    assert_eq!(refuse_without_room(2_000_000_000, needed), Ok(()));
    assert_eq!(
        refuse_without_room(2_000_000_000, needed - 1),
        Err(
            "a backup needs 2269 MB of free disk space and there are 2268 MB; free some space"
                .into()
        )
    );
}

#[test]
fn a_backup_is_named_after_its_time() {
    assert_eq!(
        name(1_000_000_000),
        "canaveral-20010909T014640Z.canaveral-backup"
    );
}
