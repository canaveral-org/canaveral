//! Capped exponential backoff with jitter, shared by watch and mutation
//! recovery.

use std::time::{Duration, SystemTime};
use uuid::Uuid;

const FIRST_MILLIS: u64 = 250;
const MAX_MILLIS: u64 = 30_000;
/// The longest wait that a Retry-After header can ask for. A longer one counts
/// as this, so that no header value can stall a caller for days or overflow a
/// clock.
pub(crate) const MAX_RETRY_AFTER: Duration = Duration::from_secs(60 * 60);

pub(crate) fn retry_delay(failures: u32) -> Duration {
    let base = FIRST_MILLIS << failures.min(7);
    // Between 75% and 125% of the base. A version 4 UUID is a convenient
    // source of random bits.
    let jitter = 750 + Uuid::new_v4().as_u128() as u64 % 501;
    Duration::from_millis((base * jitter / 1000).min(MAX_MILLIS))
}

/// The delay that a Retry-After header asks for: seconds or an HTTP date, at
/// most [`MAX_RETRY_AFTER`].
pub(crate) fn retry_after_delay(header: Option<&str>) -> Option<Duration> {
    let header = header?.trim();
    let delay = match header.parse::<u64>() {
        Ok(seconds) => Duration::from_secs(seconds),
        // More digits than any clock needs.
        Err(_) if !header.is_empty() && header.bytes().all(|byte| byte.is_ascii_digit()) => {
            MAX_RETRY_AFTER
        }
        Err(_) => {
            let at = httpdate::parse_http_date(header).ok()?;
            at.duration_since(now()).unwrap_or_default()
        }
    };
    Some(delay.min(MAX_RETRY_AFTER))
}

/// The time `delay` from now, without overflow.
pub(crate) fn after(delay: Duration) -> SystemTime {
    let now = now();
    now.checked_add(delay.min(MAX_RETRY_AFTER)).unwrap_or(now)
}

/// Wait until a wall clock time, which also passes while the machine sleeps.
pub(crate) async fn wait_until(at: SystemTime) {
    if let Ok(delay) = at.duration_since(now()) {
        sleep(delay).await;
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use tokio::time::{sleep, timeout_at, Instant};

#[cfg(target_arch = "wasm32")]
pub(crate) use web_time::Instant;

#[cfg(target_arch = "wasm32")]
pub(crate) async fn sleep(delay: Duration) {
    // The browser's timer's delay is a signed 32-bit count of milliseconds.
    let millis = delay.as_millis().min(i32::MAX as u128) as u32;
    gloo_timers::future::TimeoutFuture::new(millis).await;
}

/// Waits for `work` until `deadline`, as tokio's function does.
#[cfg(target_arch = "wasm32")]
pub(crate) async fn timeout_at<T>(
    deadline: Instant,
    work: impl std::future::Future<Output = T>,
) -> Result<T, ()> {
    use futures_util::future::{select, Either};

    let end = sleep(deadline.saturating_duration_since(Instant::now()));
    match select(std::pin::pin!(work), std::pin::pin!(end)).await {
        Either::Left((done, _)) => Ok(done),
        Either::Right(_) => Err(()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn now() -> SystemTime {
    SystemTime::now()
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(js_sys::Date::now() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_grow_with_jitter_to_the_cap() {
        for failures in 0..40 {
            let base = 250 * (1 << failures.min(7));
            for _ in 0..50 {
                let delay = retry_delay(failures).as_millis() as u64;
                assert!(delay >= (base * 3 / 4).min(30_000), "{failures}: {delay}");
                assert!(delay <= (base * 5 / 4).min(30_000), "{failures}: {delay}");
            }
        }
    }

    #[test]
    fn retry_after_takes_seconds_and_dates() {
        assert_eq!(retry_after_delay(None), None);
        assert_eq!(retry_after_delay(Some("7")), Some(Duration::from_secs(7)));
        assert_eq!(retry_after_delay(Some("soon")), None);
        let date = |at| httpdate::fmt_http_date(at);
        let now = SystemTime::now();
        let later = retry_after_delay(Some(&date(now + Duration::from_secs(60)))).unwrap();
        assert!((55..=60).contains(&later.as_secs()));
        let past = date(now - Duration::from_secs(60));
        assert_eq!(retry_after_delay(Some(&past)), Some(Duration::ZERO));
        for long in ["18446744073709551615", "99999999999999999999999", "86400"] {
            assert_eq!(retry_after_delay(Some(long)), Some(MAX_RETRY_AFTER));
        }
        let far = date(now + Duration::from_secs(10 * 365 * 24 * 60 * 60));
        assert_eq!(retry_after_delay(Some(&far)), Some(MAX_RETRY_AFTER));
        assert!(after(Duration::MAX) > now);
    }
}
