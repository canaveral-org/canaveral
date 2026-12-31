use super::{
    super::{
        RECENT,
        tests::{INSTALLATION, write, write_content},
    },
    *,
};
use std::{cell::Cell, fs, os::unix::fs::PermissionsExt};

const CONTROL: Uuid = Uuid::from_u128(10);
const WORKER: Uuid = Uuid::from_u128(11);

struct Machines {
    control: tempfile::TempDir,
    worker: tempfile::TempDir,
    copies: Copies,
}

impl Machines {
    fn new() -> Self {
        let control = tempfile::tempdir().unwrap();
        fs::create_dir(control.path().join(DIRECTORY)).unwrap();
        Self {
            copies: Copies::new(
                control.path(),
                Identity {
                    installation_id: INSTALLATION,
                    node_id: CONTROL,
                },
            ),
            control,
            worker: tempfile::tempdir().unwrap(),
        }
    }

    fn made(&self) -> PathBuf {
        self.control.path().join(DIRECTORY)
    }

    fn kept(&self) -> PathBuf {
        self.worker.path().join(DIRECTORY)
    }

    async fn fetch(
        &self,
        contact: impl AsyncFn(Request) -> Result<Option<(Part, Vec<u8>)>, Failure>,
    ) -> Result<bool, Problem> {
        fetch(&self.kept(), INSTALLATION, &contact).await
    }

    async fn answer(&self, request: Request) -> Result<Option<(Part, Vec<u8>)>, Failure> {
        Ok(self.copies.part(WORKER, request).unwrap())
    }

    /// Every file on the worker, also an unfinished one.
    fn files(&self) -> usize {
        fs::read_dir(self.kept()).unwrap().count()
    }
}

#[tokio::test(start_paused = true)]
async fn a_machine_keeps_a_whole_copy_and_says_so() {
    let machines = Machines::new();
    let ask = async |request| machines.answer(request).await;
    assert!(!machines.fetch(ask).await.unwrap());
    let content: Vec<_> = (0..PART_BYTES * 5 / 2).map(|at| (at % 251) as u8).collect();
    let now = crate::node_enrolment::now();
    write(&machines.made(), INSTALLATION, now - 60);
    let newest = write_content(&machines.made(), INSTALLATION, now, &content);

    let asked = Cell::new(0);
    let busy_once = async |request| {
        asked.set(asked.get() + 1);
        match asked.get() {
            2 => Err(Failure::Api(ErrorCode::RateLimited)),
            _ => machines.answer(request).await,
        }
    };
    assert!(machines.fetch(busy_once).await.unwrap());
    assert_eq!(asked.get(), 4);
    let kept = machines.kept().join(name(now));
    assert_eq!(fs::read(kept).unwrap(), fs::read(newest).unwrap());
    assert_eq!(machines.files(), 1);

    // The control node learns it from the next question, but not from its
    // own host role, which looks at the same disk.
    let held = Request {
        held: vec![now, now - 60],
        next: None,
    };
    assert_eq!(machines.copies.part(CONTROL, held).unwrap(), None);
    assert_eq!(
        machines.copies.part(CONTROL, Request::default()).unwrap(),
        None
    );
    assert_eq!(machines.copies.newest(), None);
    assert!(!machines.fetch(ask).await.unwrap());
    assert_eq!(machines.copies.newest(), Some(now));
    // A machine cannot have what was never made.
    let claim = Request {
        held: vec![now + 1],
        next: None,
    };
    machines.copies.part(WORKER, claim).unwrap();
    assert_eq!(machines.copies.newest(), Some(now));
}

#[tokio::test(start_paused = true)]
async fn a_backup_from_a_wrong_clock_does_not_stop_the_copies() {
    let machines = Machines::new();
    let ask = async |request| machines.answer(request).await;
    let now = crate::node_enrolment::now();
    // The control node's clock was hours ahead when it made a few, and this
    // machine has them.
    for directory in [machines.made(), machines.kept()] {
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        for step in 0..RECENT as u64 {
            write(&directory, INSTALLATION, now + 8 * 3600 - step * 900);
        }
    }
    assert!(!machines.fetch(ask).await.unwrap());
    assert_eq!(machines.copies.newest(), None);
    write(&machines.made(), INSTALLATION, now);
    assert!(machines.fetch(ask).await.unwrap());
    assert!(machines.kept().join(name(now)).exists());
    assert!(!machines.fetch(ask).await.unwrap());
    assert_eq!(machines.copies.newest(), Some(now));
}

#[tokio::test(start_paused = true)]
async fn an_unfinished_or_wrong_copy_is_not_kept() {
    let machines = Machines::new();
    let content = vec![7; PART_BYTES as usize * 2];
    let now = crate::node_enrolment::now();
    let made = write_content(&machines.made(), INSTALLATION, now, &content);
    let first = |request: &Request| request.next.is_none();

    // The connection ends, or the backup is removed, after the first part.
    let lost = async |request| match first(&request) {
        true => machines.answer(request).await,
        false => Err(Failure::Network),
    };
    let result = machines.fetch(lost).await;
    assert!(matches!(result, Err(Problem::CutOff)), "{result:?}");
    // One that comes back in time goes on where it was.
    let failures = Cell::new(0);
    let unsteady = async |request| match first(&request) || failures.get() == RETRIES {
        true => machines.answer(request).await,
        false => {
            failures.set(failures.get() + 1);
            Err(Failure::Network)
        }
    };
    assert!(machines.fetch(unsteady).await.unwrap());
    fs::remove_file(machines.kept().join(name(now))).unwrap();
    let removed = async |request| {
        if !first(&request) {
            fs::remove_file(&made).unwrap();
        }
        machines.answer(request).await
    };
    assert!(!machines.fetch(removed).await.unwrap());

    // It belongs to another installation.
    let other = write(&machines.made(), Uuid::from_u128(2), now);
    let bytes = fs::read(other).unwrap();
    let part = Part {
        created_at: now,
        size: bytes.len() as u64,
        length: bytes.len() as u64,
    };
    let result = machines
        .fetch(async |_| Ok(Some((part, bytes.clone()))))
        .await;
    assert!(matches!(result, Err(Problem::Contact)), "{result:?}");

    // It does not fit on the disk here.
    let huge = Part {
        size: 1 << 60,
        ..part
    };
    let result = machines
        .fetch(async |_| Ok(Some((huge, bytes.clone()))))
        .await;
    assert!(
        matches!(&result, Err(Problem::Here(error)) if error.to_string().contains("free some space")),
        "{result:?}"
    );
    assert_eq!(machines.files(), 0);
}
