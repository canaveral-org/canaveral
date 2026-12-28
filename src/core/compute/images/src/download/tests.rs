use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;

/// One scripted answer: the bytes of the head and body, then a hang-up.
type Answer = Box<dyn Fn(Option<u64>) -> Vec<u8> + Send>;

/// A web server on loopback. It gives each connection the next answer, repeats
/// the last one, and records the requested offsets.
struct Server {
    url: String,
    offsets: Arc<Mutex<Vec<Option<u64>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(answers: Vec<Answer>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/disk.img", listener.local_addr().unwrap());
        let offsets = Arc::new(Mutex::new(Vec::new()));
        let seen = offsets.clone();
        let task = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                let mut offset = None;
                while let Some(line) = lines.next_line().await.unwrap() {
                    if line.is_empty() {
                        break;
                    }
                    if let Some(range) = line.to_lowercase().strip_prefix("range: bytes=") {
                        offset = Some(range.trim_end_matches('-').parse().unwrap());
                    }
                }
                let index = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(offset);
                    (seen.len() - 1).min(answers.len() - 1)
                };
                let _ = socket.write_all(&answers[index](offset)).await;
                let _ = socket.shutdown().await;
            }
        });
        Self { url, offsets, task }
    }

    fn offsets(&self) -> Vec<Option<u64>> {
        self.offsets.lock().unwrap().clone()
    }
}

/// Serves `content` with ranges, and hangs up once `until` bytes of the file
/// were sent.
fn serve(content: &[u8], until: usize) -> Answer {
    let content = content.to_vec();
    Box::new(move |offset| {
        let start = offset.unwrap_or(0) as usize;
        let total = content.len();
        let head = match offset {
            None => format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n\r\n"),
            Some(_) => format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\n\
                 Content-Range: bytes {start}-{}/{total}\r\n\r\n",
                total - start,
                total - 1
            ),
        };
        [head.as_bytes(), &content[start..until.max(start)]].concat()
    })
}

fn say(head: &'static str, body: &'static [u8]) -> Answer {
    Box::new(move |_| [format!("HTTP/1.1 {head}\r\n\r\n").as_bytes(), body].concat())
}

fn content() -> Vec<u8> {
    (0..100_000_u32).flat_map(u32::to_le_bytes).collect()
}

fn sha256(bytes: &[u8]) -> Checksum {
    Checksum::Sha256(Sha256::digest(bytes).into())
}

fn request(url: &str, content: &[u8]) -> Request {
    Request {
        url: url.into(),
        checksum: sha256(content),
        size: None,
        max_bytes: 1 << 20,
        keep_free: 0,
        bearer_token: None,
    }
}

fn downloader() -> Downloader {
    Downloader {
        flush_every: 100_000,
        first_wait: Duration::from_millis(1),
        ..Downloader::new().unwrap()
    }
}

async fn fetch(request: &Request, folder: &TempDir) -> Result<Downloaded, DownloadError> {
    let progress = watch::Sender::default();
    downloader()
        .fetch(request, folder.path(), &progress, &Cancellation::default())
        .await
}

fn read(mut downloaded: Downloaded) -> Vec<u8> {
    let mut bytes = Vec::new();
    downloaded.file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes.len() as u64, downloaded.size);
    bytes
}

#[tokio::test]
async fn a_dropped_connection_continues_where_it_stopped() {
    let folder = tempfile::tempdir().unwrap();
    let content = content();
    let server = Server::start(vec![
        serve(&content, 150_000),
        serve(&content, 250_000),
        serve(&content, content.len()),
    ])
    .await;
    let progress = watch::Sender::default();
    let request = request(&server.url, &content);
    let done = downloader()
        .fetch(&request, folder.path(), &progress, &Cancellation::default())
        .await
        .unwrap();
    assert_eq!(
        server.offsets(),
        [None, Some(150_000), Some(250_000)],
        "each connection asks only for what is missing"
    );
    assert_eq!(
        done.path.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(read(done), content);
    let size = content.len() as u64;
    assert_eq!(
        *progress.borrow(),
        Progress {
            received: size,
            total: Some(size)
        }
    );

    // The finished file is returned without asking the server again.
    assert_eq!(read(fetch(&request, &folder).await.unwrap()), content);
    assert_eq!(server.offsets().len(), 3);
}

#[tokio::test]
async fn a_new_process_continues_from_the_last_flushed_bytes() {
    let folder = tempfile::tempdir().unwrap();
    let content = content();
    let request = |server: &Server| request(&server.url, &content);
    let broken = Server::start(vec![serve(&content, 250_000), say("503 Busy", b"")]).await;
    assert_eq!(
        fetch(&request(&broken), &folder).await.unwrap_err(),
        DownloadError::Refused { status: 503 }
    );
    let path = folder.path().join(sha256(&content).file_name());
    assert_eq!(path.metadata().unwrap().len(), 250_000);

    // A power loss leaves bytes after the last flush that were never written.
    let mut damaged = std::fs::read(&path).unwrap();
    damaged[200_000..].fill(0);
    std::fs::write(&path, damaged).unwrap();

    let server = Server::start(vec![serve(&content, content.len())]).await;
    assert_eq!(
        read(fetch(&request(&server), &folder).await.unwrap()),
        content
    );
    assert_eq!(server.offsets(), [Some(200_000)]);
}

#[tokio::test]
async fn a_changed_file_is_refused_and_not_kept() {
    let folder = tempfile::tempdir().unwrap();
    let content = content();
    let mut changed = content.clone();
    changed[7] ^= 1;
    let server = Server::start(vec![serve(&changed, changed.len())]).await;
    let request = request(&server.url, &content);
    assert_eq!(
        fetch(&request, &folder).await.unwrap_err(),
        DownloadError::Changed
    );
    assert_eq!(
        server.offsets(),
        [None],
        "wrong bytes are not asked for twice"
    );
    let path = folder.path().join(request.checksum.file_name());
    assert_eq!(path.metadata().unwrap().len(), 0);
}

#[tokio::test]
async fn damaged_earlier_bytes_cost_one_fresh_start() {
    let folder = tempfile::tempdir().unwrap();
    let content = content();
    let path = folder.path().join(sha256(&content).file_name());
    std::fs::write(&path, vec![0; 100_000]).unwrap();
    let server = Server::start(vec![serve(&content, content.len())]).await;
    let request = request(&server.url, &content);
    assert_eq!(read(fetch(&request, &folder).await.unwrap()), content);
    assert_eq!(server.offsets(), [Some(100_000), None]);
}

#[tokio::test]
async fn a_server_cannot_keep_a_download_going_for_ever() {
    let folder = tempfile::tempdir().unwrap();
    let mut changed: Vec<u8> = content().repeat(8);
    let mut request = request("", &changed);
    request.max_bytes = 1 << 22;
    changed[7] ^= 1;
    let half = changed.len() / 2;
    assert!(half as u64 > PROGRESS);
    let (first, rest) = (serve(&changed, half), serve(&changed, changed.len()));
    let first_again = serve(&changed, half);

    // Every pass is interrupted, so every wrong result has earlier bytes in it.
    let server = Server::start(vec![Box::new(move |offset| match offset {
        None => first(None),
        offset => rest(offset),
    })])
    .await;
    request.url = server.url.clone();
    assert_eq!(
        fetch(&request, &folder).await.unwrap_err(),
        DownloadError::Changed
    );
    let half = Some(half as u64);
    assert_eq!(server.offsets(), [None, half, None, half]);

    // Every second answer throws away what arrived.
    let refuse = say("416 Range Not Satisfiable", b"");
    let server = Server::start(vec![Box::new(move |offset| match offset {
        None => first_again(None),
        offset => refuse(offset),
    })])
    .await;
    request.url = server.url.clone();
    fetch(&request, &folder).await.unwrap_err();
    assert_eq!(server.offsets().len(), ATTEMPTS as usize);
}

#[tokio::test]
async fn an_unreliable_server_gets_as_many_tries_after_a_fresh_start() {
    let folder = tempfile::tempdir().unwrap();
    let content = content().repeat(24);
    let mut request = request("", &content);
    request.max_bytes = 1 << 24;
    let path = folder.path().join(request.checksum.file_name());
    std::fs::write(&path, vec![0; content.len() - 100_000]).unwrap();

    // After the damaged bytes, every connection brings a bit over 1 MiB.
    let step = PROGRESS as usize + 100_000;
    let whole = content.clone();
    let server = Server::start(vec![Box::new(move |offset| {
        let until = offset.unwrap_or(0) as usize + step;
        serve(&whole, until.min(whole.len()))(offset)
    })])
    .await;
    request.url = server.url.clone();
    assert_eq!(read(fetch(&request, &folder).await.unwrap()), content);
    assert!(server.offsets().len() > 1 + ATTEMPTS as usize);
}

/// A server that sends one byte at a time and never ends.
async fn trickle() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/disk.img", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut lines = BufReader::new(&mut socket).lines();
                while lines
                    .next_line()
                    .await
                    .is_ok_and(|line| line.is_some_and(|line| !line.is_empty()))
                {}
                let head = b"HTTP/1.1 200 OK\r\nContent-Length: 400000\r\n\r\n";
                let mut sent = socket.write_all(head).await;
                while sent.is_ok() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    sent = socket.write_all(b"x").await;
                }
            });
        }
    });
    (url, server)
}

#[tokio::test]
async fn a_trickle_is_given_up() {
    let (url, server) = trickle().await;
    let folder = tempfile::tempdir().unwrap();
    let hasty = Downloader {
        patience: Duration::from_millis(30),
        ..downloader()
    };
    let (progress, never) = (watch::Sender::default(), Cancellation::default());
    let request = request(&url, b"anything");
    let work = hasty.fetch(&request, folder.path(), &progress, &never);
    let result = tokio::time::timeout(Duration::from_secs(30), work).await;
    server.abort();
    assert_eq!(result.unwrap().unwrap_err(), DownloadError::Unreachable);
}

/// Someone else holds the file, then moves it away while others wait for it.
#[tokio::test]
async fn a_file_that_moved_while_waiting_is_not_taken_for_the_download() {
    let folder = tempfile::tempdir().unwrap();
    let content = content();
    let server = Server::start(vec![serve(&content, content.len())]).await;
    let request = request(&server.url, &content);
    let path = folder.path().join(request.checksum.file_name());
    let elsewhere = folder.path().join("moved");

    let held = open_locked(&path, OFlags::CREATE).unwrap();
    let (result, ()) = tokio::join!(fetch(&request, &folder), async {
        tokio::time::sleep(Duration::from_millis(120)).await;
        std::fs::rename(&path, &elsewhere).unwrap();
        drop(held);
    });
    let done = result.unwrap();
    assert_eq!(std::fs::read(&done.path).unwrap(), content);
    assert_eq!(elsewhere.metadata().unwrap().len(), 0);

    // A discard that waited must not remove the next download's file.
    let (target, checksum) = (folder.path().to_owned(), request.checksum);
    let waiting = tokio::task::spawn_blocking(move || discard(&target, checksum));
    tokio::time::sleep(Duration::from_millis(120)).await;
    std::fs::rename(&path, &elsewhere).unwrap();
    let _next = open_locked(&path, OFlags::CREATE).unwrap();
    drop(done);
    assert_eq!(waiting.await.unwrap(), Err(DownloadError::Busy));
    assert!(path.exists());
}

#[tokio::test]
async fn a_server_without_ranges_starts_over() {
    let folder = tempfile::tempdir().unwrap();
    let content = content();
    let whole = serve(&content, content.len());
    let server = Server::start(vec![
        serve(&content, 150_000),
        Box::new(move |_| whole(None)),
    ])
    .await;
    let request = request(&server.url, &content);
    assert_eq!(read(fetch(&request, &folder).await.unwrap()), content);
    assert_eq!(server.offsets(), [None, Some(150_000)]);
}

#[tokio::test]
async fn sizes_and_room_are_checked_before_the_disk_fills() {
    let folder = tempfile::tempdir().unwrap();
    let content = content();
    let size = content.len() as u64;
    let server = Server::start(vec![serve(&content, content.len())]).await;
    let base = request(&server.url, &content);
    let limited = Request {
        max_bytes: size - 1,
        ..base.clone()
    };
    assert_eq!(
        fetch(&limited, &folder).await.unwrap_err(),
        DownloadError::TooLarge { limit: size - 1 }
    );
    let mislabelled = Request {
        size: Some(size + 1),
        ..base.clone()
    };
    assert_eq!(
        fetch(&mislabelled, &folder).await.unwrap_err(),
        DownloadError::WrongSize {
            expected: size + 1,
            found: size
        }
    );
    let crowded = Request {
        keep_free: u64::MAX,
        ..base.clone()
    };
    assert_eq!(
        fetch(&crowded, &folder).await.unwrap_err(),
        DownloadError::DiskFull {
            needed: size,
            available: 0
        }
    );
    let path = folder.path().join(base.checksum.file_name());
    assert_eq!(path.metadata().unwrap().len(), 0, "nothing was stored");

    // Without an announced length the limit applies to what arrives.
    let endless = Server::start(vec![say("200 OK\r\nConnection: close", &[7; 5000])]).await;
    let endless = Request {
        url: endless.url.clone(),
        max_bytes: 4999,
        ..base
    };
    assert_eq!(
        fetch(&endless, &folder).await.unwrap_err(),
        DownloadError::TooLarge { limit: 4999 }
    );
    assert_eq!(path.metadata().unwrap().len(), 0, "nothing was stored");
}

#[tokio::test]
async fn a_server_that_keeps_failing_is_given_up() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(vec![say("500 Broken", b"")]).await;
    let request = request(&server.url, b"anything");
    assert_eq!(
        fetch(&request, &folder).await.unwrap_err(),
        DownloadError::Refused { status: 500 }
    );
    assert_eq!(server.offsets().len(), ATTEMPTS as usize);

    let missing = Server::start(vec![say("404 Missing", b"")]).await;
    let request = Request {
        url: missing.url.clone(),
        ..request
    };
    assert_eq!(
        fetch(&request, &folder).await.unwrap_err(),
        DownloadError::Refused { status: 404 }
    );
    assert_eq!(missing.offsets().len(), 1, "a refusal is final");
}

#[tokio::test]
async fn a_wrong_range_is_never_appended() {
    let folder = tempfile::tempdir().unwrap();
    let content = content();
    let server = Server::start(vec![
        serve(&content, 150_000),
        say(
            "206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/400000",
            b"evil",
        ),
    ])
    .await;
    let request = request(&server.url, &content);
    assert_eq!(
        fetch(&request, &folder).await.unwrap_err(),
        DownloadError::BadAnswer
    );
    let path = folder.path().join(request.checksum.file_name());
    assert_eq!(std::fs::read(path).unwrap(), content[..150_000]);
}

#[tokio::test]
async fn cancelling_keeps_the_bytes_and_discard_removes_them() {
    let folder = tempfile::tempdir().unwrap();
    let content = content();
    // The announced length never arrives, so the client would wait and retry.
    let server = Server::start(vec![serve(&content, 150_000)]).await;
    let request = request(&server.url, &content);
    let (progress, cancellation) = (watch::Sender::default(), Cancellation::default());
    let patient = Downloader {
        first_wait: Duration::from_secs(600),
        ..downloader()
    };
    let (result, ()) = tokio::join!(
        patient.fetch(&request, folder.path(), &progress, &cancellation),
        async {
            progress
                .subscribe()
                .wait_for(|progress| progress.received == 150_000)
                .await
                .unwrap();
            assert_eq!(
                fetch(&request, &folder).await.unwrap_err(),
                DownloadError::Busy
            );
            assert_eq!(
                discard(folder.path(), request.checksum),
                Err(DownloadError::Busy)
            );
            cancellation.cancel();
        }
    );
    assert_eq!(result.unwrap_err(), DownloadError::Cancelled);
    let path = folder.path().join(request.checksum.file_name());
    assert_eq!(path.metadata().unwrap().len(), 150_000);
    discard(folder.path(), request.checksum).unwrap();
    assert!(!path.exists());
    discard(folder.path(), request.checksum).unwrap();
}

#[tokio::test]
async fn a_token_never_leaves_over_plain_http() {
    let folder = tempfile::tempdir().unwrap();
    for (url, token) in [
        ("http://models.example/file", Some("synthetic")),
        ("https://user:word@models.example/file", None),
        ("ftp://models.example/file", None),
        ("not an address", None),
    ] {
        let request = Request {
            bearer_token: token.map(Into::into),
            ..request(url, b"")
        };
        assert!(matches!(
            fetch(&request, &folder).await,
            Err(DownloadError::Invalid(_))
        ));
        assert!(!format!("{request:?}").contains("synthetic"));
    }
}

async fn fetch_with(options: Options, request: &Request) -> (Downloader, Option<DownloadError>) {
    let folder = tempfile::tempdir().unwrap();
    let limited = Downloader::with(options).unwrap();
    let (progress, cancellation) = (watch::Sender::default(), Cancellation::default());
    let result = limited
        .fetch(request, folder.path(), &progress, &cancellation)
        .await;
    (limited, result.err())
}

#[tokio::test]
async fn a_redirect_to_an_unlisted_host_is_refused_and_named() {
    let content = content();
    let target = Server::start(vec![serve(&content, content.len())]).await;
    let elsewhere = target.url.replace("127.0.0.1", "localhost");
    let server = Server::start(vec![Box::new(move |_| {
        format!("HTTP/1.1 302 Found\r\nLocation: {elsewhere}\r\nContent-Length: 0\r\n\r\n").into()
    })])
    .await;
    let request = request(&server.url, &content);
    let only = |hosts: &[&str]| Options {
        hosts: Some(hosts.iter().map(|&host| host.into()).collect()),
        ..Options::default()
    };

    let (limited, error) = fetch_with(only(&["127.0.0.1"]), &request).await;
    assert_eq!(error, Some(DownloadError::HostNotAllowed));
    assert_eq!(limited.refused_hosts(), ["localhost"]);
    assert_eq!(server.offsets().len(), 1, "a refusal is final");
    assert!(target.offsets().is_empty(), "the host was never contacted");

    let (_, error) = fetch_with(only(&["localhost"]), &request).await;
    assert_eq!(error, Some(DownloadError::HostNotAllowed));
    assert_eq!(server.offsets().len(), 1, "the first address counts too");

    let (_, error) = fetch_with(only(&["127.0.0.1", "localhost"]), &request).await;
    assert_eq!(error, None);
}

#[tokio::test]
async fn local_addresses_are_refused_before_any_connection() {
    let content = content();
    let server = Server::start(vec![serve(&content, content.len())]).await;
    let options = Options {
        public_only: true,
        ..Options::default()
    };
    // One is a literal address, the other a name that resolves to it.
    for url in [
        server.url.clone(),
        server.url.replace("127.0.0.1", "localhost"),
    ] {
        let (_, error) = fetch_with(options.clone(), &request(&url, &content)).await;
        assert_eq!(error, Some(DownloadError::AddressNotAllowed), "{url}");
    }
    assert!(server.offsets().is_empty());
}

/// The busy download uses up the shared rate, so the other one mostly waits.
#[tokio::test]
async fn a_busy_download_does_not_keep_a_trickle_alive() {
    let content = content();
    let busy = Server::start(vec![serve(&content, content.len())]).await;
    let (url, server) = trickle().await;
    let shared = Downloader {
        first_wait: Duration::from_millis(1),
        ..Downloader::with(Options {
            bytes_per_second: std::num::NonZeroU64::new(20_000),
            ..Options::default()
        })
        .unwrap()
    };
    let hasty = Downloader {
        patience: Duration::from_millis(100),
        ..shared.clone()
    };
    let folder = tempfile::tempdir().unwrap();
    let (progress, never) = (watch::Sender::default(), Cancellation::default());
    let (large, slow) = (request(&busy.url, &content), request(&url, b"anything"));
    let result = tokio::select! {
        _ = shared.fetch(&large, folder.path(), &progress, &never) => panic!("the trickle outlived it"),
        result = hasty.fetch(&slow, folder.path(), &progress, &never) => result,
    };
    server.abort();
    assert_eq!(result.unwrap_err(), DownloadError::Unreachable);
}

#[tokio::test]
async fn a_download_keeps_to_the_rate() {
    let content = content();
    let server = Server::start(vec![serve(&content, content.len())]).await;
    let options = Options {
        bytes_per_second: std::num::NonZeroU64::new(400_000),
        ..Options::default()
    };
    // The whole download takes longer than a slow server gets.
    let limited = Downloader {
        patience: Duration::from_millis(400),
        ..Downloader::with(options).unwrap()
    };
    let folder = tempfile::tempdir().unwrap();
    let (progress, never) = (watch::Sender::default(), Cancellation::default());
    let request = request(&server.url, &content);
    let start = std::time::Instant::now();
    limited
        .fetch(&request, folder.path(), &progress, &never)
        .await
        .unwrap();
    assert!(start.elapsed() >= Duration::from_millis(900));
    assert_eq!(server.offsets().len(), 1);
}

#[test]
fn checksums_read_back_as_they_print() {
    for text in [
        format!("sha256:{}", "a1".repeat(32)),
        format!("sha512:{}", "b2".repeat(64)),
    ] {
        assert_eq!(text.parse::<Checksum>().unwrap().to_string(), text);
    }
    for text in ["", "sha256:", "sha256:zz", "md5:00", &"a1".repeat(32)] {
        assert!(text.parse::<Checksum>().is_err(), "{text}");
    }
    let sha512 = Checksum::Sha512(Sha512::digest(b"abc").into());
    let mut hash = sha512.hasher();
    hash.update(b"abc");
    assert!(hash.matches(sha512));
}
