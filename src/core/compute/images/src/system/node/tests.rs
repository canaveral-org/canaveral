use super::*;
use crate::qcow2::tests::{Cluster, build};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const DISK: u64 = 1 << 16;
const PROJECT: Uuid = Uuid::from_u128(1);
const OTHER: Uuid = Uuid::from_u128(2);
const VM: Uuid = Uuid::from_u128(11);

#[derive(Clone, Default)]
struct List(Arc<Mutex<BTreeMap<Uuid, Source>>>);

impl Sources for List {
    fn find(&self, _: Uuid, image: Uuid) -> Option<Source> {
        self.0.lock().unwrap().get(&image).cloned()
    }
}

/// Serves each file whole at `/<index>` and counts the requests.
async fn serve(files: Vec<Vec<u8>>) -> (String, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(Mutex::new(0));
    let requests = count.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = vec![0; 4096];
            let read = socket.read(&mut head).await.unwrap();
            let head = String::from_utf8_lossy(&head[..read]).into_owned();
            let index = head[5..].split(' ').next().unwrap().parse::<usize>();
            *requests.lock().unwrap() += 1;
            let Some(body) = files.get(index.unwrap()) else {
                let _ = socket
                    .write_all(b"HTTP/1.1 404 Missing\r\nContent-Length: 0\r\n\r\n")
                    .await;
                continue;
            };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = socket.write_all(&[head.as_bytes(), body].concat()).await;
        }
    });
    (url, count)
}

struct Fixture {
    temp: tempfile::TempDir,
    list: List,
    url: String,
    requests: Arc<Mutex<usize>>,
    files: Vec<Vec<u8>>,
}

impl Fixture {
    async fn new(files: Vec<Vec<u8>>) -> Self {
        let (url, requests) = serve(files.clone()).await;
        Self {
            temp: tempfile::tempdir().unwrap(),
            list: List::default(),
            url,
            requests,
            files,
        }
    }

    /// Adds file `index` under an ID, as a listed or a project's own image.
    fn add(&self, index: usize, project: Option<Uuid>, packing: Packing) -> Uuid {
        let image = Uuid::from_u128(100 + index as u128);
        let source = Source {
            project,
            url: format!("{}/{index}", self.url),
            checksum: Checksum::Sha256(Sha256::digest(&self.files[index]).into()),
            size: Some(self.files[index].len() as u64),
            packing,
            media: MediaKind::RawDisk,
        };
        self.list.0.lock().unwrap().insert(image, source);
        image
    }

    /// The files of this fixture come from this machine, also those of projects.
    fn open(&self, limits: Limits) -> NodeImages {
        let mut images = self.open_guarded(limits);
        Arc::get_mut(&mut images.0).unwrap().public_downloader = Downloader::new().unwrap();
        images
    }

    fn open_guarded(&self, limits: Limits) -> NodeImages {
        let root = self.temp.path().canonicalize().unwrap().join("images");
        NodeImages::open(&root, limits, 0, self.list.clone(), Handle::current()).unwrap()
    }

    fn requests(&self) -> usize {
        *self.requests.lock().unwrap()
    }
}

async fn settle(images: &NodeImages, project: Uuid, image: Uuid) -> ImageState {
    for _ in 0..2000 {
        match images.prepare(project, image, MediaKind::RawDisk) {
            state @ (ImageState::Ready | ImageState::Failed(_)) => return state,
            _ => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
    panic!("the image never settled");
}

fn hold(images: &NodeImages, image: Uuid, user: Uuid) -> Result<ImageFile, ImageProblem> {
    images.open(PROJECT, image, MediaKind::RawDisk, user)
}

fn plain(byte: u8) -> Vec<u8> {
    vec![byte; DISK as usize]
}

#[tokio::test]
async fn a_listed_image_is_fetched_once_and_shared_as_a_plain_disk() {
    let disk = plain(7);
    // Some filesystems only leave out long empty parts.
    let size = 1024 * DISK;
    let packed = build(size, &[Cluster::Packed(&disk)]);
    let fixture = Fixture::new(vec![packed]).await;
    let image = fixture.add(0, None, Packing::Qcow2);
    let images = fixture.open(Limits::default());
    assert_eq!(
        hold(&images, image, VM).unwrap_err(),
        ImageProblem::NotReady
    );
    let (one, two) = tokio::join!(
        settle(&images, PROJECT, image),
        settle(&images, OTHER, image)
    );
    assert_eq!((one, two), (ImageState::Ready, ImageState::Ready));
    assert_eq!(fixture.requests(), 1);

    let file = hold(&images, image, VM).unwrap();
    let bytes = fs::read(&file.path).unwrap();
    assert!(bytes[..DISK as usize] == disk && bytes[DISK as usize..].iter().all(|byte| *byte == 0));
    assert_eq!((file.size, bytes.len() as u64), (size, size));
    let other = images
        .open(OTHER, image, MediaKind::RawDisk, Uuid::from_u128(12))
        .unwrap();
    assert_eq!(other.path, file.path);
    assert_eq!(
        images.prepare(PROJECT, image, MediaKind::Kernel),
        ImageState::Failed(ImageProblem::WrongKind)
    );
    let [row] = &images.stored().unwrap()[..] else {
        panic!("one image is stored");
    };
    assert_eq!((row.size, row.users.len()), (size, 2));
    assert!(row.used >= DISK && row.used < size / 2, "{}", row.used);
    assert_eq!(fs::read_dir(images.partial(LISTED)).unwrap().count(), 0);
}

#[tokio::test]
async fn an_image_in_use_stays_across_a_restart_and_goes_when_unused() {
    let fixture = Fixture::new(vec![plain(1)]).await;
    let image = fixture.add(0, None, Packing::Plain);
    let images = fixture.open(Limits::default());
    assert_eq!(settle(&images, PROJECT, image).await, ImageState::Ready);
    drop(hold(&images, image, VM).unwrap());
    // Opening again for the same machine is one hold.
    drop(hold(&images, image, VM).unwrap());
    drop(images);

    let images = fixture.open(Limits::default());
    assert_eq!(settle(&images, PROJECT, image).await, ImageState::Ready);
    assert_eq!(fixture.requests(), 1, "a restart does not download again");
    let checksum = images.stored().unwrap()[0].checksum;
    assert_eq!(
        images.remove(None, checksum),
        Err(ImageProblem::Storage(Error::Pinned))
    );
    assert_eq!(images.remove_unused(Duration::ZERO), Ok(0));

    images.release(PROJECT, image, VM).unwrap();
    images.release(PROJECT, image, VM).unwrap();
    let abandoned = format!("sha256-{}.part", "a1".repeat(32));
    let folder = images.partial(PROJECT);
    fs::create_dir(&folder).unwrap();
    let abandoned = folder.join(abandoned);
    fs::write(&abandoned, b"half").unwrap();
    assert_eq!(images.remove_unused(Duration::from_secs(3600)), Ok(0));
    assert!(abandoned.exists());
    assert_eq!(images.remove_unused(Duration::ZERO), Ok(1));
    assert!(!abandoned.exists());
    assert_eq!(images.stored(), Ok(vec![]));
    assert_eq!(settle(&images, PROJECT, image).await, ImageState::Ready);
    assert_eq!(fixture.requests(), 2);
}

#[tokio::test]
async fn an_own_image_is_invisible_to_other_projects() {
    let fixture = Fixture::new(vec![plain(1)]).await;
    let image = fixture.add(0, Some(PROJECT), Packing::Plain);
    let images = fixture.open(Limits::default());
    assert_eq!(settle(&images, PROJECT, image).await, ImageState::Ready);
    assert_eq!(
        images.prepare(OTHER, image, MediaKind::RawDisk),
        ImageState::Failed(ImageProblem::Unknown)
    );
    assert_eq!(
        images
            .open(OTHER, image, MediaKind::RawDisk, VM)
            .unwrap_err(),
        ImageProblem::Unknown
    );
    drop(hold(&images, image, VM).unwrap());
    assert_eq!(images.release(OTHER, image, VM), Err(ImageProblem::Unknown));
    assert_eq!(images.stored().unwrap()[0].users.len(), 1);
}

/// Redirects go through the same check, see the tests of the download.
#[tokio::test]
async fn an_own_image_never_comes_from_this_machine_or_its_network() {
    let fixture = Fixture::new(vec![plain(1), plain(2)]).await;
    let listed = fixture.add(0, None, Packing::Plain);
    let own = fixture.add(1, Some(PROJECT), Packing::Plain);
    let by_name = Uuid::from_u128(200);
    let mut source = fixture.list.0.lock().unwrap()[&own].clone();
    source.url = source.url.replace("127.0.0.1", "localhost");
    source.checksum = Checksum::Sha256([9; 32]);
    fixture.list.0.lock().unwrap().insert(by_name, source);
    let images = fixture.open_guarded(Limits::default());
    for image in [own, by_name] {
        assert_eq!(
            settle(&images, PROJECT, image).await,
            ImageState::Failed(ImageProblem::Download(DownloadError::AddressNotAllowed))
        );
    }
    assert_eq!(fixture.requests(), 0);
    assert_eq!(settle(&images, PROJECT, listed).await, ImageState::Ready);
}

#[test]
fn a_project_id_counts_only_within_its_organisation() {
    let scopes = [(1, 5), (2, 5), (5, 1), (1, 6)]
        .map(|(organisation, project)| {
            project_scope(Uuid::from_u128(organisation), Uuid::from_u128(project))
        })
        .into_iter()
        .collect::<BTreeSet<_>>();
    assert_eq!(scopes.len(), 4);
    assert!(!scopes.contains(&LISTED));
    // The files of a node are named after it, so a later release needs the same.
    assert_eq!(
        project_scope(Uuid::from_u128(1), Uuid::from_u128(5)).to_string(),
        "fe26ab47-d8f3-8cbb-b2e3-23c23eca255f"
    );
}

#[tokio::test]
async fn a_new_image_takes_the_room_of_unused_ones_only() {
    let fixture = Fixture::new(vec![plain(1), plain(2), plain(3)]).await;
    let [first, second, third] = [0, 1, 2].map(|index| fixture.add(index, None, Packing::Plain));
    let mut limits = Limits {
        total_bytes: 2 * DISK,
        ..Limits::default()
    };
    limits.per_project.total_bytes = 2 * DISK;
    let images = fixture.open(limits);
    for image in [first, second] {
        assert_eq!(settle(&images, PROJECT, image).await, ImageState::Ready);
        drop(hold(&images, image, VM).unwrap());
    }
    assert_eq!(
        settle(&images, PROJECT, third).await,
        ImageState::Failed(ImageProblem::Storage(Error::Quota))
    );
    images.release(PROJECT, second, VM).unwrap();
    images.0.jobs.lock().unwrap().clear();
    assert_eq!(settle(&images, PROJECT, third).await, ImageState::Ready);
    assert!(hold(&images, first, VM).is_ok());
    assert_eq!(
        hold(&images, second, VM).unwrap_err(),
        ImageProblem::NotReady
    );
}

#[tokio::test]
async fn an_unusable_file_says_why_and_is_not_fetched_in_a_loop() {
    let mut linked = build(DISK, &[Cluster::Absent]);
    linked[8..16].copy_from_slice(&4096_u64.to_be_bytes());
    let fixture = Fixture::new(vec![linked, build(DISK, &[Cluster::Zero])]).await;
    let images = fixture.open(Limits::default());
    let linked = fixture.add(0, None, Packing::Qcow2);
    let mislabelled = fixture.add(1, None, Packing::Plain);
    for (image, reason) in [
        (linked, "it depends on another file"),
        (
            mislabelled,
            "it is a qcow2 file, but was added as a plain disk",
        ),
    ] {
        let failed = ImageState::Failed(ImageProblem::Unusable(reason));
        assert_eq!(settle(&images, PROJECT, image).await, failed);
        assert_eq!(settle(&images, PROJECT, image).await, failed);
    }
    assert_eq!(fixture.requests(), 2);
}

/// An address that takes every connection and never answers.
async fn silence() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/0", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    url
}

#[tokio::test]
async fn a_checksum_gives_a_project_nothing_of_another_project() {
    // The project's file is complete, but was added as the wrong kind.
    let fixture = Fixture::new(vec![build(DISK, &[Cluster::Zero])]).await;
    let images = fixture.open(Limits::default());
    let own = fixture.add(0, Some(PROJECT), Packing::Plain);
    assert!(matches!(
        settle(&images, PROJECT, own).await,
        ImageState::Failed(ImageProblem::Unusable(_))
    ));

    let guess = Uuid::from_u128(200);
    let source = Source {
        project: Some(OTHER),
        url: format!("{}/999", fixture.url),
        packing: Packing::Qcow2,
        ..fixture.list.0.lock().unwrap()[&own].clone()
    };
    fixture.list.0.lock().unwrap().insert(guess, source);
    assert_eq!(
        settle(&images, OTHER, guess).await,
        ImageState::Failed(ImageProblem::Download(DownloadError::Refused {
            status: 404
        }))
    );
}

#[tokio::test]
async fn a_slow_server_of_one_project_holds_up_nobody_else() {
    let fixture = Fixture::new(vec![plain(1), plain(2)]).await;
    let images = fixture.open(Limits::default());
    let listed = fixture.add(0, None, Packing::Plain);
    let other = fixture.add(1, Some(OTHER), Packing::Plain);
    let url = silence().await;
    // The first has the checksum of the listed image.
    for (index, image) in [(0, 200), (1, 201), (1, 202)] {
        let mut source = fixture.list.0.lock().unwrap()[&[listed, other][index]].clone();
        (source.project, source.url) = (Some(PROJECT), url.clone());
        if image == 202 {
            source.checksum = Checksum::Sha256([9; 32]);
        }
        let image = Uuid::from_u128(image);
        fixture.list.0.lock().unwrap().insert(image, source);
        let state = images.prepare(PROJECT, image, MediaKind::RawDisk);
        assert_eq!(state, ImageState::Waiting);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(settle(&images, PROJECT, listed).await, ImageState::Ready);
    assert_eq!(settle(&images, OTHER, other).await, ImageState::Ready);
}

#[tokio::test]
async fn a_project_at_its_own_limit_removes_nothing_of_others() {
    let fixture = Fixture::new(vec![plain(1), plain(2), plain(3), plain(4), plain(5)]).await;
    let mut limits = Limits::default();
    limits.per_project.total_bytes = 2 * DISK;
    let images = fixture.open(limits);
    let listed = fixture.add(0, None, Packing::Plain);
    let other = fixture.add(1, Some(OTHER), Packing::Plain);
    let [held, unused, new] = [2, 3, 4].map(|at| fixture.add(at, Some(PROJECT), Packing::Plain));
    for (project, image) in [
        (PROJECT, listed),
        (OTHER, other),
        (PROJECT, held),
        (PROJECT, unused),
    ] {
        assert_eq!(settle(&images, project, image).await, ImageState::Ready);
    }
    for (image, user) in [(held, 21), (unused, 22)] {
        hold(&images, image, Uuid::from_u128(user)).unwrap();
    }
    let full = ImageState::Failed(ImageProblem::Storage(Error::Quota));
    assert_eq!(settle(&images, PROJECT, new).await, full);
    assert_eq!(images.stored().unwrap().len(), 4);

    images
        .release(PROJECT, unused, Uuid::from_u128(22))
        .unwrap();
    images.0.jobs.lock().unwrap().clear();
    assert_eq!(settle(&images, PROJECT, new).await, ImageState::Ready);
    assert_eq!(settle(&images, PROJECT, listed).await, ImageState::Ready);
    assert_eq!(settle(&images, OTHER, other).await, ImageState::Ready);
    assert_eq!(fixture.requests(), 5, "nothing had to come again");
}

#[tokio::test]
async fn an_unused_image_that_cannot_go_yet_is_passed_over() {
    let fixture = Fixture::new(vec![plain(1), plain(2), plain(3)]).await;
    let [first, second, third] = [0, 1, 2].map(|index| fixture.add(index, None, Packing::Plain));
    let images = fixture.open(Limits {
        total_bytes: 2 * DISK,
        ..Limits::default()
    });
    assert_eq!(settle(&images, PROJECT, first).await, ImageState::Ready);
    // Its hold ended, but someone still has the file open.
    let _open = hold(&images, first, VM).unwrap();
    images.release(PROJECT, first, VM).unwrap();
    for image in [second, third] {
        assert_eq!(settle(&images, PROJECT, image).await, ImageState::Ready);
    }
    assert!(matches!(
        hold(&images, second, VM),
        Err(ImageProblem::NotReady)
    ));

    // With nothing else to remove, the new image is refused.
    drop(hold(&images, third, VM).unwrap());
    let full = ImageState::Failed(ImageProblem::Storage(Error::Quota));
    assert_eq!(settle(&images, PROJECT, second).await, full);
    assert_eq!(images.stored().unwrap().len(), 2);
}

fn row(scope: Uuid, at: u64, size: u64, held: bool) -> Row {
    let id = ImageId::new(scope, Digest([at as u8; 32])).unwrap();
    let stored = Stored {
        checksum: Checksum::Sha256([at as u8; 32]),
        project: Some(scope),
        size,
        used: size / 2,
        users: held.then_some(VM).into_iter().collect(),
    };
    (SystemTime::UNIX_EPOCH + Duration::from_secs(at), id, stored)
}

#[test]
fn room_is_made_oldest_first_and_only_when_it_is_enough() {
    let mut limits = Limits {
        total_bytes: 100,
        ..Limits::default()
    };
    limits.per_project.total_bytes = 60;
    let rows = [
        row(PROJECT, 1, 20, true),
        row(OTHER, 2, 20, false),
        row(PROJECT, 3, 20, false),
        row(OTHER, 4, 20, false),
    ];
    let mut usage = BTreeMap::<Uuid, crate::ProjectUsage>::new();
    for (_, id, stored) in &rows {
        let used = usage.entry(id.project).or_default();
        used.bytes += stored.size;
        used.entries += 1;
    }
    let choose = |size, disk, available| {
        let need = Need {
            scope: PROJECT,
            image: None,
            size,
            disk,
        };
        room::choose(need, &limits, &usage, available, &rows)
            .map(|chosen| chosen.iter().map(|row| row.2.checksum).collect::<Vec<_>>())
    };
    let at = |at: u8| Checksum::Sha256([at; 32]);
    assert_eq!(choose(20, 10, 10), Ok(vec![]));
    // Over the project's limit: its own image goes, not the older one.
    assert_eq!(choose(30, 10, 10), Ok(vec![at(3)]));
    assert_eq!(choose(50, 10, 10), Err(Error::Quota));
    // Too little room on the disk: the oldest unused ones go, and an image
    // counts for the room that it really takes.
    assert_eq!(choose(20, 20, 5), Ok(vec![at(2), at(3)]));
    assert_eq!(choose(20, 36, 5), Err(Error::DiskFull));
    // A download asks for room on the disk only.
    assert_eq!(choose(0, 10, 0), Ok(vec![at(2)]));
}

#[tokio::test]
async fn unpacking_leaves_the_kept_room_alone() {
    let full_chunk = vec![1; CHUNK];
    let disk = [&full_chunk[..], &vec![0; CHUNK], &[1; 512]].concat();
    let (revision, needed) = measure(Box::new(Cursor::new(disk)), MediaKind::RawDisk).unwrap();
    assert_eq!(revision.size, 2 * CHUNK as u64 + 512);
    assert_eq!(needed, CHUNK as u64 + 512, "empty parts take no room");

    let fixture = Fixture::new(vec![plain(1)]).await;
    let images = fixture.open(Limits::default());
    let need = Need {
        scope: PROJECT,
        image: None,
        size: DISK,
        disk: u64::MAX,
    };
    let refused = images.make_room(need).await;
    assert_eq!(refused, Err(ImageProblem::Storage(Error::DiskFull)));

    // Someone else fills the disk while an image is unpacked.
    let mut file = tempfile::tempfile().unwrap();
    io::Write::write_all(&mut file, &plain(1)).unwrap();
    let origin = Unpacked {
        file,
        packing: Packing::Plain,
        limit: DISK,
        folder: images.0.library.clone(),
        keep_free: u64::MAX,
        full: Arc::default(),
    };
    let id = ImageId::new(PROJECT, revision.digest).unwrap();
    let mut stream = origin.open(id, revision).await.unwrap();
    assert!(stream.read_to_end(&mut Vec::new()).await.is_err());
    assert!(origin.full.load(Ordering::Relaxed));
}

#[tokio::test]
async fn a_damaged_note_does_not_hide_a_hold() {
    let fixture = Fixture::new(vec![plain(1)]).await;
    let image = fixture.add(0, None, Packing::Plain);
    let images = fixture.open(Limits::default());
    assert_eq!(settle(&images, PROJECT, image).await, ImageState::Ready);
    drop(hold(&images, image, VM).unwrap());
    let checksum = images.stored().unwrap()[0].checksum;
    fs::write(images.fact_path((LISTED, checksum)), b"{").unwrap();
    let damaged = Err(ImageProblem::Damaged);
    assert_eq!(images.release(PROJECT, image, VM), damaged);
    assert_eq!(images.remove(None, checksum), damaged);

    images.0.jobs.lock().unwrap().clear();
    assert_eq!(settle(&images, PROJECT, image).await, ImageState::Ready);
    images.release(PROJECT, image, VM).unwrap();
    assert_eq!(images.remove(None, checksum), Ok(()));
}
