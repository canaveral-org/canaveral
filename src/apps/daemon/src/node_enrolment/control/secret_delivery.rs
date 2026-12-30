//! Hands a starting container its secrets. The dispatcher in `control`
//! authenticates the host; this module checks that it has the key, puts the
//! delivery on record, and only then opens the values.

use super::*;

/// A value can be replaced between the record and the read. The next round
/// records the new one.
const ATTEMPTS: usize = 3;

pub(super) async fn reply(
    services: Services<'_>,
    controller: NodeActor,
    subject: SubjectId,
    enrolment_key: String,
    (nonce, work, container): (Uuid, PermanentWork, u16),
) -> Result<placement::Reply, Failure> {
    if nonce.is_nil() || work.node() != subject.actor() {
        return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
    }
    let custody = services
        .secrets
        .ok_or(Failure::Api(ErrorCode::Unavailable))?;
    custody.can_open().await.map_err(Failure::Api)?;
    for _ in 0..ATTEMPTS {
        // Committed every time, also when nothing is new: it proves that this
        // node still leads and that the permit still stands.
        crate::remote_placement::submit(
            services.store,
            services.replicated,
            controller,
            RemotePlacement::DeliverSecrets {
                work,
                enrolment_key: enrolment_key.clone(),
            },
            None,
        )
        .await?;
        let recorded = services
            .store
            .read(Query {
                actor: Actor::Node(subject.actor()),
                at: 0,
                kind: QueryKind::ServiceSecrets {
                    work,
                    container,
                    enrolment_key: enrolment_key.clone(),
                },
            })
            .await
            .map_err(|_| Failure::Api(ErrorCode::Unavailable))?;
        let delivery = match recorded {
            Ok(view) => match view.value {
                View::ServiceSecrets(delivery) => delivery,
                _ => return Err(crypto_error()),
            },
            Err(ErrorCode::PermanentReportStale) => continue,
            Err(code) => return Err(Failure::Api(code)),
        };
        let files = match custody.open(&delivery).await {
            Err(ErrorCode::SecretsKeyUnavailable) => continue,
            result => result.map_err(Failure::Api)?,
        };
        return Ok(placement::Reply::ServiceSecrets {
            nonce,
            controller,
            recipient: subject,
            work,
            container,
            revisions: delivery.revisions,
            files,
        });
    }
    Err(Failure::Api(ErrorCode::Unavailable))
}
