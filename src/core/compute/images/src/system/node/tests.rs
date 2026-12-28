use super::*;
use crate::qcow2::tests::{build, Cluster};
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
            let body = &files[index.unwrap()];
            *requests.lock().unwrap() += 1;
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

    fn open(&self, limits: Limits) -> NodeImages {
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
    assert_eq!(fs::read_dir(&images.0.partial).unwrap().count(), 0);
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
    let abandoned = images.0.partial.join(abandoned);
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
