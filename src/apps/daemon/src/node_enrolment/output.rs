use super::*;
use canaverald::container_output::{FRAME_BYTES, POLL_WAIT, Relay, Slot, Tail};

pub(super) const RETAINED_SLOTS: usize = 32;
pub(super) const OFFER_BYTES: usize = 32 * 1024;
/// How long one connection serves reads. It ends well before control closes
/// a connection, so that a read taken at the end can still be answered.
const SESSION: Duration = Duration::from_secs(4);

// A committed natural exit is projected as confirmed absence after cleanup.
#[cfg(test)]
pub(super) fn confirmed_natural_exit_slot(
    work: PermanentWork,
    observed: &[ReplicaReport],
) -> Option<Slot> {
    observed.iter().find(|row| {
        row.permit_id == work.permit.id
            && row.generation == work.generation()
            && row.replica == work.replica
            && row.state == ReplicaState::Stopped
            && row.stop_evidence == Some(StopEvidence::AbsenceConfirmed)
            && row.exits == 1
    })?;
    Some(Slot {
        object: work.object,
        generation: work.generation(),
        replica: work.replica,
        reservation_revision: work.permit.reservation_revision?,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Answer {
    pub(super) slot: Slot,
    pub(super) tail: Tail,
}

/// What a node asked for: `OutputPollV2` when it can serve a session.
pub(super) struct Poll {
    pub(super) retained: Vec<Slot>,
    pub(super) session: bool,
}

pub(super) async fn serve(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    store: &impl Store,
    relay: &Relay,
    controller: NodeActor,
    node: NodeActor,
    organisation_id: Uuid,
    Poll { retained, session }: Poll,
) -> Result<(), Failure> {
    let ends = tokio::time::Instant::now() + SESSION;
    let allowed = |slot: Slot| {
        slot.valid()
            && slot
                .object
                .collection
                .project()
                .is_some_and(|project| project.organisation_id == organisation_id)
    };
    if retained.len() > RETAINED_SLOTS || retained.iter().any(|slot| !allowed(*slot)) {
        return Err(crypto_error());
    }
    let mut expired = tokio::time::timeout(
        Duration::from_millis(500),
        expired(store, controller, node, retained),
    )
    .await
    .unwrap_or_default();
    loop {
        let wait = if session {
            ends.duration_since(tokio::time::Instant::now())
        } else {
            POLL_WAIT
        };
        let job = if wait.is_zero() {
            None
        } else {
            relay.take(node, session, wait).await
        }
        .filter(|job| job.reads.iter().all(|read| allowed(read.slot)));
        let reads = job
            .as_ref()
            .map(|job| job.reads.clone())
            .unwrap_or_default();
        let expired = std::mem::take(&mut expired);
        let more = session && job.is_some();
        let offer = if session {
            Reply::OutputOfferV2 {
                reads,
                expired,
                more,
            }
        } else {
            Reply::OutputOfferV1 { reads, expired }
        };
        write_frame(stream, &offer, OFFER_BYTES).await?;
        if let Some(mut job) = job {
            let mut tails = Vec::with_capacity(job.reads.len());
            for read in job.reads {
                let Answer { slot, tail } = tokio::select! {
                    // A session outlives a reader that went away.
                    () = job.answer.closed(), if !session => return Ok(()),
                    answer = read_frame(stream, FRAME_BYTES) => answer?,
                };
                if slot != read.slot || !tail.valid_host_reply(&read) {
                    return Err(crypto_error());
                }
                tails.push(tail);
            }
            let _ = job.answer.send(Ok(tails));
        }
        if !more {
            return Ok(());
        }
    }
}

async fn expired(
    store: &impl Store,
    controller: NodeActor,
    node: NodeActor,
    retained: Vec<Slot>,
) -> Vec<Slot> {
    let mut expired = Vec::new();
    for slot in retained {
        let result = store
            .read(Query {
                actor: Actor::Node(controller),
                at: 0,
                kind: QueryKind::PermanentExecution {
                    object: slot.object,
                    replica: slot.replica,
                },
            })
            .await;
        let keep = match result {
            Ok(Ok(reply)) => matches!(reply.value, View::PermanentExecution(view)
                if view.reservation.is_some_and(|held| held.node == node && held.generation == slot.generation)
                    && view.reservation_revision == Some(slot.reservation_revision)
                    && view.resource.state == PermanentState::Desired
                    && view.resource.generation == slot.generation
                    && (view.standin || slot.replica < view.resource.spec.replica_count())),
            Ok(Err(ErrorCode::NotFound)) => false,
            _ => true, // A failed control read is not deletion evidence.
        };
        // A slot assigned elsewhere and a nonexistent slot both expire.
        if !keep {
            expired.push(slot);
        }
    }
    expired
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_container::{RunLog, read_runs};
    use canaveral_domain::container_output::{LOG_PAGE_BYTES, LogPage, LogStream};
    use canaverald::container_output::{LogRead, Read, RelayFailure};

    const NODE: NodeActor = NodeActor {
        node_id: Uuid::from_u128(1),
        incarnation: 1,
    };

    fn service_slot(organisation_id: Uuid) -> Slot {
        Slot {
            object: Object {
                id: Uuid::from_u128(3),
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id,
                        project_id: Uuid::from_u128(4),
                    },
                    resource_kind: PermanentKind::Service,
                },
            },
            generation: 1,
            reservation_revision: 1,
            replica: 0,
        }
    }

    fn log_read(slot: Slot, page: Option<&LogPage>) -> Vec<Read> {
        vec![Read {
            slot,
            prefer_exit: false,
            log: Some(LogRead {
                from: page.map(|page| page.next),
                bytes: LOG_PAGE_BYTES,
            }),
        }]
    }

    fn page(result: Result<Vec<Tail>, RelayFailure>) -> LogPage {
        let Ok([Tail::Log { page }]) = result.as_deref() else {
            panic!("expected a page of lines")
        };
        page.clone()
    }

    /// Both real sides of the exchange: several reads on one connection,
    /// with the worst text that a container can write.
    #[tokio::test(start_paused = true)]
    async fn one_session_follows_the_lines_of_a_node() {
        let organisation_id = Uuid::from_u128(2);
        let slot = service_slot(organisation_id);
        let (mut node, mut control) = tokio::io::duplex(8192);
        let (relay, store) = (Relay::default(), MemoryStore::default());
        let log = RunLog::default();
        log.push("web", LogStream::Stdout, b"first\n", 0);
        let runs = [(log.clone(), false)];
        let (served, polled, ()) = tokio::join!(
            async {
                let _: Request = read_frame(&mut control, REQUEST_LIMIT).await.unwrap();
                serve(
                    &mut control,
                    &store,
                    &relay,
                    NODE,
                    NODE,
                    organisation_id,
                    Poll {
                        retained: vec![],
                        session: true,
                    },
                )
                .await
            },
            super::member::serve_output(
                &mut node,
                true,
                vec![],
                |read| {
                    let log = read.log.expect("a read of lines");
                    let page = read_runs(&runs, log.from, log.bytes as usize, 0).unwrap();
                    Tail::Log { page }
                },
                |expired| assert!(expired.is_empty()),
            ),
            async {
                let first = page(relay.read(NODE, log_read(slot, None)).await);
                assert_eq!(first.runs[0].lines[0].text, "first");
                log.push("web", LogStream::Stderr, &[1; 100 * 1024], 0);
                let worst = page(relay.read(NODE, log_read(slot, Some(&first))).await);
                assert!(worst.more && !worst.dropped);
                assert!(worst.runs[0].lines.iter().all(|line| line.partial));
                let rest = page(relay.read(NODE, log_read(slot, Some(&worst))).await);
                assert!(!rest.runs[0].lines.is_empty());
            },
        );
        served.unwrap();
        assert_eq!(polled.unwrap(), super::member::OutputPolled::Served);
    }

    #[tokio::test]
    async fn a_control_node_on_the_previous_version_gets_the_previous_request() {
        let (mut node, mut control) = tokio::io::duplex(8192);
        let (polled, ()) = tokio::join!(
            super::member::serve_output(&mut node, true, vec![], |_| Tail::TailGone, |_| ()),
            async move {
                // It cannot read the request, so it closes the connection.
                let _: serde_json::Value = read_frame(&mut control, REQUEST_LIMIT).await.unwrap();
            },
        );
        assert_eq!(polled.unwrap(), super::member::OutputPolled::Closed);
        let (mut node, mut control) = tokio::io::duplex(8192);
        let slot = service_slot(Uuid::from_u128(2));
        let (polled, ()) = tokio::join!(
            super::member::serve_output(&mut node, false, vec![slot], |_| Tail::TailGone, |_| ()),
            async move {
                let sent: serde_json::Value =
                    read_frame(&mut control, REQUEST_LIMIT).await.unwrap();
                assert_eq!(sent["type"], "output_poll_v1");
                let offer = serde_json::json!({"type": "output_offer_v1",
                    "reads": [{"slot": slot, "prefer_exit": true}], "expired": [slot]});
                write_frame(&mut control, &offer, OFFER_BYTES)
                    .await
                    .unwrap();
                let answer: Answer = read_frame(&mut control, FRAME_BYTES).await.unwrap();
                assert!(matches!(answer.tail, Tail::TailGone));
            },
        );
        assert_eq!(polled.unwrap(), super::member::OutputPolled::Served);
    }

    #[test]
    fn the_largest_offer_fits_its_frame() {
        let slot = Slot {
            generation: Version::MAX,
            reservation_revision: Version::MAX,
            replica: MAX_SERVICE_REPLICAS - 1,
            ..service_slot(Uuid::from_u128(2))
        };
        let offer = Reply::OutputOfferV2 {
            reads: vec![
                Read {
                    slot,
                    prefer_exit: false,
                    log: Some(LogRead {
                        from: Some(canaveral_domain::container_output::LogPosition {
                            run: Uuid::max(),
                            next: u64::MAX,
                        }),
                        bytes: LOG_PAGE_BYTES,
                    }),
                };
                MAX_SERVICE_REPLICAS.into()
            ],
            expired: vec![slot; RETAINED_SLOTS],
            more: true,
        };
        let size = serde_json::to_vec(&offer).unwrap().len();
        assert!(size <= OFFER_BYTES, "{size}");
    }

    #[tokio::test(start_paused = true)]
    async fn output_serve_refuses_foreign_offers_and_invalid_host_answers() {
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };
        let organisation_id = Uuid::from_u128(2);
        let slot = Slot {
            object: Object {
                id: Uuid::from_u128(3),
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id,
                        project_id: Uuid::from_u128(4),
                    },
                    resource_kind: PermanentKind::Service,
                },
            },
            generation: 1,
            reservation_revision: 1,
            replica: 0,
        };
        for case in 0..4 {
            let (mut client, mut server) = tokio::io::duplex(8192);
            let relay = Relay::default();
            let store = MemoryStore::default();
            let other_org = Uuid::from_u128(5);
            let target_org = if case == 0 {
                other_org
            } else {
                organisation_id
            };
            let (result, server, ()) = tokio::join!(
                relay.read(
                    node,
                    vec![Read {
                        slot,
                        prefer_exit: true,
                        log: None,
                    }]
                ),
                serve(
                    &mut server,
                    &store,
                    &relay,
                    node,
                    node,
                    target_org,
                    Poll {
                        retained: vec![],
                        session: false
                    }
                ),
                async {
                    let Reply::OutputOfferV1 { reads, .. } =
                        read_frame(&mut client, OFFER_BYTES).await.unwrap()
                    else {
                        panic!("expected output offer");
                    };
                    if case == 0 {
                        assert!(reads.is_empty());
                        return;
                    }
                    assert_eq!(reads[0].slot, slot);
                    let answer = Answer {
                        slot: if case == 1 {
                            Slot { replica: 1, ..slot }
                        } else {
                            slot
                        },
                        tail: if case == 2 {
                            Tail::HostUnreachable
                        } else {
                            Tail::TailGone
                        },
                    };
                    write_frame(&mut client, &answer, FRAME_BYTES)
                        .await
                        .unwrap();
                },
            );
            match case {
                0 => assert!(server.is_ok() && matches!(result, Err(RelayFailure::Unreachable))),
                1 | 2 => {
                    assert!(server.is_err() && matches!(result, Err(RelayFailure::Unreachable)));
                }
                _ => assert!(
                    server.is_ok() && matches!(result.unwrap().as_slice(), [Tail::TailGone])
                ),
            }
        }
        let (mut stream, _) = tokio::io::duplex(8);
        assert!(
            serve(
                &mut stream,
                &MemoryStore::default(),
                &Relay::default(),
                node,
                node,
                Uuid::from_u128(6),
                Poll {
                    retained: vec![slot],
                    session: false
                }
            )
            .await
            .is_err()
        );
    }
}
