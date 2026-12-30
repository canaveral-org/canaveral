use super::*;

#[cfg(target_os = "linux")]
/// How long the supervision loop's own running observation lets the host
/// publish endpoints without a newer one. The loop samples every 200 ms.
const LOCAL_RUNNING_NS: u64 = 3_000_000_000;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    boot: Uuid,
    at: Instant,
    report: ServiceProbeReport,
}

/// The newest result of each check. A result only counts in the boot that
/// made it, and memory outlives every executor of that boot, so neither this
/// row nor [`Acknowledged`] is flushed to the disk.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    work: PermanentWork,
    generation: Uuid,
    rows: [Option<Sample>; 8],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Acknowledged {
    work: PermanentWork,
    generation: Uuid,
    boot: Uuid,
    progress: Option<u64>,
    after: Instant,
    started_at: Instant,
    samples: [u64; 8],
}

fn acknowledgements(
    queue: &Queue,
    intent: &Intent,
    boot: Uuid,
) -> Result<Option<Acknowledged>, Failure> {
    let ack: Option<Acknowledged> = queue.load_live(intent.dispatch.work, "probe-acks")?;
    match ack {
        Some(ack) if ack.work == intent.dispatch.work && ack.generation == intent.generation => {
            Ok((ack.boot == boot).then_some(ack))
        }
        None => Ok(None),
        _ => Err(local("host_executor_probe_ack_conflict")),
    }
}

fn read_samples(queue: &Queue, intent: &Intent) -> Result<Journal, Failure> {
    let work = intent.dispatch.work;
    match queue.load_live::<Journal>(work, "probes")? {
        Some(saved) if saved.work == work && saved.generation == intent.generation => Ok(saved),
        None => Ok(Journal {
            work,
            generation: intent.generation,
            rows: [None; 8],
        }),
        _ => Err(local("host_executor_probe_journal_conflict")),
    }
}

pub(super) fn observed(
    queue: &Queue,
    intent: &Intent,
    progress: Option<RemoteProgress>,
    boot: Uuid,
    now: Instant,
) -> Result<RemoteResult, Failure> {
    let work = intent.dispatch.work;
    let PermanentConfig::Service(service) = &intent.dispatch.spec.workload else {
        return Ok(RemoteResult::Started);
    };
    if service
        .containers
        .iter()
        .all(|member| member.health_check.is_none())
    {
        return Ok(RemoteResult::Started);
    }
    if progress.is_some_and(|progress| progress.work != work) {
        return Err(local("host_executor_probe_ack_conflict"));
    }
    let previous = progress.map(|progress| progress.result);
    let version = progress.map(|progress| progress.sequence);
    let mut ack = acknowledgements(queue, intent, boot)?.unwrap_or(Acknowledged {
        work,
        generation: intent.generation,
        boot,
        progress: None,
        after: now,
        started_at: now,
        samples: [0; 8],
    });
    if ack.progress.is_some() && version < ack.progress {
        // Detached observations can carry an old dispatch. They may use
        // physical evidence but cannot reset committed probe watermarks.
        return Ok(RemoteResult::Started);
    }
    let started = matches!(
        previous,
        Some(RemoteResult::Started | RemoteResult::Probe { .. })
    );
    // The last observation already saw this committed progress, so control
    // did not commit the report made from it, for example a probe refused
    // after the running observation lapsed. Only a running sample can
    // re-establish that observation.
    let uncommitted = version.is_some() && ack.progress == version;
    if ack.progress != version || version.is_none() {
        ack.progress = version;
        match previous {
            Some(RemoteResult::Started) => ack.started_at = now,
            Some(RemoteResult::Probe { sample }) => {
                let slot = ack
                    .samples
                    .get_mut(usize::from(sample.container))
                    .ok_or_else(|| local("host_executor_probe_ack_ordinal"))?;
                *slot = (*slot).max(sample.sequence);
            }
            _ => ack.after = now,
        }
        queue.save_live(work, "probe-acks", &ack)?;
    }
    if !started || uncommitted {
        return Ok(RemoteResult::Started);
    }
    // Control counts a committed probe result as a running sample too, so
    // every report can carry one. Checked containers share this channel:
    // the one with the most results control has not seen goes first.
    let journal = read_samples(queue, intent)?;
    Ok(journal
        .rows
        .iter()
        .flatten()
        .filter_map(|sample| {
            let ordinal = usize::from(sample.report.container);
            let window = service
                .containers
                .get(ordinal)?
                .health_check
                .as_ref()
                .map(report_window_ns)?;
            let seen = *ack.samples.get(ordinal)?;
            (sample.boot == boot
                && sample.at >= ack.after
                && sample.at <= now
                && now.0 - sample.at.0 <= window
                && seen < sample.report.sequence)
                .then_some((
                    sample.report.sequence - seen,
                    std::cmp::Reverse(sample.at),
                    sample,
                ))
        })
        .max_by_key(|(unseen, older, _)| (*unseen, *older))
        .map_or(RemoteResult::Started, |(_, _, sample)| {
            RemoteResult::Probe {
                sample: sample.report,
            }
        }))
}

/// How long a probe result stays reportable: until the next probe of the
/// same check, started one interval later, has had its whole timeout. A
/// shorter window loses results whenever the report cadence and the probe
/// interval fall out of phase.
fn report_window_ns(check: &HealthCheck) -> u64 {
    (u64::from(check.interval_seconds) + u64::from(check.timeout_seconds))
        .saturating_mul(1_000_000_000)
}

/// PostgreSQL's startup packet for a user that must give a password. The
/// server answers with its request for one, and logs nothing when the
/// connection ends there.
#[cfg(any(target_os = "linux", test))]
fn postgresql_hello() -> Vec<u8> {
    let mut body = 196_608_u32.to_be_bytes().to_vec();
    body.extend(b"user\0health\0database\0postgres\0\0");
    let length = u32::try_from(body.len() + 4).expect("short packet");
    [length.to_be_bytes().to_vec(), body].concat()
}

/// Whether a server takes connections, by `pg_isready`'s rule: any answer
/// but "starting up", "shutting down" or "recovering" counts, also a refusal
/// of this user. `None` asks for more bytes.
#[cfg(any(target_os = "linux", test))]
fn postgresql_ready(reply: &[u8]) -> Option<bool> {
    const MAX_REPLY: usize = 4096;
    let (kind, rest) = reply.split_first()?;
    match kind {
        b'R' => Some(true),
        b'E' => {
            let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
            if !(4..=MAX_REPLY).contains(&length) {
                return Some(false);
            }
            let fields = rest.get(4..length)?;
            Some(
                fields
                    .split(|byte| *byte == 0)
                    .find_map(|field| field.strip_prefix(b"C"))
                    .is_some_and(|code| code != b"57P03"),
            )
        }
        _ => Some(false),
    }
}

/// One HTTP request for a health path. The path was checked when the service
/// was accepted, so it cannot end the request line.
#[cfg(any(target_os = "linux", test))]
fn http_question(target: std::net::SocketAddr, path: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: {target}\r\nUser-Agent: canaveral-health-check\r\n\
         Accept: */*\r\nConnection: close\r\n\r\n"
    )
}

/// Whether an HTTP answer has a 2xx status. `None` asks for more bytes.
#[cfg(any(target_os = "linux", test))]
fn http_healthy(reply: &[u8]) -> Option<bool> {
    const FORM: &[u8] = b"HTTP/1.x 2xx";
    let fits = FORM.iter().zip(reply).all(|(form, byte)| match form {
        b'x' => byte.is_ascii_digit(),
        form => form == byte,
    });
    if !fits {
        return Some(false);
    }
    (reply.len() >= FORM.len()).then_some(true)
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use rustix::thread::{move_into_link_name_space, LinkNameSpaceType};
    use std::{
        fs::File,
        net::{Ipv4Addr, SocketAddr},
        os::fd::AsFd,
        thread::JoinHandle,
    };

    /// Whether an answer says that it serves. `None` asks for more bytes.
    type Serves = fn(&[u8]) -> Option<bool>;

    struct Check {
        ordinal: u16,
        port: u16,
        engine: Option<ServiceEngine>,
        path: Option<String>,
        interval: Duration,
        timeout: Duration,
        next: Instant,
        passed_at: Option<Instant>,
        pending: Option<ProbeTask>,
    }

    struct ProbeTask {
        cancel: tokio::sync::oneshot::Sender<()>,
        thread: JoinHandle<Option<(Uuid, Instant, bool)>>,
    }

    pub(in crate::node_enrolment::executor) struct Probes {
        namespace: Arc<File>,
        address: Ipv4Addr,
        journal: Journal,
        checks: Vec<Check>,
    }

    impl Probes {
        pub(in crate::node_enrolment::executor) fn open(
            queue: &Queue,
            intent: &Intent,
            namespace: Arc<File>,
            address: Ipv4Addr,
        ) -> Result<Self, Failure> {
            let (members, engine) = match &intent.dispatch.spec.workload {
                PermanentConfig::Service(service) => {
                    (service.containers.as_slice(), service.engine)
                }
                // A machine has no checks. It answers while it runs.
                PermanentConfig::Vm(_) => (&[][..], None),
                _ => return Err(local("host_executor_workload_unsupported")),
            };
            let mut checks = Vec::new();
            for (index, member) in members.iter().enumerate() {
                let Some(check) = &member.health_check else {
                    continue;
                };
                let port = member
                    .ports
                    .iter()
                    .find(|port| port.name == check.port)
                    .ok_or_else(|| local("host_executor_probe_port_unavailable"))?;
                checks.push(Check {
                    ordinal: u16::try_from(index).expect("replica member ordinal"),
                    port: port.port,
                    engine,
                    path: check.path.clone(),
                    interval: Duration::from_secs(check.interval_seconds.into()),
                    timeout: Duration::from_secs(check.timeout_seconds.into()),
                    next: Instant(0),
                    passed_at: None,
                    pending: None,
                });
            }
            Ok(Self {
                namespace,
                address,
                checks,
                journal: read_samples(queue, intent)?,
            })
        }

        pub(in crate::node_enrolment::executor) fn publication_expiry(
            &self,
            observed_running: Instant,
        ) -> Option<Instant> {
            let mut cutoff = Instant(observed_running.0.saturating_add(LOCAL_RUNNING_NS));
            for check in &self.checks {
                let at = check.passed_at?;
                let window = 3 * check.interval.as_nanos() + check.timeout.as_nanos();
                cutoff = cutoff.min(Instant(at.0.saturating_add(window as u64)));
            }
            Some(cutoff)
        }

        pub(in crate::node_enrolment::executor) fn pass(
            &mut self,
            queue: &Queue,
            intent: &Intent,
        ) -> Result<(), Failure> {
            if self.checks.is_empty() {
                return Ok(());
            }
            let (boot, now) = queue.sample().ok_or_else(crypto_error)?;
            let acknowledged = acknowledgements(queue, intent, boot)?;
            let mut changed = false;
            for check in &mut self.checks {
                let ordinal = usize::from(check.ordinal);
                let slot = &mut self.journal.rows[ordinal];
                if check
                    .pending
                    .as_ref()
                    .is_some_and(|task| task.thread.is_finished())
                {
                    let completed = check.pending.take().expect("completed check");
                    let (sample_boot, at, passed) = completed
                        .thread
                        .join()
                        .ok()
                        .flatten()
                        .unwrap_or((boot, now, false));
                    if passed && sample_boot == boot {
                        check.passed_at = Some(at);
                    }
                    let sequence =
                        slot.map_or(1, |sample| sample.report.sequence.saturating_add(1));
                    tracing::debug!(
                        permit = intent.dispatch.work.permit.id,
                        container = check.ordinal,
                        sequence,
                        passed,
                        "local service probe result"
                    );
                    *slot = Some(Sample {
                        boot: sample_boot,
                        at,
                        report: ServiceProbeReport {
                            version: 1,
                            container: check.ordinal,
                            sequence,
                            passed,
                        },
                    });
                    changed = true;
                }
                if check.pending.is_some()
                    || now < check.next
                    || slot.is_some_and(|sample| {
                        // An unreported result holds back the next probe
                        // for at most one interval, so a slow report
                        // channel still sees every container's checks.
                        sample.boot == boot
                            && u128::from(now.0.saturating_sub(sample.at.0))
                                <= check.interval.as_nanos()
                            && acknowledged
                                .as_ref()
                                .is_none_or(|ack| ack.samples[ordinal] < sample.report.sequence)
                    })
                {
                    continue;
                }
                let namespace = Arc::clone(&self.namespace);
                let target = SocketAddr::from((self.address, check.port));
                let timeout = check.timeout;
                let path = check.path.clone();
                let container = check.ordinal;
                let engine = check.engine;
                check.next = Instant(now.0.saturating_add(check.interval.as_nanos() as u64));
                let clock = queue.clock.clone().ok_or_else(crypto_error)?;
                let (cancel, cancelled) = tokio::sync::oneshot::channel();
                let thread = std::thread::Builder::new()
                    .name("service-probe".into())
                    .spawn(move || {
                        // Only the disposable trusted probe thread enters
                        // this namespace. Its socket uses the attachment IP.
                        let connect = || {
                            move_into_link_name_space(
                                namespace.as_fd(), Some(LinkNameSpaceType::Network),
                            ).map_err(|error| ("setns", Some(error.raw_os_error())))?;
                            let runtime = tokio::runtime::Builder::new_current_thread().enable_all()
                                .build().map_err(|error| ("create_runtime", error.raw_os_error()))?;
                            runtime.block_on(async {
                                tokio::select! {
                                    _ = cancelled => Err(("cancelled", None)),
                                    answered = tokio::time::timeout(timeout, answers(target, engine, path.as_deref())) => {
                                        answered.map_err(|_| ("answer_timeout", None))?
                                            .map_err(|error| ("no_answer", error.raw_os_error()))
                                    }
                                }
                            })
                        };
                        let passed = match connect() {
                            Ok(_) => true,
                            Err((stage, errno)) => {
                                tracing::debug!(container, stage, errno, "service health check failed");
                                false
                            }
                        };
                        let (boot, at) = clock.sample_non_decreasing()?;
                        Some((boot, at, passed))
                    }).map_err(|_| local("host_executor_probe_unavailable"))?;
                check.pending = Some(ProbeTask { cancel, thread });
            }
            if changed {
                queue.save_live(intent.dispatch.work, "probes", &self.journal)?;
            }
            Ok(())
        }
    }

    /// Connects. For a database server, or with a path, also waits until the
    /// answer says that it serves.
    async fn answers(
        target: SocketAddr,
        engine: Option<ServiceEngine>,
        path: Option<&str>,
    ) -> std::io::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(target).await?;
        let (question, serves): (_, Serves) = match (engine, path) {
            (Some(ServiceEngine::Postgresql), _) => (postgresql_hello(), postgresql_ready),
            (None, Some(path)) => (http_question(target, path).into_bytes(), http_healthy),
            (None, None) => return Ok(()),
        };
        stream.write_all(&question).await?;
        let mut reply = Vec::new();
        loop {
            match serves(&reply) {
                Some(true) => return Ok(()),
                Some(false) => return Err(std::io::ErrorKind::InvalidData.into()),
                None if stream.read_buf(&mut reply).await? == 0 => {
                    return Err(std::io::ErrorKind::UnexpectedEof.into())
                }
                None => {}
            }
        }
    }

    impl Drop for Probes {
        fn drop(&mut self) {
            for check in &mut self.checks {
                if let Some(task) = check.pending.take() {
                    let _ = task.cancel.send(());
                    let _ = task.thread.join();
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) use linux::Probes;

#[cfg(test)]
pub(super) fn record_test_sample(
    queue: &Queue,
    intent: &Intent,
    boot: Uuid,
    at: Instant,
    report: ServiceProbeReport,
) {
    let mut journal = read_samples(queue, intent).unwrap();
    journal.rows[usize::from(report.container)] = Some(Sample { boot, at, report });
    queue
        .save_live(intent.dispatch.work, "probes", &journal)
        .unwrap();
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn a_database_is_ready_only_when_it_takes_connections() {
        let error = |code: &str| {
            let fields = format!("SFATAL\0VFATAL\0C{code}\0Mtext\0\0");
            let length = u32::try_from(fields.len() + 4).unwrap().to_be_bytes();
            [b"E".as_slice(), &length, fields.as_bytes()].concat()
        };
        assert_eq!(postgresql_ready(b"R\0\0\0\x17"), Some(true));
        // Starting, stopping and recovering share one code.
        assert_eq!(postgresql_ready(&error("57P03")), Some(false));
        assert_eq!(postgresql_ready(&error("28000")), Some(true));
        assert_eq!(postgresql_ready(b"HTTP/1.1 400"), Some(false));
        assert_eq!(postgresql_ready(b"E\xff\xff\xff\xff"), Some(false));
        let whole = error("57P03");
        for cut in 0..whole.len() {
            assert_eq!(postgresql_ready(&whole[..cut]), None, "{cut}");
        }
        let hello = postgresql_hello();
        assert_eq!(
            hello[..4],
            u32::try_from(hello.len()).unwrap().to_be_bytes()
        );
        assert!(hello.ends_with(b"\0\0"));
    }

    #[test]
    fn an_http_check_asks_for_its_path_and_wants_a_success() {
        let target = "10.0.0.2:8080".parse().unwrap();
        let question = http_question(target, "/health?full=1");
        assert!(question.starts_with("GET /health?full=1 HTTP/1.1\r\nHost: 10.0.0.2:8080\r\n"));
        assert!(question.ends_with("\r\n\r\n") && question.matches("\r\n\r\n").count() == 1);

        for (reply, healthy) in [
            ("HTTP/1.1 200 OK\r\n", Some(true)),
            ("HTTP/1.0 204", Some(true)),
            // The port is open while the program still loads.
            ("HTTP/1.1 503 Service Unavailable\r\n", Some(false)),
            ("HTTP/1.1 301 Moved\r\n", Some(false)),
            ("SSH-2.0-server\r\n", Some(false)),
            ("", None),
            ("HTTP/1.1 2", None),
        ] {
            assert_eq!(http_healthy(reply.as_bytes()), healthy, "{reply:?}");
        }
    }

    #[test]
    fn durable_probe_waits_for_started_and_does_not_repeat_after_restart_or_unknown() {
        let (subject, mut dispatch) = super::super::tests::fixture();
        let work = dispatch.work;
        let PermanentConfig::Service(service) = &mut dispatch.spec.workload else {
            panic!("fixture service");
        };
        service.containers.push(ServiceContainer {
            name: "server".into(),
            image: ImageRef {
                id: Uuid::from_u128(124),
            }
            .into(),
            resources: Resources::default(),
            ports: vec![ServicePort {
                name: "http".into(),
                port: 8080,
                clients: None,
            }],
            health_check: Some(HealthCheck {
                start_period_seconds: 0,
                port: "http".into(),
                interval_seconds: 5,
                timeout_seconds: 1,
                failure_threshold: 1,
                success_threshold: 2,
                path: None,
            }),
            restart_policy: RestartPolicy::Never,
            volumes: Vec::new(),
            secrets: Vec::new(),
            command: None,
            args: None,
            environment: None,
            model: None,
            temporary_folders: None,
        });
        let path = crate::node_enrolment::private_scratch();
        let queue = Queue::open_with_clock(path.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let boot = Uuid::from_u128(37);
        let report = ServiceProbeReport {
            version: 1,
            container: 0,
            sequence: 1,
            passed: true,
        };
        let progress = |sequence, result| {
            Some(RemoteProgress {
                work,
                sequence,
                result,
            })
        };
        assert_eq!(
            observed(
                &queue,
                &intent,
                progress(1, RemoteResult::Accepted),
                boot,
                Instant(1)
            )
            .unwrap(),
            RemoteResult::Started
        );
        let mut samples = read_samples(&queue, &intent).unwrap();
        samples.rows[0] = Some(Sample {
            boot,
            at: Instant(3),
            report,
        });
        queue.save_live(work, "probes", &samples).unwrap();
        assert_eq!(
            observed(
                &queue,
                &intent,
                progress(2, RemoteResult::Started),
                boot,
                Instant(4)
            )
            .unwrap(),
            RemoteResult::Probe { sample: report }
        );
        let reopened = Queue::open_with_clock(queue.root.clone(), subject, None).unwrap();
        assert_eq!(
            observed(
                &reopened,
                &intent,
                progress(3, RemoteResult::Probe { sample: report }),
                boot,
                Instant(5)
            )
            .unwrap(),
            RemoteResult::Started
        );
        samples.rows[0] = Some(Sample {
            boot,
            at: Instant(6),
            report: ServiceProbeReport {
                sequence: 2,
                passed: false,
                ..report
            },
        });
        queue.save_live(work, "probes", &samples).unwrap();
        for (sequence, previous) in [(4, RemoteResult::Unknown), (5, RemoteResult::Started)] {
            assert_eq!(
                observed(
                    &reopened,
                    &intent,
                    progress(sequence, previous),
                    boot,
                    Instant(7)
                )
                .unwrap(),
                RemoteResult::Started
            );
        }
    }

    #[test]
    fn a_probe_is_reported_only_after_started_and_only_from_this_boot() {
        let (subject, mut dispatch) = super::super::tests::fixture();
        let work = dispatch.work;
        let PermanentConfig::Service(service) = &mut dispatch.spec.workload else {
            panic!("fixture service");
        };
        service.containers.push(ServiceContainer {
            name: "server".into(),
            image: ImageRef {
                id: Uuid::from_u128(124),
            }
            .into(),
            resources: Resources::default(),
            ports: vec![ServicePort {
                name: "http".into(),
                port: 8080,
                clients: None,
            }],
            health_check: Some(HealthCheck {
                start_period_seconds: 0,
                port: "http".into(),
                interval_seconds: 5,
                timeout_seconds: 1,
                failure_threshold: 1,
                success_threshold: 2,
                path: None,
            }),
            restart_policy: RestartPolicy::Never,
            volumes: Vec::new(),
            secrets: Vec::new(),
            command: None,
            args: None,
            environment: None,
            model: None,
            temporary_folders: None,
        });
        let path = crate::node_enrolment::private_scratch();
        let queue = Queue::open_with_clock(path.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let boot = Uuid::from_u128(37);
        let report = ServiceProbeReport {
            version: 1,
            container: 0,
            sequence: 1,
            passed: true,
        };
        let progress = |sequence, result| {
            Some(RemoteProgress {
                work,
                sequence,
                result,
            })
        };
        // A fresh sample cannot be reported before control saw Started.
        record_test_sample(&queue, &intent, boot, Instant(5), report);
        assert_eq!(
            observed(
                &queue,
                &intent,
                progress(1, RemoteResult::Accepted),
                boot,
                Instant(5)
            )
            .unwrap(),
            RemoteResult::Started
        );
        // After Started, a sample from another boot is not this replica's.
        record_test_sample(&queue, &intent, Uuid::from_u128(38), Instant(6), report);
        assert_eq!(
            observed(
                &queue,
                &intent,
                progress(2, RemoteResult::Started),
                boot,
                Instant(7)
            )
            .unwrap(),
            RemoteResult::Started
        );
        record_test_sample(&queue, &intent, boot, Instant(6), report);
        assert_eq!(
            observed(
                &queue,
                &intent,
                progress(3, RemoteResult::Started),
                boot,
                Instant(7)
            )
            .unwrap(),
            RemoteResult::Probe { sample: report }
        );
    }

    const SEC: u64 = 1_000_000_000;

    fn checked(checks: &[(u16, u16)]) -> (tempfile::TempDir, Queue, Intent) {
        let (subject, mut dispatch) = super::super::tests::fixture();
        let PermanentConfig::Service(service) = &mut dispatch.spec.workload else {
            panic!("fixture service");
        };
        for (index, (interval, timeout)) in checks.iter().enumerate() {
            service.containers.push(ServiceContainer {
                name: format!("server-{index}"),
                image: ImageRef {
                    id: Uuid::from_u128(124),
                }
                .into(),
                resources: Resources::default(),
                ports: vec![ServicePort {
                    name: "http".into(),
                    port: 8080,
                    clients: None,
                }],
                health_check: Some(HealthCheck {
                    start_period_seconds: 0,
                    port: "http".into(),
                    interval_seconds: *interval,
                    timeout_seconds: *timeout,
                    failure_threshold: 1,
                    success_threshold: 2,
                    path: None,
                }),
                restart_policy: RestartPolicy::Never,
                volumes: Vec::new(),
                secrets: Vec::new(),
                command: None,
                args: None,
                environment: None,
                model: None,
                temporary_folders: None,
            });
        }
        let path = crate::node_enrolment::private_scratch();
        let queue = Queue::open_with_clock(path.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        (path, queue, intent)
    }

    fn sample(container: u16, sequence: Version) -> ServiceProbeReport {
        ServiceProbeReport {
            version: 1,
            container,
            sequence,
            passed: true,
        }
    }

    fn at(
        queue: &Queue,
        intent: &Intent,
        sequence: Version,
        result: RemoteResult,
        now: u64,
    ) -> RemoteResult {
        let progress = RemoteProgress {
            work: intent.dispatch.work,
            sequence,
            result,
        };
        observed(
            queue,
            intent,
            Some(progress),
            Uuid::from_u128(37),
            Instant(now),
        )
        .unwrap()
    }

    /// A health check every few seconds must not cost an SD card a flushed
    /// file for each result and each report of it.
    #[test]
    fn health_checks_leave_the_disk_alone() {
        use std::os::unix::fs::MetadataExt;
        let (_path, mut queue, intent) = checked(&[(5, 3)]);
        let boot = Uuid::from_u128(37);
        let files = |queue: &Queue| {
            std::fs::read_dir(&queue.root)
                .unwrap()
                .map(|entry| entry.unwrap())
                .map(|entry| (entry.file_name(), entry.metadata().unwrap().ino()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let before = files(&queue);
        let flushed = private_file::flushes();
        at(&queue, &intent, 1, RemoteResult::Accepted, SEC);
        let mut previous = RemoteResult::Started;
        for sequence in 1..50 {
            let now = sequence * 5 * SEC;
            record_test_sample(&queue, &intent, boot, Instant(now), sample(0, sequence));
            let reported = at(&queue, &intent, sequence + 1, previous, now + 1);
            assert_eq!(
                reported,
                RemoteResult::Probe {
                    sample: sample(0, sequence)
                }
            );
            previous = reported;
        }
        assert_eq!(files(&queue), before);
        assert_eq!(private_file::flushes(), flushed);
        // The memory-backed directory is gone. Results stay durable, and an
        // older row in memory never hides them.
        let gone = queue.live.clone();
        queue.live = queue.path(intent.dispatch.work, "intent").join("live");
        record_test_sample(&queue, &intent, boot, Instant(250 * SEC), sample(0, 50));
        assert_ne!(files(&queue), before);
        assert_eq!(
            read_samples(&queue, &intent).unwrap().rows[0]
                .unwrap()
                .report,
            sample(0, 50)
        );
        queue.live = gone;
        let work = intent.dispatch.work;
        let row = queue.live_path(work, "probes");
        std::fs::remove_file(&row).unwrap();
        std::fs::create_dir(&row).unwrap();
        assert!(queue.save_live(work, "probes", &0).is_err());
    }

    #[test]
    fn every_report_can_carry_a_probe_result_within_interval_plus_timeout() {
        let (_path, queue, intent) = checked(&[(5, 3)]);
        let boot = Uuid::from_u128(37);
        assert_eq!(
            at(&queue, &intent, 1, RemoteResult::Accepted, SEC),
            RemoteResult::Started
        );
        // Older than the former three-second window, inside interval plus timeout.
        record_test_sample(&queue, &intent, boot, Instant(2 * SEC), sample(0, 1));
        assert_eq!(
            at(&queue, &intent, 2, RemoteResult::Started, 10 * SEC - 1),
            RemoteResult::Probe {
                sample: sample(0, 1)
            }
        );
        // The next report carries the next result: no running sample is
        // forced in between, since control counts a probe result as one.
        record_test_sample(&queue, &intent, boot, Instant(19 * SEC), sample(0, 2));
        let previous = RemoteResult::Probe {
            sample: sample(0, 1),
        };
        assert_eq!(
            at(&queue, &intent, 3, previous, 20 * SEC),
            RemoteResult::Probe {
                sample: sample(0, 2)
            }
        );
        record_test_sample(&queue, &intent, boot, Instant(21 * SEC), sample(0, 3));
        let previous = RemoteResult::Probe {
            sample: sample(0, 2),
        };
        assert_eq!(
            at(&queue, &intent, 4, previous, 29 * SEC + 1),
            RemoteResult::Started
        );
    }

    #[test]
    fn a_report_control_did_not_commit_is_followed_by_a_running_sample() {
        let (_path, queue, intent) = checked(&[(5, 3)]);
        let boot = Uuid::from_u128(37);
        at(&queue, &intent, 1, RemoteResult::Accepted, SEC);
        record_test_sample(&queue, &intent, boot, Instant(2 * SEC), sample(0, 1));
        let probe = RemoteResult::Probe {
            sample: sample(0, 1),
        };
        assert_eq!(
            at(&queue, &intent, 2, RemoteResult::Started, 3 * SEC),
            probe
        );
        // Control refused that probe: progress is still at 2.
        assert_eq!(
            at(&queue, &intent, 2, RemoteResult::Started, 5 * SEC),
            RemoteResult::Started
        );
        assert_eq!(
            at(&queue, &intent, 3, RemoteResult::Started, 7 * SEC),
            probe
        );
    }

    #[test]
    fn checked_containers_take_turns_by_unreported_results() {
        let (_path, queue, intent) = checked(&[(5, 3), (5, 3)]);
        let boot = Uuid::from_u128(37);
        at(&queue, &intent, 1, RemoteResult::Accepted, SEC);
        at(&queue, &intent, 2, RemoteResult::Started, 2 * SEC);
        let acknowledged = |container, sequence| RemoteResult::Probe {
            sample: sample(container, sequence),
        };
        at(&queue, &intent, 3, acknowledged(0, 4), 3 * SEC);
        record_test_sample(&queue, &intent, boot, Instant(10 * SEC), sample(0, 5));
        record_test_sample(&queue, &intent, boot, Instant(11 * SEC), sample(1, 3));
        // Container 1 has two results control has not seen, container 0 one:
        // the younger result goes first so container 1 is not starved.
        assert_eq!(
            at(&queue, &intent, 4, acknowledged(1, 1), 12 * SEC),
            acknowledged(1, 3)
        );
        // With equal arrears the older result goes first.
        record_test_sample(&queue, &intent, boot, Instant(12 * SEC), sample(1, 4));
        assert_eq!(
            at(&queue, &intent, 5, acknowledged(1, 3), 13 * SEC),
            acknowledged(0, 5)
        );
    }
}
