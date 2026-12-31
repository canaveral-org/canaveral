use super::*;
use canaverald::client_stream::{Answer, DIAL_WAIT, OpenFailure, Relay};

pub(super) const ANSWER_BYTES: usize = 64;

/// Answers a host's request with its next offer and, once the host has
/// connected to the copy, hands the API this connection.
pub(super) async fn serve(
    mut stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    relay: &Relay,
    node: NodeActor,
    organisation_id: Uuid,
) -> Result<(), Failure> {
    let mut unexpected = [0; 1];
    let job = tokio::select! {
        biased;
        result = stream.read(&mut unexpected) => return no_early_answer(result),
        job = relay.take(node) => job,
    };
    let job = job.filter(|job| {
        let project = job.offer.work.object.collection.project();
        project.is_some_and(|project| project.organisation_id == organisation_id)
    });
    let Some(mut job) = job else {
        return write_frame(
            &mut stream,
            &Reply::ClientOfferV1 { offer: None },
            REPLY_LIMIT,
        )
        .await;
    };
    // A length alone cannot start a dial. A failed prefix can safely return
    // the job; after beginning the body, even a write error is ambiguous.
    let bytes = serde_json::to_vec(&Reply::ClientOfferV1 {
        offer: Some(job.offer),
    })
    .map_err(|_| local("could not encode node protocol message"))?;
    if bytes.len() > REPLY_LIMIT {
        return Err(local("invalid node protocol message size"));
    }
    let early = tokio::select! {
        biased;
        result = stream.read(&mut unexpected) => Some(result),
        () = std::future::ready(()) => None,
    };
    if let Some(result) = early {
        relay.return_undelivered(job);
        return no_early_answer(result);
    }
    if stream.write_u32(bytes.len() as u32).await.is_err() {
        relay.return_undelivered(job);
        return Err(Failure::Network);
    }
    stream
        .write_all(&bytes)
        .await
        .map_err(|_| Failure::Network)?;
    stream.flush().await.map_err(|_| Failure::Network)?;
    let answer = tokio::select! {
        () = job.abandoned() => return Ok(()),
        answer = tokio::time::timeout(
            DIAL_WAIT + Duration::from_secs(1),
            read_frame(&mut stream, ANSWER_BYTES),
        ) => answer.map_err(|_| Failure::Network)??,
    };
    match answer {
        Answer::Ready => {
            job.ready(stream);
        }
        Answer::Gone => job.failed(OpenFailure::Gone),
        Answer::Refused => job.failed(OpenFailure::Refused),
        Answer::Busy => job.failed(OpenFailure::Busy),
    }
    Ok(())
}

/// Before control sends the offer, the host may only close the stream.
fn no_early_answer(result: std::io::Result<usize>) -> Result<(), Failure> {
    match result {
        Ok(0) => Ok(()),
        Ok(_) => Err(local("unexpected data before client offer")),
        Err(_) => Err(Failure::Network),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaverald::client_stream::Offer;
    use tokio::io::duplex;

    fn offer() -> Offer {
        Offer {
            work: PermanentWork {
                object: Object {
                    collection: Collection::Permanent {
                        project: ProjectScope {
                            organisation_id: Uuid::from_u128(1),
                            project_id: Uuid::from_u128(2),
                        },
                        resource_kind: PermanentKind::Service,
                    },
                    id: Uuid::from_u128(3),
                },
                replica: 0,
                permit: ReportPermit {
                    id: 1,
                    reservation_revision: Some(1),
                    protection: PermanentProtection::Local,
                    node: NodeActor {
                        node_id: Uuid::from_u128(4),
                        incarnation: 1,
                    },
                    generation: 1,
                },
            },
            door: ClientDoor::Port(5432),
        }
    }

    async fn delivered(relay: &Relay, offer: Offer, organisation: Uuid) {
        let (server, mut host) = duplex(4096);
        let host = async {
            let reply: Reply = read_frame(&mut host, REPLY_LIMIT).await.unwrap();
            assert!(matches!(reply, Reply::ClientOfferV1 { offer: Some(value) } if value == offer));
            write_frame(&mut host, &Answer::Ready, ANSWER_BYTES)
                .await
                .unwrap();
        };
        let (served, ()) =
            tokio::join!(serve(server, relay, offer.work.node(), organisation), host);
        served.unwrap();
    }

    #[tokio::test]
    async fn a_closed_waiting_client_poll_leaves_the_offer_for_the_next_host_poll() {
        let relay = Relay::default();
        let offer = offer();
        let organisation = Uuid::from_u128(1);
        let (server, host) = duplex(4096);
        let stale = serve(server, &relay, offer.work.node(), organisation);
        tokio::pin!(stale);
        assert!(futures_util::poll!(stale.as_mut()).is_pending());
        drop(host);

        let pending = relay.open(offer);
        tokio::pin!(pending);
        assert!(futures_util::poll!(pending.as_mut()).is_pending());
        stale.await.unwrap();

        let (opened, ()) = tokio::join!(pending, delivered(&relay, offer, organisation));
        drop(opened.expect("the stale poll must leave the offer for the next poll"));
    }

    #[tokio::test]
    async fn a_client_offer_with_only_a_partial_length_returns_to_the_queue() {
        let relay = Relay::default();
        let offer = offer();
        let organisation = Uuid::from_u128(1);
        let (server, mut host) = duplex(1);
        let host = async {
            host.read_u8().await.unwrap();
            drop(host);
        };
        let open = async {
            let (served, ()) =
                tokio::join!(serve(server, &relay, offer.work.node(), organisation), host);
            assert!(served.is_err());
            delivered(&relay, offer, organisation).await;
        };
        let (opened, ()) = tokio::join!(relay.open(offer), open);
        drop(opened.expect("sending a length cannot have started a dial"));
    }

    #[tokio::test]
    async fn a_delivered_client_offer_is_never_requeued() {
        let relay = Relay::default();
        let offer = offer();
        let (server, mut host) = duplex(4096);
        let host = async {
            let reply: Reply = read_frame(&mut host, REPLY_LIMIT).await.unwrap();
            assert!(matches!(reply, Reply::ClientOfferV1 { offer: Some(value) } if value == offer));
            drop(host);
        };
        let (opened, served, ()) = tokio::join!(
            relay.open(offer),
            serve(server, &relay, offer.work.node(), Uuid::from_u128(1)),
            host,
        );
        assert!(matches!(opened, Err(OpenFailure::Unreachable)));
        assert!(served.is_err());
        assert!(futures_util::poll!(std::pin::pin!(relay.take(offer.work.node()))).is_pending());
    }
}
