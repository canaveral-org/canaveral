use super::*;
use sha2::{Digest as _, Sha256};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// A publisher on loopback that has some files and counts what is asked.
struct Site {
    publisher: Publisher,
    asked: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Site {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Site {
    async fn start(files: &[(&str, &[u8])]) -> Self {
        let files: BTreeMap<String, Vec<u8>> = files
            .iter()
            .map(|(path, bytes)| (format!("/{path}"), bytes.to_vec()))
            .collect();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let publisher = Publisher::loopback(listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let task = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                let first = lines.next_line().await.unwrap().unwrap();
                while lines
                    .next_line()
                    .await
                    .unwrap()
                    .is_some_and(|line| !line.is_empty())
                {}
                let path = first.split(' ').nth(1).unwrap().to_owned();
                let answer = match files.get(&path) {
                    Some(bytes) => [
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", bytes.len())
                            .as_bytes(),
                        bytes,
                    ]
                    .concat(),
                    None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
                };
                seen.lock().unwrap().push(path);
                let _ = socket.write_all(&answer).await;
                let _ = socket.shutdown().await;
            }
        });
        Self {
            publisher,
            asked,
            task,
        }
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

fn address(repository: &str, path: &str) -> String {
    format!("{repository}/resolve/{COMMIT}/{path}")
}

fn model(id: u128, repository: &str, files: &[(&str, &[u8])]) -> WantedModel {
    WantedModel {
        id: Uuid::from_u128(id),
        name: ModelName::new(repository, COMMIT).unwrap(),
        files: files
            .iter()
            .map(|(path, bytes)| ListedFile {
                path: (*path).into(),
                size: bytes.len() as u64,
                sha256: Digest(Sha256::digest(bytes).into()),
            })
            .collect(),
    }
}

fn shelf(folder: &Path) -> Shelf {
    Shelf::open(folder).unwrap().keeping_free(0)
}

fn digests(models: &[&WantedModel]) -> BTreeSet<[u8; 32]> {
    models
        .iter()
        .flat_map(|model| model.contents().into_keys())
        .collect()
}

fn stored(shelf: &Shelf) -> usize {
    names(&shelf.files()).unwrap().len()
}

#[tokio::test]
async fn two_models_share_a_file_until_the_last_one_goes() {
    let site = Site::start(&[
        (&address("example/one", "a.gguf"), b"shared"),
        (&address("example/one", "parts/b.gguf"), b"first"),
        (
            &address("example/two", "c+1.gguf").replace('+', "%2B"),
            b"second",
        ),
    ])
    .await;
    let one = model(
        1,
        "example/one",
        &[("a.gguf", b"shared"), ("parts/b.gguf", b"first")],
    );
    let two = model(
        2,
        "example/two",
        &[("c+1.gguf", b"second"), ("same.gguf", b"shared")],
    );
    let folder = tempfile::tempdir().unwrap();
    let shelf = shelf(folder.path());
    let go = Cancellation::default();

    assert_eq!(shelf.path(one.id), None);
    shelf.fetch(&one, &site.publisher, &go).await.unwrap();
    let path = shelf.path(one.id).unwrap();
    assert_eq!(fs::read(path.join("parts/b.gguf")).unwrap(), b"first");
    assert_eq!(site.asked().len(), 2);
    // The shared file is there already, and is not on this path at all.
    assert_eq!(shelf.received(&two), 6);
    shelf.fetch(&two, &site.publisher, &go).await.unwrap();
    assert_eq!(site.asked().len(), 1);
    assert_eq!(stored(&shelf), 3);
    assert!(shelf.complete(&one) && shelf.complete(&two));

    assert!(shelf.remove(one.id).unwrap());
    shelf.sweep(&digests(&[&two])).unwrap();
    assert_eq!(shelf.path(one.id), None);
    assert_eq!(stored(&shelf), 2);
    let kept = shelf.path(two.id).unwrap().join("same.gguf");
    assert_eq!(fs::read(kept).unwrap(), b"shared");
    assert!(shelf.remove(two.id).unwrap());
    assert!(shelf.remove(two.id).unwrap(), "nothing is left to remove");
    shelf.sweep(&BTreeSet::new()).unwrap();
    assert_eq!(stored(&shelf), 0);
}

#[tokio::test]
async fn a_held_model_stays_through_a_restart() {
    let site = Site::start(&[(&address("example/one", "a.gguf"), b"bytes")]).await;
    let one = model(1, "example/one", &[("a.gguf", b"bytes")]);
    let user = Uuid::from_u128(7);
    let folder = tempfile::tempdir().unwrap();
    let before = shelf(folder.path());
    assert!(before.hold(one.id, user).unwrap().is_none());
    assert!(!before.held(one.id).unwrap(), "nothing was there to hold");
    before
        .fetch(&one, &site.publisher, &Cancellation::default())
        .await
        .unwrap();
    let path = before.hold(one.id, user).unwrap().unwrap().path;

    let after = shelf(folder.path());
    assert!(!after.remove(one.id).unwrap());
    after.sweep(&BTreeSet::new()).unwrap();
    assert_eq!(fs::read(path.join("a.gguf")).unwrap(), b"bytes");
    after.release(one.id, user).unwrap();
    after.release(one.id, user).unwrap();
    assert!(after.remove(one.id).unwrap());
}

#[tokio::test]
async fn a_model_appears_only_when_all_of_it_is_checked() {
    let changed = Site::start(&[
        (&address("example/one", "a.gguf"), b"right"),
        (&address("example/one", "b.gguf"), b"wrong"),
    ])
    .await;
    let one = model(
        1,
        "example/one",
        &[("a.gguf", b"right"), ("b.gguf", b"other")],
    );
    let folder = tempfile::tempdir().unwrap();
    let shelf = shelf(folder.path());
    let go = Cancellation::default();
    let error = shelf
        .fetch(&one, &changed.publisher, &go)
        .await
        .unwrap_err();
    assert_eq!(error, DownloadError::Changed);
    assert_eq!(shelf.path(one.id), None);
    assert!(shelf.list().unwrap().is_empty());

    // The next attempt keeps what arrived.
    let site = Site::start(&[(&address("example/one", "b.gguf"), b"other")]).await;
    shelf.fetch(&one, &site.publisher, &go).await.unwrap();
    assert_eq!(site.asked().len(), 1);
    assert_eq!(shelf.list().unwrap(), [one.id]);

    // A file that lost bytes is no longer complete, and is fetched again.
    let damaged = shelf.path(one.id).unwrap().join("b.gguf");
    fs::set_permissions(&damaged, Permissions::from_mode(0o600)).unwrap();
    fs::write(&damaged, b"oth").unwrap();
    assert!(!shelf.complete(&one));
    shelf.fetch(&one, &site.publisher, &go).await.unwrap();
    assert!(shelf.complete(&one));
}

/// A stop can come between storing the last file and building the model.
#[tokio::test]
async fn a_stored_file_is_used_after_a_stop_and_everyone_may_read_the_model() {
    let site = Site::start(&[]).await;
    let one = model(1, "example/one", &[("deep/a.gguf", b"bytes")]);
    let folder = tempfile::tempdir().unwrap();
    let shelf = shelf(folder.path());
    let stored = shelf.file(one.files[0].sha256.0);
    fs::write(&stored, b"bytes").unwrap();
    fs::set_permissions(&stored, Permissions::from_mode(0o600)).unwrap();

    let go = Cancellation::default();
    shelf.fetch(&one, &site.publisher, &go).await.unwrap();
    assert!(site.asked().is_empty());
    let path = shelf.path(one.id).unwrap();
    for (path, mode) in [
        (path.clone(), 0o755),
        (path.join("deep"), 0o755),
        (path.join("deep/a.gguf"), 0o444),
    ] {
        let found = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(found & 0o777, mode, "{}", path.display());
    }
}

#[tokio::test]
async fn a_model_that_does_not_fit_is_refused_before_any_request() {
    let site = Site::start(&[]).await;
    let one = model(1, "example/one", &[("a.gguf", b"bytes")]);
    let folder = tempfile::tempdir().unwrap();
    let shelf = shelf(folder.path()).keeping_free(u64::MAX);
    let error = shelf
        .fetch(&one, &site.publisher, &Cancellation::default())
        .await
        .unwrap_err();
    assert!(matches!(error, DownloadError::DiskFull { needed: 5, .. }));
    assert!(site.asked().is_empty());
}

#[test]
fn a_sweep_clears_what_a_stop_left_and_unwanted_parts() {
    let folder = tempfile::tempdir().unwrap();
    let shelf = shelf(folder.path());
    let one = model(1, "example/one", &[("a.gguf", b"bytes")]);
    let two = model(2, "example/two", &[("b.gguf", b"more")]);
    let part = |model: &WantedModel| {
        let digest = Checksum::Sha256(model.files[0].sha256.0);
        shelf.partial().join(digest.file_name())
    };
    fs::write(part(&one), b"by").unwrap();
    fs::write(part(&two), b"mo").unwrap();
    fs::create_dir(shelf.models().join(".old-x")).unwrap();
    fs::create_dir(shelf.models().join(".new-x")).unwrap();
    assert_eq!(shelf.received(&two), 2);
    shelf.sweep(&digests(&[&two])).unwrap();
    assert!(!part(&one).exists() && part(&two).exists());
    assert!(names(&shelf.models()).unwrap().is_empty());
}

/// The process that runs containers can have more rights than the daemon that
/// owns the shelf. It must not create folders or follow links here.
#[tokio::test]
async fn another_process_only_adds_its_hold_and_follows_no_link() {
    let site = Site::start(&[(&address("example/one", "a.gguf"), b"bytes")]).await;
    let one = model(1, "example/one", &[("a.gguf", b"bytes")]);
    let user = Uuid::from_u128(7);
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("models");
    assert!(Shelf::existing(&root).unwrap().is_none());
    assert!(!root.exists());

    let owner = shelf(&root);
    let other = Shelf::existing(&root).unwrap().unwrap();
    owner
        .fetch(&one, &site.publisher, &Cancellation::default())
        .await
        .unwrap();
    let holds = owner.holds().join(one.id.to_string());
    assert!(holds.is_dir(), "the owner made it");
    let held = other.hold(one.id, user).unwrap().unwrap();
    assert_eq!(
        held.folder.metadata().unwrap().ino(),
        fs::metadata(&held.path).unwrap().ino()
    );
    assert!(!owner.remove(one.id).unwrap());
    other.release(one.id, user).unwrap();

    let outside = folder.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::remove_dir(&holds).unwrap();
    std::os::unix::fs::symlink(&outside, &holds).unwrap();
    assert!(other.hold(one.id, user).is_err());
    assert!(names(&outside).unwrap().is_empty());
}
