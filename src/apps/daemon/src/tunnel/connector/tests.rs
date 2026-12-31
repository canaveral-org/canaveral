use super::*;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use zeroize::Zeroizing;

const CHILD: &str = "tunnel::connector::tests::stand_in_program";

#[test]
fn stand_in_program() {
    // When run by Cargo this test has no child arguments.
    let Ok(address) = std::env::var("CANAVERAL_TUNNEL_FIXTURE_ADDR") else {
        return;
    };
    let token_path =
        PathBuf::from(std::env::var_os("CANAVERAL_TUNNEL_FIXTURE_TOKEN_PATH").unwrap());
    assert_eq!(
        fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
        0o400
    );
    let attempt = match fs::read(&token_path).unwrap().as_slice() {
        b"fixture-one" => "first",
        b"fixture-two" => "rotated",
        _ => panic!("missing stand-in connector token"),
    };
    let visits = token_path.with_file_name(attempt);
    let total = fs::read(&visits).map_or(0, |bytes| bytes.len());
    fs::write(&visits, vec![b'+'; total + 1]).unwrap();
    // Fail twice before the original token starts serving requests.
    if attempt == "first" && total < 2 {
        return;
    }
    let listener = TcpListener::bind(address).unwrap();
    for stream in listener.incoming() {
        use std::io::{BufRead, BufReader};
        let mut stream = stream.unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        assert_eq!(request, "GET /ready HTTP/1.1\r\n");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    }
}

#[tokio::test]
async fn connector_recovers_stale_files_retries_and_replaces_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("connector");
    let executable = std::env::current_exe().unwrap();
    let quoted_executable = executable.to_str().unwrap().replace('\'', "'\\''");
    fs::write(
        &fixture,
        format!(
            r#"#!/bin/sh
set -eu
[ "$#" = 7 ] && [ "$1" = tunnel ] && [ "$2" = --no-autoupdate ] && [ "$3" = --metrics ]
[ "$5" = run ] && [ "$6" = --token-file ]
export CANAVERAL_TUNNEL_FIXTURE_ADDR="$4" CANAVERAL_TUNNEL_FIXTURE_TOKEN_PATH="$7"
exec '{quoted_executable}' --exact {CHILD}
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let driver = Driver {
        directory: dir.path().to_owned(),
        metrics: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
        uid: rustix::process::geteuid(),
        fixture: Some(fixture),
        stopped_units: None,

        #[cfg(target_os = "linux")]
        service: None,
    };
    let stale = dir
        .path()
        .join(format!("{TOKEN_PREFIX}{}", uuid::Uuid::new_v4().simple()));
    fs::write(&stale, b"old fixture token").unwrap();
    let mut connector = Connector::open_driver(driver.clone()).await.unwrap();
    assert!(!stale.exists());
    let mut status = connector.status();
    let begin = Instant::now();
    connector
        .start(
            ConnectorToken::new(Zeroizing::new("fixture-one".into())).unwrap(),
            begin + STOP_PERIOD,
        )
        .await
        .unwrap();
    time::timeout(
        STOP_PERIOD,
        status.wait_for(|current| *current == Status::Ready),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fs::read(dir.path().join("first")).unwrap(), b"+++");
    assert!(begin.elapsed() >= FIRST_RETRY * 3);
    connector
        .start(
            ConnectorToken::new(Zeroizing::new("fixture-two".into())).unwrap(),
            Instant::now() + STOP_PERIOD,
        )
        .await
        .unwrap();
    time::timeout(
        STOP_PERIOD,
        status.wait_for(|current| *current == Status::Ready),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fs::read(dir.path().join("rotated")).unwrap(), b"+");
    connector.stop(Instant::now() + STOP_PERIOD).await.unwrap();
    assert_eq!(*status.borrow(), Status::Stopped);
    assert!(fs::read_dir(dir.path()).unwrap().all(|file| {
        !file
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(TOKEN_PREFIX)
    }));
    assert!(TcpStream::connect(driver.metrics).await.is_err());
}

#[tokio::test]
async fn occupied_metrics_port_is_reported_and_triggers_unit_cleanup() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let dir = tempfile::tempdir().unwrap();
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let std::net::SocketAddr::V4(metrics) = occupied.local_addr().unwrap() else {
        unreachable!()
    };
    let stopped_units = Arc::new(AtomicUsize::new(0));
    let driver = Driver {
        directory: dir.path().to_owned(),
        metrics,
        uid: rustix::process::geteuid(),
        fixture: None,
        stopped_units: Some(stopped_units.clone()),
        #[cfg(target_os = "linux")]
        service: None,
    };
    let mut connector = Connector::open_driver(driver).await.unwrap();
    let mut status = connector.status();
    let before = stopped_units.load(Ordering::Relaxed);
    connector
        .start(
            ConnectorToken::new(Zeroizing::new("fixture-one".into())).unwrap(),
            Instant::now() + STOP_PERIOD,
        )
        .await
        .unwrap();
    time::timeout(
        STOP_PERIOD,
        status.wait_for(|status| *status == Status::RetryingMetricsPortInUse),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(stopped_units.load(Ordering::Relaxed) > before);
    connector.stop(Instant::now() + STOP_PERIOD).await.unwrap();
    drop(occupied);
}

#[test]
fn install_finishes_a_private_directory_left_by_an_interruption() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("managed");
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let uid = rustix::process::geteuid();
    let gid = rustix::process::Gid::from_raw(fs::metadata(&path).unwrap().gid());
    directory(&path, uid, gid, 0o755).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o755);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(
        directory(&path, uid, gid, 0o755).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}
