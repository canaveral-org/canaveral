//! The clock for certificate dates.
//!
//! The service clock measures waits. It never runs ahead of real time, but it
//! stands still while control is off. Certificate dates are real dates, so the
//! leader commits its time of day and every replica keeps the difference.

use super::*;

/// Seconds from the service clock to the time of day. A log from before
/// schema 66 has none, and its entries keep comparing with the service clock.
pub(super) fn ahead(reader: &impl Reader) -> StorageResult<Option<i64>> {
    match reader.get(&RecordKey::CertificateClock)? {
        None => Ok(None),
        Some(Record::CertificateClock(ahead)) => Ok(Some(ahead)),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn set(
    reader: &impl Reader,
    clock: Timestamp,
    time_of_day: Timestamp,
) -> Decision<Plan> {
    let ahead = i64::try_from(time_of_day)
        .ok()
        .zip(i64::try_from(clock).ok())
        .map(|(time_of_day, clock)| time_of_day - clock)
        .ok_or(ErrorCode::InvalidRequest)?;
    let mut plan = Plan::new(Applied::Empty);
    if self::ahead(reader)? != Some(ahead) {
        plan.put(RecordKey::CertificateClock, Record::CertificateClock(ahead));
    }
    Ok(plan)
}

/// The time of day at `clock`.
pub(in crate::apply::network) fn at(
    reader: &impl Reader,
    clock: Timestamp,
) -> StorageResult<Timestamp> {
    Ok(clock.saturating_add_signed(ahead(reader)?.unwrap_or(0)))
}

/// A stored certificate had already started when it was accepted, so only its
/// end counts. A leader that restarts with a date in the past must not stop a
/// hostname that serves.
pub(super) fn serves(
    reader: &impl Reader,
    lifetime: &HostnameCertificateLifetime,
    clock: Timestamp,
) -> StorageResult<bool> {
    let started = ahead(reader)?.is_some() || lifetime.not_before <= clock;
    Ok(started && at(reader, clock)? < lifetime.expires_at)
}
