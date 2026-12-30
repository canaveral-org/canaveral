//! Replacing the copies of a service one by one after a change.
//!
//! An extra copy with the new settings starts first. Once it is healthy, the
//! old copies are replaced in turn, and each new copy has to become healthy
//! before the next old one stops. So as many copies serve as before the
//! change. New settings that never become healthy stop at the first copy.
//!
//! [`due`] decides from facts alone. Control and the apply step both ask it,
//! so a restart of any process finds the same next step.

/// One desired copy of the service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct Copy {
    pub slot: u16,
    /// It runs earlier settings and has to be replaced.
    pub old: bool,
    pub healthy: bool,
    /// It is still preparing earlier settings or backing off after an exit.
    pub replaceable: bool,
    /// It ended, and the restart policy starts nothing more in this slot. A
    /// new copy counts only when it ended without an error.
    pub ended: bool,
}

/// The extra copy that serves while the others are replaced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct Extra {
    pub slot: u16,
    pub healthy: bool,
    /// These proven settings can still recover on this copy.
    pub protected: bool,
    /// It runs the new settings. After another change it may still run the
    /// ones before, and then it only serves.
    pub new: bool,
    /// It was told to stop.
    pub leaving: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) enum Due {
    /// Every copy runs the new settings.
    Finish,
    /// Start an extra copy, for the slot `home`.
    Cover { home: u16 },
    /// Stop the old copy in this slot and start a new one in its place.
    Replace { slot: u16 },
    /// Nothing until the copy in this slot is healthy.
    AwaitHealthy { slot: u16 },
    /// Stop the extra copy: it neither serves nor shows that the new settings
    /// work.
    GiveUp { slot: u16 },
    /// Nothing until the extra copy in this slot is gone.
    AwaitGone { slot: u16 },
}

/// The next step of a change. `copies` are the desired copies in slot order.
pub(in crate::apply) fn due(copies: &[Copy], extra: Option<Extra>) -> Due {
    let old = || copies.iter().filter(|copy| copy.old);
    // Superseded work that does not serve can give its room to the new
    // settings without using up one of the service's healthy covers.
    if let Some(copy) = old().find(|copy| !copy.healthy && (copy.ended || copy.replaceable)) {
        return Due::Replace { slot: copy.slot };
    }
    // An overtaken extra that never proved its settings can give its room
    // back even while a desired copy is waiting to start in it.
    if let Some(extra) =
        extra.filter(|extra| !extra.new && !extra.healthy && !extra.protected && !extra.leaving)
    {
        return Due::GiveUp { slot: extra.slot };
    }
    // An old copy that serves nobody goes first, so it costs no capacity.
    let next = old().find(|copy| !copy.healthy).or_else(|| old().next());
    if let Some(copy) = copies
        .iter()
        .find(|copy| !copy.old && !copy.healthy && !copy.ended)
    {
        return Due::AwaitHealthy { slot: copy.slot };
    }
    let Some(next) = next else {
        return Due::Finish;
    };
    match extra {
        None => Due::Cover { home: next.slot },
        Some(extra) if extra.leaving => Due::AwaitGone { slot: extra.slot },
        // An extra copy with settings that were overtaken serves as well. The
        // first copy that is replaced then shows whether the new ones work.
        Some(extra) if extra.healthy => Due::Replace { slot: next.slot },
        Some(extra) => Due::AwaitHealthy { slot: extra.slot },
    }
}

/// Whether the old copy in `slot` can stop without an extra copy, when there
/// is no room for one. Then the service has one copy less for a while, so all
/// others have to be healthy.
pub(in crate::apply) fn in_place(copies: &[Copy], slot: u16) -> bool {
    copies
        .iter()
        .find(|copy| copy.slot == slot)
        .is_some_and(|copy| !copy.healthy)
        || copies
            .iter()
            .all(|copy| copy.slot == slot || copy.healthy || copy.ended)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXTRA: u16 = 31;

    fn copies(old: &[bool]) -> Vec<Copy> {
        (0..)
            .zip(old)
            .map(|(slot, &old)| Copy {
                slot,
                old,
                healthy: true,
                replaceable: false,
                ended: false,
            })
            .collect()
    }

    fn extra(healthy: bool) -> Option<Extra> {
        Some(Extra {
            slot: EXTRA,
            healthy,
            protected: healthy,
            new: true,
            leaving: false,
        })
    }

    /// Runs a change to its end. A replaced copy is down until a later step,
    /// so the number that serves is lowest right after each replacement.
    #[test]
    fn as_many_copies_serve_at_every_step_as_before_the_change() {
        for count in 1..=5 {
            let mut now = copies(&vec![true; count]);
            let mut spare: Option<Extra> = None;
            let mut replaced = Vec::new();
            loop {
                match due(&now, spare) {
                    Due::Finish => break,
                    Due::Cover { .. } => spare = extra(false),
                    Due::AwaitHealthy { slot: EXTRA } => spare = extra(true),
                    Due::AwaitHealthy { slot } => now[usize::from(slot)].healthy = true,
                    Due::Replace { slot } => {
                        let copy = &mut now[usize::from(slot)];
                        assert!(copy.old, "a new copy is not replaced again");
                        (copy.old, copy.healthy) = (false, false);
                        replaced.push(slot);
                    }
                    Due::GiveUp { .. } | Due::AwaitGone { .. } => {
                        panic!("the extra copy stays")
                    }
                }
                let serving = now.iter().filter(|copy| copy.healthy).count()
                    + usize::from(spare.is_some_and(|extra| extra.healthy));
                assert!(serving >= count, "{serving} of {count} serve");
            }
            assert_eq!(replaced, (0..).take(count).collect::<Vec<u16>>());
            assert!(now.iter().all(|copy| !copy.old && copy.healthy));
        }
    }

    #[test]
    fn new_settings_that_never_become_healthy_stop_no_old_copy() {
        assert_eq!(
            due(&copies(&[true, true, true]), extra(false)),
            Due::AwaitHealthy { slot: EXTRA }
        );
    }

    #[test]
    fn a_new_copy_that_is_not_healthy_holds_the_next_replacement() {
        let mut now = copies(&[false, true, true]);
        now[0].healthy = false;
        assert_eq!(due(&now, extra(true)), Due::AwaitHealthy { slot: 0 });
    }

    #[test]
    fn a_new_copy_that_did_its_work_holds_nothing_up() {
        let mut now = copies(&[false, true]);
        (now[0].healthy, now[0].ended) = (false, true);
        assert_eq!(due(&now, extra(true)), Due::Replace { slot: 1 });
    }

    #[test]
    fn an_old_copy_that_serves_nobody_is_replaced_first() {
        let mut now = copies(&[true, true, true]);
        now[2].healthy = false;
        assert_eq!(due(&now, None), Due::Cover { home: 2 });
        assert_eq!(due(&now, extra(true)), Due::Replace { slot: 2 });
    }

    #[test]
    fn an_old_copy_that_ended_for_good_is_replaced_without_an_extra_copy() {
        let mut now = copies(&[true, true]);
        (now[1].healthy, now[1].ended) = (false, true);
        assert_eq!(due(&now, None), Due::Replace { slot: 1 });
        assert_eq!(due(&now, extra(false)), Due::Replace { slot: 1 });
    }

    #[test]
    fn an_extra_copy_of_an_overtaken_change_covers_as_long_as_it_serves() {
        let overtaken = |healthy, leaving| {
            Some(Extra {
                slot: EXTRA,
                healthy,
                protected: healthy,
                new: false,
                leaving,
            })
        };
        let now = copies(&[true, true]);
        assert_eq!(due(&now, overtaken(true, false)), Due::Replace { slot: 0 });
        assert_eq!(
            due(&now, overtaken(false, false)),
            Due::GiveUp { slot: EXTRA }
        );
        assert_eq!(
            due(&now, overtaken(true, true)),
            Due::AwaitGone { slot: EXTRA }
        );
    }

    #[test]
    fn an_unproven_overtaken_extra_gives_room_to_a_waiting_home() {
        let mut now = copies(&[false, true]);
        now[0].healthy = false;
        let extra = Extra {
            slot: EXTRA,
            healthy: false,
            protected: false,
            new: false,
            leaving: false,
        };
        assert_eq!(due(&now, Some(extra)), Due::GiveUp { slot: EXTRA });
    }

    #[test]
    fn without_room_only_one_healthy_copy_is_missing_at_a_time() {
        let mut now = copies(&[true, true, true]);
        assert!(in_place(&now, 0));
        now[2].healthy = false;
        assert!(!in_place(&now, 0), "copy 2 is down already");
        assert!(in_place(&now, 2), "stopping it costs nothing");
        now[2].ended = true;
        assert!(in_place(&now, 0), "copy 2 is not expected back");
    }

    #[test]
    fn a_change_that_is_undone_needs_no_extra_copy() {
        assert_eq!(due(&copies(&[false, false]), None), Due::Finish);
    }
}
