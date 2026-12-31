//! How a machine sends what it measured to the control nodes.
//!
//! The machine calls, like for everything else on the control port. Control
//! answers with what it already has and when it wants to hear more, and the
//! machine sends the rest. A control node that restarted gets the last hour
//! again that way. A control node of an earlier version does not know the
//! request and closes the connection; the machine then tries again later.

use super::*;
use canaverald::{
    container_output::Slot,
    metrics::{BATCH_BYTES, Batch, EVERY, Hub, IDLE, Local, MAX_COPIES, Machine, Meter, Part},
};
use std::time::Instant;

/// The longest pause that a control node can ask for.
const LONGEST: u64 = 300;

pub(super) async fn serve(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    hub: &Hub,
    node: NodeActor,
    organisation: Option<Uuid>,
    part: Part,
    node_now: u64,
) -> Result<(), Failure> {
    let (after, seconds) = hub.wanted(node, part, node_now, now());
    write_frame(
        stream,
        &Reply::MetricsOfferV1 { after, seconds },
        REPLY_LIMIT,
    )
    .await?;
    let batch: Batch = read_frame(stream, BATCH_BYTES).await?;
    let foreign = |slot: &Slot| {
        !slot.valid()
            || organisation.is_none()
            || slot
                .object
                .collection
                .project()
                .map(|project| project.organisation_id)
                != organisation
    };
    // Only the part that was announced, and only copies of the organisation
    // that this machine works for.
    let misplaced = match part {
        Part::Machine => !batch.copies.is_empty(),
        Part::Copies => !batch.machine.is_empty(),
    };
    if misplaced
        || batch.copies.len() > MAX_COPIES
        || batch.copies.iter().any(|(slot, _)| foreign(slot))
    {
        return Err(crypto_error());
    }
    hub.record(node, batch, now());
    Ok(())
}

/// Measures this machine every few seconds, for as long as the process runs.
/// A control node keeps its own numbers without a message.
pub(crate) async fn measure_machine(
    state_dir: &Path,
    local: &Local,
    own: Option<(&Hub, NodeActor)>,
) {
    let machine = Machine::new(state_dir);
    let mut meter = Meter::default();
    loop {
        let at = canaverald::metrics::next_round().await;
        let read = machine.clone();
        // A disk that does not answer holds up only this reader.
        let Ok(reading) = tokio::task::spawn_blocking(move || read.read()).await else {
            continue;
        };
        let Some(reading) = reading else {
            // This system is not measured at all.
            return std::future::pending().await;
        };
        let sample = meter
            .measure(vec![((), reading)], Instant::now(), at)
            .pop()
            .map(|((), sample)| sample);
        local.record(sample, Vec::new(), at);
        if let Some((hub, node)) = own {
            hub.record_local(node, local, at);
        }
    }
}

/// Sends what the daemon measured, as the node in its own state.
pub(crate) async fn send_machine(state_dir: &Path, local: &Local) {
    let identity = || member::MemberState::read(state_dir).ok()?;
    send(identity, local, Part::Machine).await;
}

/// Sends one part of the measurements to every control node, each time as
/// soon as one of them wants them. `identity` answers who this node is and
/// which control nodes the calling process trusts.
pub(super) async fn send(
    identity: impl Fn() -> Option<member::MemberState>,
    local: &Local,
    part: Part,
) {
    let mut due = tokio::time::Instant::now();
    loop {
        local.measured().await;
        if tokio::time::Instant::now() < due {
            continue;
        }
        let seconds = match identity() {
            Some(state) => member::send_metrics(&state, local, part).await,
            None => None,
        };
        let seconds = seconds.unwrap_or(IDLE).clamp(EVERY, LONGEST);
        // A measurement comes slightly early or late.
        due = tokio::time::Instant::now() + Duration::from_secs(seconds - EVERY / 2);
    }
}

pub(super) async fn exchange(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    local: &Local,
    part: Part,
) -> Result<u64, Failure> {
    write_frame(
        stream,
        &Request::MetricsV1 { part, now: now() },
        REQUEST_LIMIT,
    )
    .await?;
    let Reply::MetricsOfferV1 { after, seconds } = read_frame(stream, REPLY_LIMIT).await? else {
        return Err(crypto_error());
    };
    write_frame(stream, &local.after(part, after), BATCH_BYTES).await?;
    Ok(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaverald::metrics::Sample;

    fn slot(organisation: u128, replica: u16) -> Slot {
        Slot {
            object: Object {
                id: Uuid::from_u128(9),
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(organisation),
                        project_id: Uuid::from_u128(4),
                    },
                    resource_kind: PermanentKind::Service,
                },
            },
            generation: 1,
            reservation_revision: 1,
            replica,
        }
    }

    fn sample(at: u64) -> Sample {
        Sample {
            at,
            cpu_millicores: Some(5),
            ..Sample::default()
        }
    }

    async fn round(
        hub: &Hub,
        local: &Local,
        part: Part,
        organisation: Option<Uuid>,
    ) -> (Result<(), Failure>, Result<u64, Failure>) {
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        let serving = async {
            let Request::MetricsV1 { part, now } =
                read_frame(&mut server, REQUEST_LIMIT).await.unwrap()
            else {
                panic!("expected a metrics request");
            };
            serve(&mut server, hub, node, organisation, part, now).await
        };
        tokio::join!(serving, exchange(&mut client, local, part))
    }

    #[tokio::test]
    async fn a_machine_sends_only_news_and_a_restarted_control_node_gets_all() {
        let organisation = Some(Uuid::from_u128(2));
        let (hub, local) = (Hub::default(), Local::default());
        let at = now() - 20;
        local.record(None, vec![(slot(2, 0), sample(at))], at);
        let (served, seconds) = round(&hub, &local, Part::Copies, organisation).await;
        served.unwrap();
        assert_eq!(seconds.unwrap(), IDLE);
        local.record(None, vec![(slot(2, 0), sample(at + 10))], at + 10);
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };
        assert_eq!(hub.wanted(node, Part::Copies, now(), now()).0, at);
        // Reading asks the machine for every measurement.
        hub.copy(node, slot(2, 0));
        let (served, seconds) = round(&hub, &local, Part::Copies, organisation).await;
        served.unwrap();
        assert_eq!(seconds.unwrap(), EVERY);
        assert_eq!(hub.wanted(node, Part::Copies, now(), now()).0, at + 10);

        let restarted = Hub::default();
        round(&restarted, &local, Part::Copies, organisation)
            .await
            .0
            .unwrap();
        assert_eq!(
            restarted.wanted(node, Part::Copies, now(), now()).0,
            at + 10
        );
    }

    #[tokio::test]
    async fn control_refuses_copies_of_an_organisation_the_machine_does_not_serve() {
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };
        let at = now() - 10;
        let local = Local::default();
        local.record(
            None,
            vec![(slot(2, 0), sample(at)), (slot(3, 1), sample(at))],
            at,
        );
        for organisation in [Some(Uuid::from_u128(2)), None] {
            let hub = Hub::default();
            assert!(
                round(&hub, &local, Part::Copies, organisation)
                    .await
                    .0
                    .is_err()
            );
            assert_eq!(hub.wanted(node, Part::Copies, now(), now()).0, 0);
        }
    }
}
