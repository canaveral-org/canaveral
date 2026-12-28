//! A limit on requests whose credential nobody has.
//!
//! Such a request costs a read before it is refused, and nothing else bounds
//! how many a source may send. A credential that was accepted passes without
//! being counted, so a source that is over its limit does not stop the people
//! and programs behind the same address that are signed in. This only decides
//! what is worth a read: every request still settles its caller as before.

use crate::{api::State, auth::Prefix, ApiResult};
use canaveral_domain::{Actor, ErrorCode, QueryKind, Store, Verifier};
use std::{
    collections::BTreeMap,
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

/// What a source may send at once, and how fast one of those comes back.
const BURST: u32 = 200;
const REFILL: Duration = Duration::from_millis(50);
/// How long an accepted credential passes before it is looked up again.
const KNOWN_FOR: Duration = Duration::from_secs(300);
const MAX_ENTRIES: usize = 4096;

#[derive(Default)]
pub(crate) struct UnknownCallers(Mutex<Entries>);

#[derive(Default)]
struct Entries {
    /// When each source has its whole burst back.
    refilled: BTreeMap<Prefix, Instant>,
    /// Until when each accepted credential passes.
    known: BTreeMap<Verifier, Instant>,
}

/// One request counted against its source, before its credential is known.
pub(crate) struct Counted {
    source: Prefix,
    verifier: Verifier,
}

impl Entries {
    /// `None` for a credential that needs no count.
    fn count(
        &mut self,
        source: Prefix,
        verifier: Verifier,
        at: Instant,
    ) -> Result<Option<Counted>, ErrorCode> {
        if self.known.get(&verifier).is_some_and(|until| at < *until) {
            return Ok(None);
        }
        let refilled = self.refilled.get(&source).map_or(at, |time| at.max(*time)) + REFILL;
        if refilled - at > REFILL * BURST {
            return Err(ErrorCode::RateLimited);
        }
        insert(&mut self.refilled, source, refilled, at);
        Ok(Some(Counted { source, verifier }))
    }

    fn give_back(&mut self, source: Prefix) {
        if let Some(refilled) = self.refilled.get_mut(&source) {
            *refilled = refilled.checked_sub(REFILL).unwrap_or(*refilled);
        }
    }
}

/// Keeps the map bounded: entries that have passed go first, then the one
/// that passes soonest.
fn insert<K: Copy + Ord>(map: &mut BTreeMap<K, Instant>, key: K, until: Instant, at: Instant) {
    if map.len() >= MAX_ENTRIES && !map.contains_key(&key) {
        map.retain(|_, until| at < *until);
        if map.len() >= MAX_ENTRIES {
            let soonest = map.iter().min_by_key(|(_, until)| **until);
            if let Some(key) = soonest.map(|(key, _)| *key) {
                map.remove(&key);
            }
        }
    }
    map.insert(key, until);
}

impl UnknownCallers {
    /// Count one request with `verifier`, unless it was accepted recently.
    /// Refused when `source` has nothing left.
    pub(crate) fn count(&self, source: IpAddr, verifier: Verifier) -> ApiResult<Option<Counted>> {
        let mut entries = self.0.lock().map_err(|_| ErrorCode::Internal)?;
        Ok(entries.count(source.into(), verifier, Instant::now())?)
    }

    /// Settle a count: `Some(true)` for an accepted credential, `Some(false)`
    /// for one that nobody has, `None` when that could not be read.
    pub(crate) fn settle(&self, counted: Option<Counted>, accepted: Option<bool>) {
        let Some(Counted { source, verifier }) = counted else {
            return;
        };
        if accepted == Some(false) {
            return;
        }
        if let Ok(mut entries) = self.0.lock() {
            entries.give_back(source);
            if accepted == Some(true) {
                let at = Instant::now();
                insert(&mut entries.known, verifier, at + KNOWN_FOR, at);
            }
        }
    }

    /// `check` for an operation that needs a caller: a request without a
    /// credential is refused before anything is read.
    pub(crate) async fn require<S: Store>(
        &self,
        state: &State<S>,
        source: IpAddr,
        actor: Actor,
    ) -> ApiResult<()> {
        if actor == Actor::Anonymous {
            return Err(ErrorCode::Unauthenticated.into());
        }
        self.check(state, source, actor).await
    }

    /// Look up a session or a project key that was not accepted recently.
    pub(crate) async fn check<S: Store>(
        &self,
        state: &State<S>,
        source: IpAddr,
        actor: Actor,
    ) -> ApiResult<()> {
        let (Actor::Session(verifier) | Actor::ProjectKey(verifier)) = actor else {
            return Ok(());
        };
        let Some(counted) = self.count(source, verifier)? else {
            return Ok(());
        };
        let accepted = match state.read(actor, QueryKind::Session).await {
            Ok(_) => Some(true),
            // A project key is known here and has no session.
            Err(error) if error.0 == ErrorCode::Forbidden => Some(true),
            Err(error) if error.0 == ErrorCode::Unauthenticated => Some(false),
            Err(_) => None,
        };
        self.settle(Some(counted), accepted);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::CredentialKind;

    fn verifier() -> Verifier {
        let token = CredentialKind::Session.generate().unwrap();
        CredentialKind::Session.verifier(&token).unwrap()
    }

    fn source(last: u8) -> IpAddr {
        IpAddr::from([192, 0, 2, last])
    }

    fn burst(entries: &mut Entries, source: Prefix, at: Instant) -> u32 {
        (0..)
            .find(|_| entries.count(source, verifier(), at).is_err())
            .unwrap()
    }

    #[test]
    fn a_source_gets_a_burst_and_twenty_a_second() {
        let mut entries = Entries::default();
        let start = Instant::now();
        let (one, other) = (source(1).into(), IpAddr::from([198, 51, 100, 1]).into());
        assert_eq!(burst(&mut entries, one, start), 200);
        assert_eq!(burst(&mut entries, one, start), 0);
        // The same range shares what is left, another one has its own.
        assert_eq!(burst(&mut entries, source(9).into(), start), 0);
        assert_eq!(burst(&mut entries, other, start), 200);
        let later = start + Duration::from_secs(1);
        assert_eq!(burst(&mut entries, one, later), 20);
        // A long pause gives back one burst, not more.
        let much_later = start + Duration::from_secs(3600);
        assert_eq!(burst(&mut entries, one, much_later), 200);
    }

    #[test]
    fn an_accepted_credential_is_not_counted_for_five_minutes() {
        let callers = UnknownCallers::default();
        let known = verifier();
        let counted = callers.count(source(1), known).unwrap();
        assert!(counted.is_some());
        callers.settle(counted, Some(true));
        let mut entries = callers.0.lock().unwrap();
        let at = Instant::now();
        // It gave back what it was counted for.
        assert!(entries.refilled[&source(1).into()] <= at);
        burst(&mut entries, source(1).into(), at);
        assert!(matches!(
            entries.count(source(1).into(), known, at),
            Ok(None)
        ));
        let expired = at + KNOWN_FOR;
        burst(&mut entries, source(1).into(), expired);
        assert!(entries.count(source(1).into(), known, expired).is_err());
    }

    #[test]
    fn a_failed_read_costs_nothing_and_an_unknown_credential_stays_counted() {
        let callers = UnknownCallers::default();
        for (accepted, left) in [(None, 200), (Some(false), 199)] {
            let counted = callers.count(source(1), verifier()).unwrap();
            callers.settle(counted, accepted);
            let mut entries = callers.0.lock().unwrap();
            assert!(entries.known.is_empty());
            let at = entries.refilled[&source(1).into()] - REFILL * (200 - left);
            assert_eq!(burst(&mut entries, source(1).into(), at), left);
            entries.refilled.clear();
        }
    }

    #[test]
    fn the_entries_stay_bounded() {
        let mut map = BTreeMap::new();
        let at = Instant::now();
        for key in 0..MAX_ENTRIES + 10 {
            insert(&mut map, key, at + Duration::from_secs(key as u64 + 1), at);
        }
        assert_eq!(map.len(), MAX_ENTRIES);
        // The ones that pass soonest went.
        assert_eq!(map.first_key_value().map(|(key, _)| *key), Some(10));
        let later = at + Duration::from_secs(MAX_ENTRIES as u64);
        insert(&mut map, 0, later + Duration::from_secs(1), later);
        assert_eq!(map.len(), 11);
    }
}
