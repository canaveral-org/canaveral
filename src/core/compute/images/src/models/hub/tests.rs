use super::*;
use serde_json::json;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn name() -> ModelName {
    ModelName::new("example/tiny-GGUF", COMMIT).unwrap()
}

fn sha(byte: char) -> String {
    byte.to_string().repeat(64)
}

fn published() -> Value {
    json!({
        "sha": COMMIT,
        "gated": false,
        "cardData": {"license": "apache-2.0"},
        "siblings": [
            {"rfilename": "tiny-q8.gguf", "size": 80, "lfs": {"sha256": sha('b'), "size": 80}},
            {"rfilename": "parts/tiny-q4.gguf", "lfs": {"sha256": sha('a'), "size": 40}},
            {"rfilename": "model.bin", "lfs": {"sha256": sha('c'), "size": 40}},
            {"rfilename": "unchecked.gguf", "size": 8},
            {"rfilename": "modeling.py", "size": 8},
        ],
    })
}

fn listing(value: &Value) -> Result<Listing, LookupError> {
    read_listing(name(), value.to_string().as_bytes())
}

/// Answers one request and returns what was asked.
async fn answer(response: String) -> (SocketAddr, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let asked = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        // The client may hang up on an answer that it refuses.
        let _ = stream.write_all(response.as_bytes()).await;
        String::from_utf8(request).unwrap()
    });
    (address, asked)
}

fn ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[test]
fn a_model_needs_its_published_name_and_a_full_commit() {
    for (repository, revision) in [
        ("example/tiny", "main"),
        ("example/tiny", &COMMIT[..12]),
        ("example/tiny", "0123456789ABCDEF0123456789abcdef01234567"),
        ("tiny", COMMIT),
        ("example/tiny/more", COMMIT),
        ("example/..", COMMIT),
        ("../tiny", COMMIT),
        ("example/tiny?x=1", COMMIT),
        ("example/tiny#x", COMMIT),
        ("example@host/tiny", COMMIT),
    ] {
        assert_eq!(
            ModelName::new(repository, revision),
            Err(LookupError::Invalid),
            "{repository} {revision}"
        );
    }
}

#[tokio::test]
async fn a_lookup_shows_the_licence_and_only_checked_gguf_files() {
    let (address, asked) = answer(ok(&published().to_string())).await;
    let listing = Hub::loopback(address).look_up(name()).await.unwrap();
    assert_eq!(listing.license.as_deref(), Some("apache-2.0"));
    assert!(!listing.needs_account);
    assert_eq!(
        listing
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.size, file.sha256.to_string()))
            .collect::<Vec<_>>(),
        [
            ("parts/tiny-q4.gguf", 40, sha('a')),
            ("tiny-q8.gguf", 80, sha('b')),
        ]
    );
    assert!(asked.await.unwrap().starts_with(&format!(
        "GET /api/models/example/tiny-GGUF/revision/{COMMIT}?blobs=true "
    )));
}

#[tokio::test]
async fn a_redirect_is_refused_and_its_target_is_never_contacted() {
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (address, asked) = answer(format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{}/x\r\nContent-Length: 0\r\n\r\n",
        target.local_addr().unwrap()
    ))
    .await;
    assert_eq!(
        Hub::loopback(address).look_up(name()).await,
        Err(LookupError::Unavailable)
    );
    asked.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), target.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn unknown_models_and_unusable_answers_are_told_apart() {
    let long = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
        LISTING_BYTES + 1
    );
    let endless = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{}",
        " ".repeat(LISTING_BYTES + 1)
    );
    for (response, expected) in [
        (
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into(),
            LookupError::NotFound,
        ),
        (
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".into(),
            LookupError::NotFound,
        ),
        (
            "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n".into(),
            LookupError::Unavailable,
        ),
        (ok("{}"), LookupError::Unavailable),
        (long, LookupError::Unavailable),
        (endless, LookupError::Unavailable),
    ] {
        let (address, asked) = answer(response).await;
        assert_eq!(Hub::loopback(address).look_up(name()).await, Err(expected));
        asked.await.unwrap();
    }
}

#[test]
fn a_listing_for_other_files_or_unsafe_names_is_refused() {
    for (pointer, value) in [
        ("/sha", json!("f".repeat(40))),
        ("/siblings/0/rfilename", json!("../tiny.gguf")),
        ("/siblings/0/rfilename", json!("/tiny.gguf")),
        ("/siblings/0/rfilename", json!("parts/tiny-q4.gguf")),
        ("/siblings/0/lfs/sha256", json!("abc")),
        ("/siblings/0/lfs/size", json!(0)),
        ("/siblings/0/lfs/size", json!(1_u64 << 53)),
    ] {
        let mut answer = published();
        *answer.pointer_mut(pointer).unwrap() = value;
        assert_eq!(listing(&answer), Err(LookupError::Unavailable), "{pointer}");
    }
}

#[test]
fn account_terms_and_the_publishers_own_licence_are_shown() {
    let mut answer = published();
    answer["gated"] = json!("manual");
    answer["cardData"] = json!({"license": "other", "license_name": "example-community"});
    let shown = listing(&answer).unwrap();
    assert!(shown.needs_account);
    assert_eq!(shown.license.as_deref(), Some("example-community"));

    for card in [
        json!(null),
        json!({}),
        json!({"license": ["mit"]}),
        json!({"license": "bad\u{1b}[2J"}),
    ] {
        answer["cardData"] = card;
        assert_eq!(listing(&answer).unwrap().license, None);
    }
}
