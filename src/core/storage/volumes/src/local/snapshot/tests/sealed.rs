//! Copies of a snapshot on another machine.
use super::*;

const KEY: CopyKey = [9; 32];

/// The machine with the snapshot, and one that never had the volume.
struct Machines {
    _dirs: [tempfile::TempDir; 2],
    source: Snapshots,
    before: Vec<u8>,
    engine: LocalVolumes,
    keeper: Snapshots,
}

fn machines() -> Machines {
    let (dir, engine, source) = filled();
    create(&engine, &source, 1).unwrap();
    let before = content(&engine, id(1));
    let (away, engine) = fixture_with(LIMITS);
    let keeper = Snapshots::open(&engine.root.path, LIMITS).unwrap();
    Machines {
        _dirs: [dir, away],
        source,
        before,
        engine,
        keeper,
    }
}

impl Machines {
    fn sent(&self, from: u64) -> (Vec<u8>, u64) {
        let sealed = self.source.seal(number(1), &KEY).unwrap();
        let mut bytes = Vec::new();
        sealed.send(from, &mut bytes, &RUN).unwrap();
        (bytes, sealed.length())
    }

    /// What one connection does, which can break after some bytes.
    fn exchange(&self, breaks_after: usize) -> Result<()> {
        let length = self.source.seal(number(1), &KEY).unwrap().length();
        let from = self.keeper.progress(number(1), length)?;
        let (bytes, _) = self.sent(from);
        let mut arrived = &bytes[..bytes.len().min(breaks_after)];
        self.keeper.receive(number(1), length, &mut arrived, &RUN)
    }

    fn restored(&self) -> Result<Snapshot> {
        let target = self.engine.restore_target(other(2), NO)?;
        self.keeper.restore_copy(number(1), &KEY, &target, &RUN)
    }

    fn stored(&self) -> File {
        self.keeper.copy_file("copy-", number(1)).unwrap().unwrap()
    }
}

fn damaged<T: std::fmt::Debug>(result: Result<T>) {
    assert!(matches!(result, Err(SnapshotError::Damaged)), "{result:?}");
}

#[test]
fn a_copy_on_another_machine_fills_a_volume_after_the_first_machine_is_gone() {
    let m = machines();
    m.exchange(usize::MAX).unwrap();
    let snapshot = m.source.read(number(1)).unwrap();
    let (bytes, length) = m.sent(0);
    let whole = Progress {
        received: length,
        length,
    };
    assert_eq!(m.keeper.copies().unwrap(), [(number(1), whole)]);
    assert_eq!(bytes.len() as u64, length);
    // Only what it holds is sent, and a hole of a whole chunk is not.
    assert!(length < SIZE - CHUNK + 4096, "{length}");
    let kept = std::fs::read(
        m.keeper
            .directory
            .path
            .join(format!("copy-{}", number(1).0)),
    );
    assert!(kept.unwrap() == bytes);
    // The other machine cannot read the data, nor what the node noted on it.
    for known in [
        &b"start"[..],
        b"\x07\x07\x07\x07\x07\x07\x07\x07",
        b"kept",
        b"logical",
    ] {
        assert!(!bytes.windows(known.len()).any(|part| part == known));
    }

    let Machines {
        _dirs: [first, _second],
        source,
        before,
        engine,
        keeper,
    } = m;
    drop((source, first));
    assert_eq!(keeper.check_copy(number(1), &KEY, &RUN).unwrap(), snapshot);
    damaged(keeper.check_copy(number(1), &[8; 32], &RUN));
    made(&engine, 2, other(2), SIZE);
    let target = engine.restore_target(other(2), NO).unwrap();
    keeper.restore_copy(number(1), &KEY, &target, &RUN).unwrap();
    drop(target);
    assert!(content(&engine, other(2)) == before);
    let filled = disk(&engine, other(2));
    assert_eq!(origin(&filled).unwrap(), Some(id(1).copy));

    assert!(keeper.delete_copy(number(1)).unwrap());
    assert!(!keeper.delete_copy(number(1)).unwrap());
    assert_eq!(left_behind(&keeper), 0);
}

#[test]
fn sending_goes_on_where_it_stopped() {
    let m = machines();
    let (bytes, length) = m.sent(0);
    let chunk = CHUNK as usize;
    for at in [1, 59, 60, 61, 500, chunk, chunk + 700, bytes.len() - 1] {
        let broken = m.exchange(at);
        assert!(
            matches!(broken, Err(SnapshotError::Volume(_))),
            "{broken:?}"
        );
        let received = m.keeper.progress(number(1), length).unwrap();
        assert_eq!(received, at as u64);
        assert!(m.sent(received).0 == bytes[at..]);
        // Half a copy is not one.
        let early = m.keeper.check_copy(number(1), &KEY, &RUN);
        assert!(matches!(early, Err(SnapshotError::Missing)), "{early:?}");
        m.exchange(usize::MAX).unwrap();
        m.keeper.check_copy(number(1), &KEY, &RUN).unwrap();
        // A lost answer asks for it again.
        m.exchange(0).unwrap();
        m.keeper.delete_copy(number(1)).unwrap();
    }
    // Another key makes a copy that does not fit behind what is there.
    m.exchange(chunk).unwrap_err();
    let other = m.source.seal(number(1), &[8; 32]).unwrap();
    let mut rest = Vec::new();
    other.send(chunk as u64, &mut rest, &RUN).unwrap();
    m.keeper
        .receive(number(1), length, &mut &rest[..], &RUN)
        .unwrap();
    damaged(m.keeper.check_copy(number(1), &KEY, &RUN));
    damaged(m.keeper.check_copy(number(1), &[8; 32], &RUN));
}

#[test]
fn an_interruption_at_any_step_of_a_copy_is_made_good() {
    let mut finished = false;
    for cut in 0..16 {
        let mut m = machines();
        m.keeper.cut.set(Some(cut));
        finished = m.exchange(usize::MAX).is_ok();
        // The process starts again.
        m.keeper = Snapshots::open(&m.engine.root.path, LIMITS).unwrap();
        m.exchange(usize::MAX).unwrap();
        assert_eq!(left_behind(&m.keeper), 1);
        made(&m.engine, 2, other(2), SIZE);
        m.keeper.cut.set(Some(cut));
        let filled = m.restored().is_ok();
        m.keeper = Snapshots::open(&m.engine.root.path, LIMITS).unwrap();
        m.restored().unwrap();
        assert!(content(&m.engine, other(2)) == m.before);
        finished &= filled;
        if finished {
            assert!(cut > 3, "the steps were not cut");
            break;
        }
    }
    assert!(finished);
}

#[test]
fn a_changed_copy_never_fills_a_volume() {
    let m = machines();
    m.exchange(usize::MAX).unwrap();
    made(&m.engine, 2, other(2), SIZE);
    let (file, (bytes, length)) = (m.stored(), m.sent(0));
    let refused = || {
        damaged(m.keeper.check_copy(number(1), &KEY, &RUN));
        damaged(m.restored());
    };
    let chunk = CHUNK + 16;
    // The first two chunks are full ones and the last is short.
    let first = length - (SIZE % CHUNK + 16) - 2 * chunk;
    for at in [0, 9, 30, 57, 70, first, first + chunk, length - 1] {
        let byte = bytes[at as usize];
        file.write_all_at(&[byte ^ 1], at).unwrap();
        refused();
        file.write_all_at(&[byte], at).unwrap();
    }
    let at = |start: u64| &bytes[start as usize..][..chunk as usize];
    file.write_all_at(at(first + chunk), first).unwrap();
    file.write_all_at(at(first), first + chunk).unwrap();
    refused();
    file.write_all_at(&bytes, 0).unwrap();
    for other_length in [0, 60, first, length - 1, length + 1] {
        file.set_len(other_length).unwrap();
        refused();
    }
    file.set_len(length).unwrap();
    file.write_all_at(&bytes, 0).unwrap();
    m.restored().unwrap();
    assert!(content(&m.engine, other(2)) == m.before);

    // A copy of another snapshot does not take its name.
    let from = m
        .keeper
        .directory
        .path
        .join(format!("copy-{}", number(1).0));
    std::fs::rename(
        from,
        m.keeper
            .directory
            .path
            .join(format!("copy-{}", number(2).0)),
    )
    .unwrap();
    damaged(m.keeper.check_copy(number(2), &KEY, &RUN));
}

#[test]
fn a_damaged_snapshot_is_never_sent() {
    let m = machines();
    let folder = m.source.folder(number(1)).unwrap();
    let file = folder.open_file(DISK, OFlags::RDWR).unwrap();
    file.write_all_at(b"X", 2).unwrap();
    let sealed = m.source.seal(number(1), &KEY).unwrap();
    let mut bytes = Vec::new();
    damaged(sealed.send(0, &mut bytes, &RUN));
    assert!((bytes.len() as u64) < CHUNK);
}

#[test]
fn a_full_machine_keeps_nothing_of_a_copy() {
    let limits = Limits {
        max_logical_bytes: 1 << 43,
        ..LIMITS
    };
    let m = machines();
    let (bytes, length) = m.sent(0);
    let (_dir, engine) = fixture_with(limits);
    // More than the test disk has free, although it uses nothing yet.
    made(&engine, 2, other(2), 1 << 43);
    let keeper = Snapshots::open(&engine.root.path, limits).unwrap();
    let refused = keeper.receive(number(1), length, &mut &bytes[..], &RUN);
    assert!(
        matches!(refused, Err(SnapshotError::NoRoom { needed, available: 0 }) if needed == length),
        "{refused:?}"
    );
    assert_eq!(left_behind(&keeper), 0);
}

/// What is stored on other machines has to stay readable.
#[test]
fn sealed_golden() {
    let m = machines();
    let (mut snapshot, disk, digests) = m.source.open_snapshot(number(1)).unwrap();
    snapshot.source = id(1);
    (snapshot.elapsed_ms, snapshot.charged, snapshot.cloned) = (5, 4096, false);
    snapshot.attributes = BTreeMap::from([("user.note".into(), b"kept".to_vec())]);
    let sealed = SealedSource::new(&KEY, (snapshot, disk, digests)).unwrap();
    let mut bytes = Vec::new();
    sealed.send(0, &mut bytes, &RUN).unwrap();
    let digest = Sha256::digest(&bytes);
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(
        (bytes.len(), &digest[..]),
        (
            8_397_596,
            "090c382de1108cc2ba925ad8865001b5fe048f678ae41d865202f6ca047a11e3"
        )
    );
}
