//! The daemon in these tests is hostile unless a test says otherwise.
use super::super::tests::fixture;
use super::*;
use crate::node_enrolment::placement::Executor as _;

struct Host {
    // Removed last, after the door stops answering.
    _directory: tempfile::TempDir,
    socket: PathBuf,
    queue: Queue,
    served: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Host {
    fn new(subject: SubjectId) -> Self {
        // Unix socket paths are short, so stay out of a deep temporary path.
        let directory = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        // The queue refuses the macOS alias of the temporary directory.
        let root = directory.path().canonicalize().unwrap();
        let queue = Queue::open_with_clock(root.join("queue"), subject, None).unwrap();
        Self {
            socket: root.join("executor.sock"),
            queue,
            served: None,
            _directory: directory,
        }
    }

    fn served_to(subject: SubjectId, account: u32) -> Self {
        let mut host = Self::new(subject);
        host.serve(account);
        host
    }

    fn door(&self) -> Served {
        Served {
            socket: self.socket.clone(),
            daemon: Daemon {
                account: own(),
                group: rustix::process::getegid().as_raw(),
            },
        }
    }

    fn bind(&self, moves: bool) -> std::io::Result<UnixListener> {
        self.door().bind(Offer {
            containers: Availability::Ready,
            moves,
            ..Offer::default()
        })
    }

    fn serve(&mut self, account: u32) {
        let listener = self.bind(false).unwrap();
        self.served = Some(tokio::spawn(serve(
            listener,
            account,
            self.queue.clone(),
            #[cfg(target_os = "linux")]
            async {
                None
            },
        )));
    }

    fn stop(&mut self) {
        if let Some(served) = self.served.take() {
            served.abort();
        }
    }

    fn client(&self) -> Client {
        Client::new(self.socket.clone(), own())
    }

    fn rows(&self) -> usize {
        std::fs::read_dir(&self.queue.root).unwrap().count()
    }

    /// Send bytes as they are and return whatever the executor answers.
    async fn raw(&self, length: u32, body: &[u8]) -> Vec<u8> {
        let mut connection = UnixStream::connect(&self.socket).await.unwrap();
        connection.write_u32(length).await.unwrap();
        // The executor may already have hung up on the length alone.
        let _ = connection.write_all(body).await;
        let _ = connection.shutdown().await;
        let mut answer = Vec::new();
        let _ = connection.read_to_end(&mut answer).await;
        answer
    }
}

fn own() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn with_permit(dispatch: &RemoteDispatch, id: u64) -> RemoteDispatch {
    let mut other = dispatch.clone();
    other.work.permit.id = id;
    other
}

#[tokio::test]
async fn the_three_calls_reach_the_executors_own_queue() {
    let (subject, dispatch) = fixture();
    let host = Host::served_to(subject, own());
    let client = host.client();
    assert_eq!(client.start(&dispatch).await, RemoteResult::Unknown);
    let intent = host.queue.intent(&dispatch).unwrap().unwrap();
    assert_eq!(client.observe(&dispatch).await, RemoteResult::Unknown);
    host.queue.refuse(&intent, "fixture").unwrap();
    assert_eq!(client.observe(&dispatch).await, refused());
    let progress = RemoteProgress {
        work: dispatch.work,
        sequence: 2,
        result: refused(),
    };
    assert!(!host.queue.retirement_confirmed(&intent, &[]));
    // The acknowledgement blocks, as it does in the placement loop.
    tokio::task::spawn_blocking(move || client.acknowledge_terminal(progress))
        .await
        .unwrap()
        .unwrap();
    assert!(host.queue.retirement_confirmed(&intent, &[]));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn unavailable_tunnel_startup_keeps_the_executor_socket_serving() {
    let (subject, dispatch) = fixture();
    let mut host = Host::new(subject);
    let listener = host.bind(false).unwrap();
    let (finish, held) = tokio::sync::oneshot::channel();
    let (reported, completed) = tokio::sync::oneshot::channel();
    host.served = Some(tokio::spawn(serve(
        listener,
        own(),
        host.queue.clone(),
        async move {
            held.await.unwrap();
            reported.send(()).unwrap();
            None
        },
    )));
    let client = host.client();
    let tunnel_status = || client.exchange(Call::TunnelV1 { update: None });
    assert_eq!(tunnel_status().await, Some(Answer::Tunnel { ready: None }));
    assert_eq!(client.start(&dispatch).await, RemoteResult::Unknown);
    assert!(host.queue.intent(&dispatch).unwrap().is_some());

    finish.send(()).unwrap();
    completed.await.unwrap();
    let second = with_permit(&dispatch, dispatch.work.permit.id + 1);
    assert_eq!(tunnel_status().await, Some(Answer::Tunnel { ready: None }));
    assert_eq!(client.start(&second).await, RemoteResult::Unknown);
    assert!(host.queue.intent(&second).unwrap().is_some());
}

#[tokio::test]
async fn another_account_is_refused_before_its_call_is_read() {
    let (subject, dispatch) = fixture();
    let host = Host::served_to(subject, own() + 1);
    assert_eq!(host.client().start(&dispatch).await, RemoteResult::Unknown);
    assert_eq!(host.rows(), 0);
    let client = host.client();
    let progress = RemoteProgress {
        work: dispatch.work,
        sequence: 2,
        result: refused(),
    };
    assert!(
        tokio::task::spawn_blocking(move || client.acknowledge_terminal(progress))
            .await
            .unwrap()
            .is_err()
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_check_finds_an_executor_that_takes_no_work() {
    let (subject, _) = fixture();
    let mut host = Host::new(subject);
    let ask = |host: &Host, organisation| {
        super::super::Check {
            queue: host.queue.root.clone(),
            config: PathBuf::new(),
            socket: host.socket.clone(),
            within: 4,
        }
        .ask(organisation)
    };
    let organisation = Some(Uuid::from_u128(5));
    // Until the organisation is known, the executor only waits for it.
    let door = host.door();
    let waits = tokio::spawn(async move {
        socket::waiting(Some(&door), std::future::pending::<()>()).await;
    });
    assert_eq!(ask(&host, None).await.unwrap()["ready"], false);
    waits.abort();
    let _ = waits.await;
    assert!(!socket::is_waiting(&host.socket, Duration::from_secs(2)).await);
    assert!(ask(&host, organisation).await.is_err());
    // One that hangs takes the connection and answers nothing.
    let silent = host.bind(false).unwrap();
    assert!(ask(&host, organisation).await.is_err());
    drop(silent);
    // The daemon has another account here, as on a real host.
    host.serve(own() + 1);
    // What the executor does while somebody asks: whether it goes through its
    // queue, and what a look at containerd finds.
    for (passes, looks, owns, ready) in [
        (false, None, true, false),
        (true, None, true, false),
        (false, Some(true), true, false),
        (true, Some(false), true, false),
        (true, Some(true), false, false),
        (true, Some(true), true, true),
        // It hung just after all that.
        (false, None, true, false),
    ] {
        host.queue.turns.owns.store(owns, Ordering::SeqCst);
        let turns = Arc::clone(&host.queue.turns);
        let works = tokio::spawn(async move {
            loop {
                if passes {
                    turns.passed();
                }
                if let Some(works) = looks.filter(|_| turns.asked.swap(false, Ordering::SeqCst)) {
                    turns.looked(works);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let found = socket::is_ready(host.socket.clone(), Duration::from_secs(1)).await;
        assert_eq!(found, ready, "{passes} {looks:?} {owns}");
        works.abort();
        let _ = works.await;
    }
}

#[tokio::test]
async fn the_daemon_refuses_a_socket_of_another_account() {
    let (subject, dispatch) = fixture();
    let host = Host::served_to(subject, own());
    let client = Client::new(host.socket.clone(), own() + 1);
    assert_eq!(client.start(&dispatch).await, RemoteResult::Unknown);
    assert_eq!(host.rows(), 0);
}

#[tokio::test]
async fn a_replayed_or_altered_launch_never_replaces_the_first() {
    let (subject, dispatch) = fixture();
    let host = Host::served_to(subject, own());
    let client = host.client();
    client.start(&dispatch).await;
    let first = host.queue.intent(&dispatch).unwrap().unwrap();
    assert_eq!(client.start(&dispatch).await, RemoteResult::Unknown);

    let mut altered = dispatch.clone();
    altered.spec.name.push_str("-altered");
    let mut other_images = dispatch.clone();
    other_images
        .images
        .values_mut()
        .next()
        .unwrap()
        .manifest
        .digest = format!("sha256:{}", "b".repeat(64));
    let mut other_project = dispatch.clone();
    let Collection::Permanent { project, .. } = &mut other_project.work.object.collection else {
        unreachable!()
    };
    project.project_id = Uuid::from_u128(99);
    other_project.assignment_id =
        permanent_assignment(other_project.work.object, other_project.work.replica);
    for altered in [altered, other_images, other_project] {
        assert_eq!(client.start(&altered).await, RemoteResult::Unknown);
        assert_eq!(client.observe(&altered).await, RemoteResult::Unknown);
        assert_eq!(host.queue.intent(&dispatch).unwrap().as_ref(), Some(&first));
    }
    assert_eq!(host.rows(), 1);
}

#[tokio::test]
async fn a_launch_for_another_node_is_refused() {
    let (subject, dispatch) = fixture();
    let host = Host::served_to(subject, own());
    let mut foreign = dispatch.clone();
    foreign.work.permit.node.node_id = Uuid::from_u128(77);
    let mut earlier = dispatch.clone();
    earlier.work.permit.node.incarnation -= 1;
    let mut assignment = dispatch;
    assignment.assignment_id = Uuid::from_u128(78);
    for dispatch in [foreign, earlier, assignment] {
        assert_eq!(host.client().start(&dispatch).await, refused());
    }
    assert_eq!(host.rows(), 0);
}

#[tokio::test]
async fn a_call_cannot_name_a_path() {
    let (subject, dispatch) = fixture();
    let host = Host::served_to(subject, own());
    let exact = serde_json::to_value(Call::StartV1 {
        dispatch: Box::new(dispatch.clone()),
    })
    .unwrap();
    let mut queue = exact.clone();
    queue["queue"] = "/tmp/elsewhere".into();
    let mut permit = exact.clone();
    permit["dispatch"]["work"]["permit"]["id"] = "../../elsewhere".into();
    let mut call = exact.clone();
    call["call"] = "run_v1".into();
    for hostile in [queue, permit, call] {
        assert_ne!(hostile, exact);
        let body = serde_json::to_vec(&hostile).unwrap();
        assert!(host.raw(body.len() as u32, &body).await.is_empty());
        assert_eq!(host.rows(), 0);
    }
    // The same bytes without the change are a valid call.
    let body = serde_json::to_vec(&exact).unwrap();
    assert!(!host.raw(body.len() as u32, &body).await.is_empty());
    assert!(host.queue.intent(&dispatch).unwrap().is_some());
}

#[tokio::test]
async fn an_oversized_or_cut_call_is_dropped_and_the_next_one_answered() {
    let (subject, dispatch) = fixture();
    let host = Host::served_to(subject, own());
    let over = FRAME_LIMIT as u32 + 1;
    assert!(
        host.raw(over, &vec![b' '; FRAME_LIMIT + 1])
            .await
            .is_empty()
    );
    assert!(host.raw(u32::MAX, b"{}").await.is_empty());
    assert!(host.raw(0, b"").await.is_empty());
    assert!(host.raw(100, b"{\"call\":").await.is_empty());
    let deep = "[".repeat(FRAME_LIMIT);
    assert!(
        host.raw(deep.len() as u32, deep.as_bytes())
            .await
            .is_empty()
    );
    assert_eq!(host.rows(), 0);
    host.client().start(&dispatch).await;
    assert!(host.queue.intent(&dispatch).unwrap().is_some());
}

#[tokio::test]
async fn a_silent_caller_cannot_hold_the_socket() {
    let (subject, dispatch) = fixture();
    let host = Host::served_to(subject, own());
    let silent = UnixStream::connect(&host.socket).await.unwrap();
    let asked = std::time::Instant::now();
    host.client().start(&dispatch).await;
    assert!(host.queue.intent(&dispatch).unwrap().is_some());
    assert!(asked.elapsed() < EXCHANGE_BOUND);
    drop(silent);
}

#[tokio::test]
async fn a_flood_of_launches_is_held_at_the_limit() {
    let (subject, dispatch) = fixture();
    let host = Host::served_to(subject, own());
    for id in 1..=KEPT_LAUNCHES as u64 {
        host.queue.enqueue(&with_permit(&dispatch, id)).unwrap();
    }
    let client = host.client();
    let next = with_permit(&dispatch, KEPT_LAUNCHES as u64 + 1);
    assert_eq!(client.start(&next).await, RemoteResult::Unknown);
    assert!(host.queue.intent(&next).unwrap().is_none());
    // A launch it already keeps is still confirmed.
    let kept = with_permit(&dispatch, 1);
    assert_eq!(client.start(&kept).await, RemoteResult::Unknown);
    // Only a launch that ran and finished makes room. A refused one was
    // never admitted by control, so it cannot free a place for another.
    let generation = host.queue.intent(&kept).unwrap().unwrap().generation;
    let mut cut = recovery::Cut::<Uuid>::new(generation);
    for (done, may_have_started) in [(false, true), (true, false), (true, true)] {
        client.observe(&next).await;
        assert!(host.queue.intent(&next).unwrap().is_none());
        (cut.done, cut.may_have_started) = (done, may_have_started);
        save(&host.queue.path(kept.work, "execution"), &cut, true).unwrap();
    }
    client.observe(&next).await;
    assert!(host.queue.intent(&next).unwrap().is_some());
}

/// The daemon restarts before the executor has received the launch, so the
/// next process only ever observes it.
#[tokio::test]
async fn a_launch_lost_before_a_daemon_restart_is_handed_over_once() {
    let (subject, dispatch) = fixture();
    let progress = |result| {
        Some(RemoteProgress {
            work: dispatch.work,
            sequence: 2,
            result,
        })
    };
    let reported = |result| RemoteDispatch {
        progress: progress(result),
        ..dispatch.clone()
    };
    let cleanup = |result| {
        let mut cleanup = reported(result);
        cleanup.images.clear();
        cleanup
    };
    let host = Host::served_to(subject, own());
    // Control heard of a start, so an observation starts nothing.
    for started in [
        reported(RemoteResult::Started),
        cleanup(RemoteResult::Started),
    ] {
        assert_eq!(host.client().observe(&started).await, RemoteResult::Unknown);
        assert_eq!(host.rows(), 0);
    }
    for lost in [
        dispatch.clone(),
        reported(RemoteResult::Accepted),
        reported(RemoteResult::Unknown),
        // Replaced before it arrived. The executor's refusal frees it.
        cleanup(RemoteResult::Unknown),
    ] {
        let client = host.client();
        assert_eq!(client.observe(&lost).await, RemoteResult::Unknown);
        let intent = host.queue.bound_intent(&dispatch).unwrap().unwrap();
        // The next process repeats it. The executor keeps the first launch
        // and answers with its result.
        host.queue.refuse(&intent, "fixture").unwrap();
        assert_eq!(host.client().observe(&lost).await, refused());
        // Asking for the cleanup of a launch that did arrive changes nothing.
        let replaced = cleanup(RemoteResult::Unknown);
        assert_eq!(host.client().observe(&replaced).await, refused());
        assert_eq!(host.queue.bound_intent(&dispatch).unwrap(), Some(intent));
        for row in ["intent", "receipt"] {
            std::fs::remove_file(host.queue.path(dispatch.work, row)).unwrap();
        }
        client.observe(&lost).await;
        assert_eq!(host.rows(), 0);
    }
}

#[tokio::test]
async fn a_launch_sent_while_the_executor_is_down_is_handed_over_later() {
    let (subject, dispatch) = fixture();
    let mut host = Host::new(subject);
    let client = host.client();
    assert_eq!(client.start(&dispatch).await, RemoteResult::Unknown);
    assert_eq!(client.observe(&dispatch).await, RemoteResult::Unknown);
    assert_eq!(host.rows(), 0);
    host.serve(own());
    assert_eq!(client.observe(&dispatch).await, RemoteResult::Unknown);
    let intent = host.queue.intent(&dispatch).unwrap().unwrap();
    // It is confirmed now, so an observation no longer starts anything.
    std::fs::remove_file(host.queue.path(dispatch.work, "intent")).unwrap();
    client.observe(&dispatch).await;
    assert_eq!(host.rows(), 0);

    // A restarted executor replaces its own stale socket.
    save(&host.queue.path(dispatch.work, "intent"), &intent, false).unwrap();
    host.stop();
    host.serve(own());
    host.queue.refuse(&intent, "fixture").unwrap();
    assert_eq!(client.observe(&dispatch).await, refused());
}

#[tokio::test]
async fn the_socket_opens_only_in_a_directory_the_executor_controls() {
    let (subject, _) = fixture();
    let host = Host::new(subject);
    let mode = |path: &Path| std::fs::metadata(path).unwrap().mode() & 0o7777;
    drop(host.bind(false).unwrap());
    assert_eq!(mode(&host.socket), 0o660);

    std::fs::remove_file(&host.socket).unwrap();
    std::fs::write(&host.socket, b"not a socket").unwrap();
    assert!(host.bind(false).is_err());
    assert_eq!(std::fs::read(&host.socket).unwrap(), b"not a socket");
    std::fs::remove_file(&host.socket).unwrap();

    let directory = host.socket.parent().unwrap();
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(host.bind(false).is_err());
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();

    // A directory above it that others can change, and a link on the way.
    let above = directory.join("above");
    let below = above.join("own");
    std::fs::create_dir_all(&below).unwrap();
    std::fs::set_permissions(&below, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&above, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(own_directory(&below.join("file")).is_ok());
    std::os::unix::fs::symlink(&above, directory.join("link")).unwrap();
    assert!(own_directory(&directory.join("link/own/file")).is_err());
    std::fs::set_permissions(&above, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(own_directory(&below.join("file")).is_err());
}

/// A daemon that cannot open the queue still learns what its executor does,
/// and reports nothing on doubt.
#[tokio::test]
async fn the_daemon_learns_the_features_of_the_executor_on_its_socket() {
    let (subject, _) = fixture();
    let host = Host::new(subject);
    let features = |account| canaverald::executor_features_beside(&host.socket, account);
    let containers = Offer {
        containers: Availability::Ready,
        ..Offer::default()
    };
    let all = super::super::features(containers);
    assert!(features(own()).is_empty());
    drop(host.bind(false).unwrap());
    assert_eq!(features(own()), all);
    assert!(features(own() + 1).is_empty());
    // It can start to run machines while its socket stays open.
    host.door()
        .publish_features(Offer {
            machines: Availability::Ready,
            ..containers
        })
        .unwrap();
    let with_machines = features(own());
    assert!(with_machines.contains(SERVICE_IMAGE_FEATURE));
    assert!(!with_machines.contains(VM_RUNTIME_ABSENT));
    assert!(with_machines.contains(canaveral_domain::LINUX_VM_FEATURE));
    // An older executor opens the socket again and leaves the newer file.
    std::fs::remove_file(&host.socket).unwrap();
    assert!(features(own()).is_empty());
    // File times move in steps of a few milliseconds; a restart takes longer.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let older = UnixListener::bind(&host.socket).unwrap();
    assert!(features(own()).is_empty());
    drop(older);
    drop(host.bind(false).unwrap());
    assert_eq!(features(own()), all);
    // A host with volumes on the cluster network can also move them.
    std::fs::remove_file(&host.socket).unwrap();
    drop(host.bind(true).unwrap());
    let mut moving: BTreeSet<String> = all;
    moving.insert(VOLUME_MOVE_FEATURE.into());
    assert_eq!(features(own()), moving);
    let file = host
        .socket
        .with_file_name(canaverald::EXECUTOR_FEATURES_FILE);
    std::fs::remove_file(&file).unwrap();
    assert!(features(own()).is_empty());
    // An executor that cannot write the file still answers its daemon.
    std::fs::create_dir(&file).unwrap();
    drop(host.bind(false).unwrap());
    assert!(features(own()).is_empty());
}

/// The internet comes and goes while the executor runs, and the file that
/// says so also names the virtual machines and the moving of volumes.
#[tokio::test]
async fn a_change_of_the_internet_keeps_the_virtual_machines() {
    let (subject, _) = fixture();
    let host = Host::new(subject);
    let door = host.door();
    let both = Offer {
        containers: Availability::Ready,
        machines: Availability::Ready,
        moves: true,
        internet: false,
    };
    let _listener = door.bind(both).unwrap();
    for internet in [false, true, false] {
        door.publish_features(Offer { internet, ..both }).unwrap();
        let features = canaverald::executor_features_beside(&host.socket, own());
        assert!(features.contains(LINUX_VM_FEATURE));
        assert!(features.contains(VOLUME_MOVE_FEATURE));
        assert_eq!(features.contains(INTERNET_READY_FEATURE), internet);
    }
}

/// The kernel's own account checks, with the executor as root and callers
/// under other accounts. The fixture script runs it with root rights.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "needs root to act as several accounts"]
async fn only_the_daemons_account_gets_through() {
    use rustix::fs::{Gid, Uid, chown};
    use rustix::thread::{set_thread_groups, set_thread_res_gid, set_thread_res_uid};
    const DAEMON: u32 = 65_533;
    const OTHER: u32 = 65_532;

    /// Run `act` on a thread that has only this account and group.
    fn as_account<T: Send + 'static>(
        account: u32,
        group: u32,
        act: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        std::thread::spawn(move || {
            let (uid, gid) = (Uid::from_raw(account), Gid::from_raw(group));
            set_thread_groups(&[]).unwrap();
            set_thread_res_gid(gid, gid, gid).unwrap();
            set_thread_res_uid(uid, uid, uid).unwrap();
            act()
        })
        .join()
        .unwrap()
    }

    assert_eq!(own(), 0, "run this test as root");
    let (subject, dispatch) = fixture();
    let host = Host::new(subject);
    let directory = host.socket.parent().unwrap().to_owned();
    chown(&directory, None, Some(Gid::from_raw(DAEMON))).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o750)).unwrap();
    let served = Served {
        socket: host.socket.clone(),
        daemon: Daemon {
            account: DAEMON,
            group: DAEMON,
        },
    };
    let served = tokio::spawn(serve(
        served
            .bind(Offer {
                containers: Availability::Ready,
                ..Offer::default()
            })
            .unwrap(),
        DAEMON,
        host.queue.clone(),
        async { None },
    ));
    let start = |account, group| {
        let client = host.client();
        let call = Call::StartV1 {
            dispatch: Box::new(dispatch.clone()),
        };
        tokio::task::spawn_blocking(move || {
            as_account(account, group, move || client.exchange_blocking(&call))
        })
    };
    // No group, the right group under another account, and root itself.
    for (account, group) in [(OTHER, OTHER), (OTHER, DAEMON), (0, 0)] {
        assert_eq!(start(account, group).await.unwrap(), None);
        assert_eq!(host.rows(), 0);
    }
    assert_eq!(
        start(DAEMON, DAEMON).await.unwrap(),
        Some(Answer::Result {
            result: RemoteResult::Unknown
        })
    );
    assert!(host.queue.intent(&dispatch).unwrap().is_some());
    let socket = host.socket.clone();
    let features = move || canaverald::executor_features_beside(&socket, 0);
    assert!(as_account(OTHER, OTHER, features.clone()).is_empty());
    assert_eq!(
        as_account(DAEMON, DAEMON, features),
        super::super::features(Offer {
            containers: Availability::Ready,
            ..Offer::default()
        })
    );
    // The daemon can ask for a launch but neither read nor replace one, nor
    // change what its executor says it can do.
    let (queue, socket) = (host.queue.root.clone(), host.socket.clone());
    as_account(DAEMON, DAEMON, move || {
        let features = socket.with_file_name(canaverald::EXECUTOR_FEATURES_FILE);
        assert!(std::fs::write(&features, b"[]").is_err());
        assert!(std::fs::remove_file(&features).is_err());
        assert!(std::fs::read_dir(&queue).is_err());
        assert!(std::fs::write(queue.join("9-intent.json"), b"{}").is_err());
        assert!(std::fs::rename(&queue, queue.with_file_name("moved")).is_err());
        assert!(std::fs::remove_file(&socket).is_err());
    });
    served.abort();

    // The guard for the mesh worker, which has the daemon's account.
    let path = directory.join("project-guard.json");
    let guard = mesh::ProjectGuard {
        boot: Uuid::from_u128(1),
        device: 2,
        inode: 3,
    };
    guard.publish(&path, Some(DAEMON)).unwrap();
    let read = |account, group| {
        let path = path.clone();
        as_account(account, group, move || mesh::ProjectGuard::approved(&path))
    };
    assert_eq!(read(DAEMON, DAEMON), Some(guard));
    assert_eq!(read(OTHER, OTHER), None);
    let kept = path.clone();
    as_account(DAEMON, DAEMON, move || {
        assert!(std::fs::write(&kept, b"{}").is_err());
        assert!(std::fs::remove_file(&kept).is_err());
    });
    // Root reads the daemon's report, and nobody else's in its place.
    let report = directory.join("report.json");
    save(&report, &7, false).unwrap();
    for (owner, expected) in [(DAEMON, true), (OTHER, false)] {
        chown(&report, Some(Uid::from_raw(owner)), None).unwrap();
        let read = load_from::<u32>(&report, DAEMON);
        assert_eq!(read.is_ok_and(|report| report == Some(7)), expected);
    }
}
