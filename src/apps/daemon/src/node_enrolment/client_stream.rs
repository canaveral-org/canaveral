use super::*;
use canaverald::client_stream::{Answer, Job, OpenFailure, Relay, DIAL_WAIT};

pub(super) const ANSWER_BYTES: usize = 64;

/// Answers a host's request with its next offer and, once the host has
/// connected to the copy, hands the API this connection.
pub(super) async fn serve(
    mut stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    relay: &Relay,
    node: NodeActor,
    organisation_id: Uuid,
) -> Result<(), Failure> {
    let job = relay.take(node).await.filter(|job| {
        let project = job.offer.work.object.collection.project();
        project.is_some_and(|project| project.organisation_id == organisation_id)
    });
    let offer = job.as_ref().map(|job| job.offer);
    write_frame(&mut stream, &Reply::ClientOfferV1 { offer }, REPLY_LIMIT).await?;
    let Some(mut job) = job else {
        return Ok(());
    };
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
