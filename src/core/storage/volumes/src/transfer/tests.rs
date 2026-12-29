use super::*;
use crate::disk::Hook;
use crate::{
    Confinement, ConsumerId, CopyId, Exposure, Limits, Outcome, Request, VolumeId, VolumeState,
};
use std::cell::Cell;
use std::net::Shutdown;
use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::rc::Rc;

const LIMITS: Limits = Limits {
    max_volumes: 8,
    max_receipts: 64,
    max_logical_bytes: 64 * 1024 * 1024,
};
const NO: &Floors = &Floors::unplaced();
const BLOCK: usize = 4096;
const BLOCKS: usize = 8;
static RUN: AtomicBool = AtomicBool::new(false);

fn sequence(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

/// Copy `copy` of the one volume these tests move.
struct Side {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    engine: LocalVolumes,
    copy: u128,
}

impl Side {
    fn new(copy: u128) -> Self {
        #[cfg(target_os = "linux")]
        let dir = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        #[cfg(target_os = "macos")]
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let side = Self {
            engine: LocalVolumes::open(&path, LIMITS, NO).unwrap(),
            _dir: dir,
            path,
            copy,
        };
        let size = (BLOCKS * BLOCK) as u64;
        let provisioned = side.engine.provision(side.request(1, 1), size, NO).unwrap();
        assert!(matches!(provisioned, Outcome::Provisioned(..)));
        side
    }

    fn id(&self, epoch: u64) -> Identity {
        Identity {
            volume: VolumeId::try_from(Uuid::from_u128(1)).unwrap(),
            copy: CopyId::try_from(Uuid::from_u128(self.copy)).unwrap(),
            generation: sequence(1),
            epoch: sequence(epoch),
            consumer: ConsumerId::try_from(Uuid::from_u128(10 + u128::from(epoch))).unwrap(),
        }
    }

    fn request(&self, operation: u64, epoch: u64) -> Request {
        Request {
            operation: sequence(operation),
            identity: self.id(epoch),
        }
    }

    /// Attach at `epoch`, write some blocks and detach again.
    fn write(&self, epoch: u64, blocks: &[(usize, u8)]) {
        let sealed = Exposure::Descriptor(Confinement::OtherUser);
        let request = self.request(epoch * 2, epoch);
        let mut attachment = self
            .engine
            .attach(request, sealed, NO)
            .unwrap()
            .attachment
            .unwrap();
        let disk = File::from(attachment.disk().unwrap().try_clone_to_owned().unwrap());
        for (block, byte) in blocks {
            disk.write_all_at(&[*byte; BLOCK], (block * BLOCK) as u64)
                .unwrap();
        }
        drop(disk);
        let request = self.request(epoch * 2 + 1, epoch);
        let outcome = self
            .engine
            .detach(request, Some(&mut attachment), None, NO)
            .unwrap();
        assert!(matches!(outcome, Outcome::Detached(_)));
    }

    fn source(&self, epoch: u64, pass: Pass) -> CopySource {
        let mut source = self
            .engine
            .read_copy(self.id(epoch), pass, NO)
            .unwrap()
            .unwrap();
        source.block = BLOCK;
        source
    }

    fn target(&self, pass: Pass) -> CopyTarget {
        let filled = self.engine.fill_copy(self.id(1), pass, NO).unwrap();
        let mut target = filled.unwrap();
        target.block = BLOCK;
        target
    }

    fn state(&self) -> VolumeState {
        self.engine.recover(NO).unwrap()[0].state
    }
}

fn bytes(disk: &File) -> Vec<u8> {
    let mut bytes = vec![0; BLOCKS * BLOCK];
    disk.read_exact_at(&mut bytes, 0).unwrap();
    bytes
}

/// A stream that loses its connection once `left` more bytes were written.
struct Cut<'a> {
    stream: &'a UnixStream,
    left: Cell<Option<usize>>,
}

impl Write for &Cut<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut stream = self.stream;
        let Some(left) = self.left.get() else {
            return stream.write(bytes);
        };
        if left == 0 {
            let _ = stream.shutdown(Shutdown::Both);
            return Err(io::ErrorKind::ConnectionReset.into());
        }
        let count = stream.write(&bytes[..bytes.len().min(left)])?;
        self.left.set(Some(left - count));
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Ends = (Result<Copied, Error>, Result<(CopyTarget, Copied), Error>);

/// Run one exchange. `cut` ends the source's half after that many bytes.
fn exchange(source: &CopySource, target: CopyTarget, cut: Option<usize>) -> Ends {
    let (near, far) = UnixStream::pair().unwrap();
    std::thread::scope(|scope| {
        let served = scope.spawn(move || {
            let cut = Cut {
                stream: &near,
                left: Cell::new(cut),
            };
            let served = source.serve(&near, &cut, Some(Uuid::from_u128(77)), &RUN);
            if served.is_err() {
                let _ = near.shutdown(Shutdown::Both);
            }
            served
        });
        let close = || {
            let _ = far.shutdown(Shutdown::Both);
        };
        let fetched = target.fetch(&far, &far, &RUN, close);
        (served.join().unwrap(), fetched)
    })
}

#[test]
fn a_second_pass_sends_only_what_changed_since_the_first() {
    let (old, new) = (Side::new(2), Side::new(3));
    old.write(2, &[(0, 1), (3, 2), (7, 3)]);
    let source = old.source(2, Pass::Live);
    let (served, fetched) = exchange(&source, new.target(Pass::Live), None);
    let (target, first) = fetched.unwrap();
    assert_eq!(first, served.unwrap());
    assert_eq!(first.sent, 3 * BLOCK as u64);
    assert_eq!(first.origin, Some(Uuid::from_u128(77)));
    assert_eq!(bytes(target.disk()), bytes(source.disk()));
    drop((source, target));

    // One block changes, one becomes zeros and the rest stays.
    old.write(3, &[(3, 9), (7, 0)]);
    let source = old.source(3, Pass::Final);
    let (served, fetched) = exchange(&source, new.target(Pass::Final), None);
    let (target, second) = fetched.unwrap();
    assert_eq!(second, served.unwrap());
    assert_eq!(second.sent, BLOCK as u64);
    assert_ne!(second.digest, first.digest);
    assert_eq!(bytes(target.disk()), bytes(source.disk()));
    // The zeros keep the space that is reserved for the volume.
    #[cfg(target_os = "linux")]
    {
        drop(target);
        let usage = new.engine.recover(NO).unwrap()[0].usage.unwrap();
        assert!(usage.allocated >= usage.logical, "{usage:?}");
    }
}

#[test]
fn an_exchange_cut_at_any_byte_is_no_copy_and_can_be_continued() {
    let old = Side::new(2);
    old.write(2, &[(0, 1), (2, 2), (5, 3)]);
    let source = old.source(2, Pass::Final);
    let before = bytes(source.disk());
    // Header and origin, a kind per block, hash and data of three blocks,
    // and the digest.
    let whole = HEADER + 16 + BLOCKS + 3 * (32 + BLOCK) + 32;
    let mut cuts: Vec<_> = (0..whole).step_by(509).collect();
    cuts.extend([
        1,
        HEADER,
        HEADER + 15,
        HEADER + 16,
        HEADER + 17,
        whole - 33,
        whole - 32,
        whole - 1,
    ]);
    for cut in cuts {
        let new = Side::new(3);
        let (served, fetched) = exchange(&source, new.target(Pass::Final), Some(cut));
        assert!(served.is_err() && fetched.is_err(), "cut at {cut}");
        assert_eq!(bytes(source.disk()), before);
        assert_eq!(new.state(), VolumeState::Ready);
        // As after a restart: nothing but the disk remains.
        let (served, fetched) = exchange(&source, new.target(Pass::Final), None);
        let (target, copied) = fetched.unwrap();
        assert_eq!(copied, served.unwrap());
        assert_eq!(bytes(target.disk()), before, "cut at {cut}");
    }
}

#[test]
fn a_copy_that_had_a_writer_is_never_filled() {
    let side = Side::new(2);
    let refused = |epoch| {
        let filled = side.engine.fill_copy(side.id(epoch), Pass::Final, NO);
        filled.unwrap().err()
    };
    let target = side.target(Pass::Final);
    // The lock keeps a writer out while the copy is filled.
    assert_eq!(refused(1), Some(Refusal::Busy));
    drop(target);
    side.write(2, &[(0, 1)]);
    for epoch in [2, 3] {
        assert_eq!(refused(epoch), Some(Refusal::NotDetached));
    }
}

/// Between the check for a writer and the lock on the data, another process
/// asks for the disk. It must not get it, or its writes would be lost.
#[test]
fn no_writer_slips_in_before_the_data_is_locked() {
    for fill in [true, false] {
        let side = Side::new(2);
        let other = LocalVolumes::open(&side.path, LIMITS, NO).unwrap();
        let (request, asked) = (side.request(2, 2), Rc::new(Cell::new(None)));
        let answer = asked.clone();
        side.engine.root.on(Hook::BeforeTransferLock, move || {
            let sealed = Exposure::Descriptor(Confinement::OtherUser);
            let attached = other.attach(request, sealed, NO);
            answer.set(Some(matches!(attached, Err(Error::Busy))));
        });
        if fill {
            side.target(Pass::Final);
        } else {
            side.source(1, Pass::Final);
        }
        assert_eq!(asked.get(), Some(true), "fill: {fill}");
        // The writer gets the disk at its next attempt.
        side.write(2, &[(0, 1)]);
    }
}

#[test]
fn a_final_pass_needs_a_volume_that_is_and_stays_detached() {
    let (old, new) = (Side::new(2), Side::new(3));
    let sealed = Exposure::Descriptor(Confinement::OtherUser);
    let reply = old.engine.attach(old.request(2, 2), sealed, NO).unwrap();
    let mut attachment = reply.attachment.unwrap();
    assert_eq!(
        old.engine
            .read_copy(old.id(2), Pass::Final, NO)
            .unwrap()
            .err(),
        Some(Refusal::NotDetached)
    );
    old.source(2, Pass::Live);
    let request = old.request(3, 2);
    old.engine
        .detach(request, Some(&mut attachment), None, NO)
        .unwrap();

    // A writer that came and went since the pass began is found at its end.
    let source = old.source(2, Pass::Final);
    old.write(3, &[(4, 4)]);
    let (served, fetched) = exchange(&source, new.target(Pass::Final), None);
    assert!(matches!(served, Err(Error::Busy)));
    assert!(fetched.is_err());

    // So is one that grew.
    let source = old.source(3, Pass::Final);
    let size = ((BLOCKS + 1) * BLOCK) as u64;
    let grown = old.engine.grow(old.request(8, 3), size, NO).unwrap();
    assert!(matches!(grown, Outcome::Grown(..)));
    let (served, fetched) = exchange(&source, new.target(Pass::Final), None);
    assert!(matches!(served, Err(Error::Busy)));
    assert!(fetched.is_err());
}

#[test]
fn a_live_copy_is_never_taken_for_a_final_one() {
    let (old, new) = (Side::new(2), Side::new(3));
    old.write(2, &[(0, 1)]);
    let copy = |pass| {
        let (served, fetched) = exchange(&old.source(2, pass), new.target(pass), None);
        let (_, copied) = fetched.unwrap();
        assert_eq!((copied, copied.pass), (served.unwrap(), pass));
        copied.digest
    };
    // The same content, and still not the same result.
    assert_ne!(copy(Pass::Live), copy(Pass::Final));
    for (offered, wanted) in [(Pass::Live, Pass::Final), (Pass::Final, Pass::Live)] {
        let source = old.source(2, offered);
        let (_, fetched) = exchange(&source, new.target(wanted), None);
        let error = fetched.unwrap_err().to_string();
        assert_eq!(error, "volume copy source does not match");
    }
}

#[test]
fn a_stale_or_unknown_copy_is_not_transferred() {
    let side = Side::new(2);
    side.write(3, &[(0, 1)]);
    let read = |id| side.engine.read_copy(id, Pass::Live, NO).unwrap().err();
    assert_eq!(read(side.id(2)), Some(Refusal::Stale));
    let unknown = Identity {
        copy: CopyId::try_from(Uuid::from_u128(9)).unwrap(),
        ..side.id(3)
    };
    assert_eq!(read(unknown), Some(Refusal::Missing));
}

/// Answer a target by hand.
fn reply_with(target: CopyTarget, reply: &[u8]) -> Error {
    let (near, far) = UnixStream::pair().unwrap();
    (&near).write_all(reply).unwrap();
    let close = || {
        let _ = far.shutdown(Shutdown::Both);
    };
    target.fetch(&far, &far, &RUN, close).unwrap_err()
}

#[test]
fn a_damaged_or_different_source_is_refused() {
    let new = Side::new(3);
    let size = (BLOCKS * BLOCK) as u64;
    let header = |size| header(Pass::Final, BLOCK, size);
    let message = |reply: &[u8]| reply_with(new.target(Pass::Final), reply).to_string();
    let other_size = [&header(size + 4096)[..], &[0; 16]].concat();
    assert_eq!(message(&other_size), "volume copy source does not match");
    let start = [&header(size)[..], &[0; 16]].concat();
    let damaged = [&start[..], &[DATA], &[1; 32], &[5; BLOCK]].concat();
    assert_eq!(message(&damaged), "volume copy block is damaged");
    let kept = bytes(new.target(Pass::Final).disk());
    assert_eq!(kept, vec![0; BLOCKS * BLOCK]);
    let wrong_sum = [&start[..], &[SAME; BLOCKS], &[1; 32]].concat();
    assert_eq!(message(&wrong_sum), "volume copy checksum does not match");
}

#[test]
fn a_stopped_exchange_ends_without_a_copy() {
    let new = Side::new(3);
    let target = new.target(Pass::Final);
    let (near, far) = UnixStream::pair().unwrap();
    let close = || {
        let _ = far.shutdown(Shutdown::Both);
    };
    let stopped = target.fetch(&far, &far, &AtomicBool::new(true), close);
    assert!(stopped.is_err());
    drop(near);
}
