//! A limit on requests whose credential nobody has.
//!
//! Such a request costs a read before it is refused, and nothing else bounds
//! how many a source may send. A credential that was accepted passes without
//! being counted, so a source that is over its limit does not stop the people
//! and programs behind the same address that are signed in. This only decides
//! what is worth a read: every request still settles its caller as before.

use crate::{ApiError, ApiResult, api::State, auth::Prefix};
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
/// Seconds until a source has something back, in the header's whole seconds.
const RETRY_AFTER: u32 = 1;
/// How long an accepted credential passes before it is looked up again.
const KNOWN_FOR: Duration = Duration::from_secs(300);
/// How long it may still pass after that without being accepted once more. So
/// one that is used at least every `KNOWN_FOR` is never counted, and one that
/// was removed does not pass for ever.
const KNOWN_AT_MOST: Duration = Duration::from_secs(600);
/// How long one of its requests has to look it up before another one does.
const LOOKUP: Duration = Duration::from_secs(10);
const MAX_ENTRIES: usize = 4096;

#[derive(Default)]
pub(crate) struct UnknownCallers(Mutex<Entries>);

#[derive(Default)]
struct Entries {
    /// When each source has its whole burst back.
    refilled: BTreeMap<Prefix, Instant>,
    known: BTreeMap<Verifier, Known>,
}

/// A credential that was accepted.
#[derive(Clone, Copy)]
struct Known {
    look_up: Instant,
    until: Instant,
}

#[derive(Debug, Eq, PartialEq)]
enum Pass {
    /// Accepted recently.
    Known,
    /// Accepted before, and this request finds out whether it still is.
    Again,
    /// Counted against its source.
    Counted,
}

/// A request that has to find out whether its credential is accepted. One that
/// ends before that is settled stays counted: its read may still run, and the
/// caller decides when to hang up.
pub(crate) struct Lookup<'a> {
    callers: &'a UnknownCallers,
    counted: Option<Prefix>,
    verifier: Verifier,
}

impl Entries {
    fn pass(&mut self, source: Prefix, verifier: Verifier, at: Instant) -> Result<Pass, ErrorCode> {
        if let Some(known) = self.known.get_mut(&verifier) {
            if at < known.look_up {
                return Ok(Pass::Known);
            }
            if at < known.until {
                known.look_up = at + LOOKUP;
                return Ok(Pass::Again);
            }
        }
        let refilled = self.refilled.get(&source).map_or(at, |time| at.max(*time)) + REFILL;
        if refilled - at > REFILL * BURST {
            return Err(ErrorCode::RateLimited);
        }
        insert(&mut self.refilled, source, refilled, at, |until| *until);
        Ok(Pass::Counted)
    }

    fn accept(&mut self, verifier: Verifier, at: Instant) {
        let known = Known {
            look_up: at + KNOWN_FOR,
            until: at + KNOWN_AT_MOST,
        };
        insert(&mut self.known, verifier, known, at, |known| known.until);
    }

    fn give_back(&mut self, source: Prefix) {
        if let Some(refilled) = self.refilled.get_mut(&source) {
            *refilled = refilled.checked_sub(REFILL).unwrap_or(*refilled);
        }
    }
}

/// Keeps the map bounded: entries that have passed go first, then the one
/// that passes soonest.
fn insert<K: Copy + Ord, V>(
    map: &mut BTreeMap<K, V>,
    key: K,
    value: V,
    at: Instant,
    until: impl Fn(&V) -> Instant,
) {
    if map.len() >= MAX_ENTRIES && !map.contains_key(&key) {
        map.retain(|_, value| at < until(value));
        if map.len() >= MAX_ENTRIES {
            let soonest = map.iter().min_by_key(|(_, value)| until(value));
            if let Some(key) = soonest.map(|(key, _)| *key) {
                map.remove(&key);
            }
        }
    }
    map.insert(key, value);
}

impl Lookup<'_> {
    /// `Some(true)` for an accepted credential, `Some(false)` for one that
    /// nobody has, `None` when that could not be read.
    pub(crate) fn settle(self, accepted: Option<bool>) {
        let Ok(mut entries) = self.callers.0.lock() else {
            return;
        };
        match accepted {
            Some(true) => entries.accept(self.verifier, Instant::now()),
            Some(false) => {
                entries.known.remove(&self.verifier);
                return;
            }
            None => {}
        }
        if let Some(source) = self.counted {
            entries.give_back(source);
        }
    }
}

impl UnknownCallers {
    /// `None` for a credential that was accepted recently. Any other one is
    /// looked up, and refused when `source` has nothing left.
    pub(crate) fn count(
        &self,
        source: IpAddr,
        verifier: Verifier,
    ) -> ApiResult<Option<Lookup<'_>>> {
        let source = source.into();
        let mut entries = self.0.lock().map_err(|_| ErrorCode::Internal)?;
        let pass = entries
            .pass(source, verifier, Instant::now())
            .map_err(|code| ApiError::retry_after(code, RETRY_AFTER))?;
        Ok((pass != Pass::Known).then(|| Lookup {
            callers: self,
            counted: (pass == Pass::Counted).then_some(source),
            verifier,
        }))
    }

    /// Remember a credential that was just issued.
    pub(crate) fn accepted(&self, verifier: Verifier) {
        if let Ok(mut entries) = self.0.lock() {
            entries.accept(verifier, Instant::now());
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
        let Some(lookup) = self.count(source, verifier)? else {
            return Ok(());
        };
        let accepted = match state.read(actor, QueryKind::Session).await {
            Ok(_) => Some(true),
            // A project key is known here and has no session.
            Err(error) if error.0 == ErrorCode::Forbidden => Some(true),
            Err(error) if error.0 == ErrorCode::Unauthenticated => Some(false),
            Err(_) => None,
        };
        lookup.settle(accepted);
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
        (0..=u32::MAX)
            .find(|_| entries.pass(source, verifier(), at).is_err())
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

    /// Someone who keeps working passes at every moment of an hour, while the
    /// same address never has anything left.
    #[test]
    fn a_credential_in_use_is_never_counted() {
        let mut entries = Entries::default();
        let (address, known, start) = (source(1).into(), verifier(), Instant::now());
        entries.accept(known, start);
        let mut looked_up = 0;
        for second in 0..3600 {
            let at = start + Duration::from_secs(second);
            burst(&mut entries, address, at);
            if entries.pass(address, known, at).unwrap() == Pass::Again {
                looked_up += 1;
                // The others go on while one looks it up.
                assert_eq!(entries.pass(address, known, at), Ok(Pass::Known));
                entries.accept(known, at);
            }
        }
        assert_eq!(looked_up, 11);
        // Used just before it is looked up, and next as late as is allowed.
        let last = start + KNOWN_FOR * 11 + KNOWN_FOR - Duration::from_secs(1);
        assert_eq!(entries.pass(address, known, last), Ok(Pass::Known));
        burst(&mut entries, address, last + KNOWN_FOR);
        let next = entries.pass(address, known, last + KNOWN_FOR);
        assert_eq!(next, Ok(Pass::Again));
    }

    /// Whether its lookups end or not, a removed credential is counted again.
    #[test]
    fn a_removed_credential_does_not_pass_for_ever() {
        let mut entries = Entries::default();
        let (address, removed, start) = (source(1).into(), verifier(), Instant::now());
        entries.accept(removed, start);
        let looked_up = (0..KNOWN_AT_MOST.as_secs())
            .filter(|second| {
                let at = start + Duration::from_secs(*second);
                entries.pass(address, removed, at).unwrap() == Pass::Again
            })
            .count();
        assert_eq!(looked_up, 30);
        let end = start + KNOWN_AT_MOST;
        assert_eq!(entries.pass(address, removed, end), Ok(Pass::Counted));
        burst(&mut entries, address, end);
        assert!(entries.pass(address, removed, end).is_err());
    }

    #[test]
    fn an_accepted_credential_costs_nothing_and_a_refused_one_is_forgotten() {
        let callers = UnknownCallers::default();
        let known = verifier();
        let lookup = callers.count(source(1), known).unwrap().unwrap();
        lookup.settle(Some(true));
        assert!(callers.count(source(1), known).unwrap().is_none());
        assert!(callers.0.lock().unwrap().refilled[&source(1).into()] <= Instant::now());
        let expire = || {
            let mut entries = callers.0.lock().unwrap();
            entries.known.get_mut(&known).unwrap().look_up = Instant::now();
        };
        expire();
        let lookup = callers.count(source(1), known).unwrap().unwrap();
        assert!(lookup.counted.is_none());
        lookup.settle(Some(true));
        assert!(callers.count(source(1), known).unwrap().is_none());
        expire();
        let lookup = callers.count(source(1), known).unwrap().unwrap();
        lookup.settle(Some(false));
        let lookup = callers.count(source(1), known).unwrap().unwrap();
        assert!(lookup.counted.is_some());
    }

    #[test]
    fn a_failed_read_costs_nothing_and_an_unknown_credential_stays_counted() {
        for (accepted, left) in [(None, 200), (Some(false), 199)] {
            let callers = UnknownCallers::default();
            let lookup = callers.count(source(1), verifier()).unwrap().unwrap();
            lookup.settle(accepted);
            let mut entries = callers.0.lock().unwrap();
            assert!(entries.known.is_empty());
            let at = entries.refilled[&source(1).into()] - REFILL * (200 - left);
            assert_eq!(burst(&mut entries, source(1).into(), at), left);
        }
    }

    #[test]
    fn a_caller_that_hangs_up_stays_counted() {
        let callers = UnknownCallers::default();
        let start = Instant::now();
        assert!(callers.count(source(1), verifier()).unwrap().is_some());
        assert!(callers.0.lock().unwrap().refilled[&source(1).into()] >= start + REFILL);
    }

    #[test]
    fn a_new_credential_passes_while_its_source_has_nothing_left() {
        let callers = UnknownCallers::default();
        let (new, other) = (verifier(), verifier());
        callers.accepted(new);
        let full = Instant::now() + REFILL * BURST + Duration::from_secs(60);
        let source_1 = source(1).into();
        callers.0.lock().unwrap().refilled.insert(source_1, full);
        assert!(callers.count(source(1), new).unwrap().is_none());
        assert!(callers.count(source(1), other).is_err());
    }

    #[test]
    fn the_entries_stay_bounded() {
        let mut map = BTreeMap::new();
        let at = Instant::now();
        let add = |map: &mut _, key, until, at| insert(map, key, until, at, |until| *until);
        for key in 0..MAX_ENTRIES + 10 {
            add(&mut map, key, at + Duration::from_secs(key as u64 + 1), at);
        }
        assert_eq!(map.len(), MAX_ENTRIES);
        // The ones that pass soonest went.
        assert_eq!(map.first_key_value().map(|(key, _)| *key), Some(10));
        let later = at + Duration::from_secs(MAX_ENTRIES as u64);
        add(&mut map, 0, later + Duration::from_secs(1), later);
        assert_eq!(map.len(), 11);
    }
}
