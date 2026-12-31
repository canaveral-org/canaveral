//! Where the blocks stand: what the project keeps, and on top of that the
//! moves that are not saved yet. This decides what to save and never sends it.

use std::collections::BTreeMap;

use canaveral_sdk::types::{CanvasKind, CanvasPlace};
use serde_json::{Value, json};

use super::map::Thing;
use crate::canvas::BlockPosition;

/// The API takes this many blocks at a time.
const AT_ONCE: usize = 1_000;
/// The API takes no place further from the middle than this.
const EDGE: f32 = 1_000_000.;

type At = BTreeMap<Thing, BlockPosition>;
type MoveDraft = (CanvasPlace, Vec<(i64, i64)>);

#[derive(Debug, Default)]
enum Kept {
    /// Not read yet, so it is unknown what a save would put aside.
    #[default]
    Unread,
    /// This cluster does not keep places.
    Never,
    Here(At),
}

/// Where someone put a block, which is not saved yet.
#[derive(Debug)]
struct Move {
    at: BlockPosition,
    /// The places that the project had for it since, and those that were sent.
    /// Any other place is someone else's.
    seen: Vec<(i64, i64)>,
    /// It could not be saved at once, so others may have moved it later.
    late: bool,
    from_draft: bool,
}

#[derive(Debug, Default)]
pub(super) struct Places {
    kept: Kept,
    /// An acknowledged write can be ahead of a list read already in flight.
    accepted: At,
    moved: BTreeMap<Thing, Move>,
    /// Blocks without a place, which stay where they stand once another one
    /// was moved. Nobody put them there, so any place that someone gives them
    /// comes first.
    held: At,
    sending: At,
}

/// The place as the API keeps it, in whole points.
fn whole(at: BlockPosition) -> (i64, i64) {
    let whole = |along: f32| along.clamp(-EDGE, EDGE).round() as i64;
    (whole(at.x), whole(at.y))
}

fn thing(place: &CanvasPlace) -> Option<Thing> {
    match place.kind {
        CanvasKind::Route => Some(Thing::Route(place.id)),
        CanvasKind::Service => Some(Thing::Service(place.id)),
        CanvasKind::Vm => Some(Thing::Vm(place.id)),
        CanvasKind::Volume => Some(Thing::Volume(place.id)),
        CanvasKind::Database => Some(Thing::Database(place.id)),
        CanvasKind::Secret => Some(Thing::Secret(place.id)),
        // Not on this canvas yet. It keeps its place in the project.
        CanvasKind::Unknown(_) => None,
    }
}

/// Where the project keeps its blocks, for a picture of its canvas.
pub(super) fn kept(places: &[CanvasPlace]) -> BTreeMap<Thing, BlockPosition> {
    let places = places.iter().filter_map(|place| {
        let (x, y) = (place.x as f32, place.y as f32);
        Some((thing(place)?, BlockPosition { x, y }))
    });
    places.collect()
}

fn place(thing: Thing, at: BlockPosition) -> CanvasPlace {
    let (kind, id) = match thing {
        Thing::Secret(id) => (CanvasKind::Secret, id),
        Thing::Route(id) => (CanvasKind::Route, id),
        Thing::Service(id) => (CanvasKind::Service, id),
        Thing::Vm(id) => (CanvasKind::Vm, id),
        Thing::Volume(id) => (CanvasKind::Volume, id),
        Thing::Database(id) => (CanvasKind::Database, id),
    };
    let (x, y) = whole(at);
    CanvasPlace { id, kind, x, y }
}

impl Places {
    pub(super) fn draft(&self) -> Option<String> {
        if self.moved.is_empty() {
            return None;
        }
        let moves: Vec<_> = self
            .moved
            .iter()
            .map(|(&thing, moved)| (place(thing, moved.at), &moved.seen))
            .collect();
        let held: Vec<_> = self
            .held
            .iter()
            .map(|(&thing, &at)| place(thing, at))
            .collect();
        Some(json!({ "moves": moves, "held": held }).to_string())
    }

    pub(super) fn restore(&mut self, draft: &str) {
        let Ok(value) = serde_json::from_str::<Value>(draft) else {
            return;
        };
        let moves = value.get("moves").unwrap_or(&value);
        let Ok(moves) = serde_json::from_value::<Vec<MoveDraft>>(moves.clone()) else {
            return;
        };
        for (place, seen) in moves {
            if let Some(thing) = thing(&place) {
                let at = BlockPosition {
                    x: place.x as f32,
                    y: place.y as f32,
                };
                self.moved.insert(
                    thing,
                    Move {
                        at,
                        seen,
                        late: true,
                        from_draft: true,
                    },
                );
            }
        }
        if let Some(held) = value.get("held").filter(|_| !self.moved.is_empty()) {
            if let Ok(held) = serde_json::from_value::<Vec<CanvasPlace>>(held.clone()) {
                self.held.extend(kept(&held));
            }
        }
    }

    pub(super) fn waiting_for_layout(&self) -> bool {
        matches!(self.kept, Kept::Unread)
    }

    pub(super) fn saved(&self) -> impl Iterator<Item = Thing> + '_ {
        let kept = match &self.kept {
            Kept::Here(kept) => Some(kept),
            Kept::Unread | Kept::Never => None,
        };
        kept.into_iter().flat_map(|kept| kept.keys().copied())
    }

    /// Takes in what the project keeps, or that this cluster keeps nothing.
    /// `shown` is where the blocks are now.
    pub(super) fn read(&mut self, answer: Option<&[CanvasPlace]>, shown: &At) {
        let first = matches!(self.kept, Kept::Unread);
        self.kept = match answer {
            None => Kept::Never,
            Some(places) => {
                let places = places.iter().filter_map(|place| {
                    let thing = thing(place)?;
                    // A block that stands there already does not shift by a
                    // part of a point, which would also end its undo.
                    let stands = shown.get(&thing).copied();
                    let stands = stands.filter(|at| whole(*at) == (place.x, place.y));
                    let at = stands.unwrap_or(BlockPosition {
                        x: place.x as f32,
                        y: place.y as f32,
                    });
                    Some((thing, at))
                });
                let mut places: At = places.collect();
                self.accepted.retain(|thing, _| !places.contains_key(thing));
                places.extend(self.accepted.iter().map(|(thing, at)| (*thing, *at)));
                Kept::Here(places)
            }
        };
        if let Kept::Here(kept) = &self.kept {
            self.held.retain(|thing, _| !kept.contains_key(thing));
            let before = self.moved.len();
            self.moved.retain(|thing, moved| {
                let Some(at) = kept.get(thing).map(|at| whole(*at)) else {
                    return true;
                };
                if first && !moved.from_draft {
                    moved.seen.push(at);
                }
                if moved.from_draft && at == whole(moved.at) {
                    return false;
                }
                // Someone else moved it after a move that was never saved.
                !moved.late || moved.seen.contains(&at) || self.sending.contains_key(thing)
            });
            // What they were held for is not saved any more.
            if self.moved.is_empty() && before > 0 {
                self.held.clear();
            }
        }
        self.hold(shown);
    }

    /// Someone moved these blocks to where they are shown now.
    pub(super) fn moved(&mut self, things: impl IntoIterator<Item = Thing>, shown: &At) {
        for thing in things {
            let Some(at) = shown.get(&thing).copied() else {
                continue;
            };
            let kept = match &self.kept {
                Kept::Here(kept) => kept.get(&thing).map(|at| whole(*at)),
                Kept::Unread | Kept::Never => None,
            };
            let mut seen = self.moved.remove(&thing).map_or(Vec::new(), |it| it.seen);
            seen.extend(kept);
            // A save may have taken it along while nobody had moved it.
            seen.extend(self.held.remove(&thing).map(whole));
            let late = false;
            self.moved.insert(
                thing,
                Move {
                    at,
                    seen,
                    late,
                    from_draft: false,
                },
            );
        }
        self.hold(shown);
    }

    /// A move also fixes every block without a place where it stands, so that
    /// nothing jumps when the project grows. Not before it is known which
    /// those are.
    fn hold(&mut self, shown: &At) {
        let kept = match &self.kept {
            _ if self.moved.is_empty() => return,
            Kept::Unread => return,
            Kept::Never => None,
            Kept::Here(kept) => Some(kept),
        };
        for (thing, at) in shown {
            let placed = kept.is_some_and(|kept| kept.contains_key(thing));
            if !placed && !self.moved.contains_key(thing) {
                self.held.entry(*thing).or_insert(*at);
            }
        }
    }

    /// Where each block goes that has a place.
    pub(super) fn all(&self) -> At {
        let mut places = match &self.kept {
            Kept::Here(kept) => kept.clone(),
            Kept::Unread | Kept::Never => At::new(),
        };
        places.extend(self.held.iter().map(|(thing, at)| (*thing, *at)));
        places.extend(self.moved.iter().map(|(thing, moved)| (*thing, moved.at)));
        places
    }

    /// Whether anything is not saved yet.
    pub(super) fn unsaved(&self) -> bool {
        !self.moved.is_empty() || !self.held.is_empty()
    }

    /// Whether the places are to be read again before the next save, as it
    /// could undo what someone else arranged since they were read.
    pub(super) fn unsure(&self) -> bool {
        let ready = matches!(self.kept, Kept::Here(_)) && self.sending.is_empty();
        ready && (!self.held.is_empty() || self.moved.values().any(|moved| moved.late))
    }

    /// What to save now, if there is anything and no save is on its way. Call
    /// [`Places::sent`] once it has settled.
    pub(super) fn send(&mut self) -> Option<Vec<CanvasPlace>> {
        let ready = matches!(self.kept, Kept::Here(_)) && self.sending.is_empty();
        if !ready || !self.unsaved() {
            return None;
        }
        let moved = self.moved.iter_mut().map(|(thing, moved)| {
            moved.seen.push(whole(moved.at));
            (*thing, moved.at)
        });
        let held = self.held.iter().map(|(thing, at)| (*thing, *at));
        self.sending = moved.chain(held).take(AT_ONCE).collect();
        let sending = self.sending.iter();
        Some(sending.map(|(thing, at)| place(*thing, *at)).collect())
    }

    /// The save has settled. What moved again meanwhile is still to be saved.
    pub(super) fn sent(&mut self, saved: bool) {
        for (thing, at) in std::mem::take(&mut self.sending) {
            let same = self.moved.get_mut(&thing).filter(|moved| moved.at == at);
            if !saved {
                if let Some(moved) = same {
                    moved.late = true;
                }
                continue;
            }
            if same.is_some() {
                self.moved.remove(&thing);
            }
            self.held.remove(&thing);
            if let Kept::Here(kept) = &mut self.kept {
                kept.insert(thing, at);
                self.accepted.insert(thing, at);
            }
        }
    }

    /// The places could not be read, so what was moved waits.
    pub(super) fn delayed(&mut self) {
        // Before the first answer nobody knows what a move was made from.
        if matches!(self.kept, Kept::Here(_)) {
            let moved = self.moved.values_mut();
            moved.for_each(|moved| moved.late = true);
        }
    }

    /// Gives up following the save that is on its way, as nobody will hear how
    /// it went. What it takes along is not sent again, and neither is what
    /// could undo the work of others: the places are not read again.
    pub(super) fn leave(&mut self) {
        let sent = std::mem::take(&mut self.sending);
        self.moved
            .retain(|thing, moved| !moved.late && sent.get(thing) != Some(&moved.at));
        self.held.clear();
    }

    /// Whether a move waits for an answer of the project before it is saved.
    pub(super) fn waiting(&self) -> bool {
        let unread = matches!(self.kept, Kept::Unread) && !self.moved.is_empty();
        unread || self.unsure()
    }

    /// Whether blocks were moved on a cluster that does not keep places.
    pub(super) fn only_here(&self) -> bool {
        matches!(self.kept, Kept::Never) && !self.moved.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::{place as in_project, *};

    fn service(number: u8) -> Thing {
        let id = format!("2c000000-0000-4000-8000-{number:012}");
        Thing::Service(id.parse().unwrap())
    }

    fn place(thing: Thing, at: BlockPosition) -> CanvasPlace {
        in_project(thing, at)
    }

    fn at(x: f32, y: f32) -> BlockPosition {
        BlockPosition { x, y }
    }

    fn shown() -> At {
        [(service(1), at(0., 0.)), (service(2), at(340.4, 0.))].into()
    }

    #[test]
    fn the_first_move_saves_every_block_and_a_later_one_only_itself() {
        let mut places = Places::default();
        let mut shown = shown();
        places.read(Some(&[]), &shown);
        assert_eq!(places.send(), None, "nothing moved");

        shown.insert(service(1), at(10.6, -20.));
        places.moved([service(1)], &shown);
        let saved = places.send().unwrap();
        let saved: Vec<_> = saved.iter().map(|place| (place.x, place.y)).collect();
        assert_eq!(saved, [(11, -20), (340, 0)]);
        places.sent(true);
        assert_eq!(places.all(), shown);
        assert_eq!(places.send(), None, "everything is saved");

        shown.insert(service(2), at(400., 0.));
        places.moved([service(2)], &shown);
        assert_eq!(places.send(), Some(vec![place(service(2), at(400., 0.))]));
    }

    #[test]
    fn an_acknowledged_move_stays_until_the_list_contains_its_place() {
        let mut places = Places::default();
        let mut shown = shown();
        places.read(Some(&[]), &shown);
        shown.insert(service(1), at(16., 32.));
        places.moved([service(1)], &shown);
        assert!(places.send().is_some());
        places.sent(true);
        places.read(Some(&[]), &shown);
        assert_eq!(places.all(), shown);

        let later = at(224., 96.);
        places.read(Some(&[place(service(1), later)]), &shown);
        assert_eq!(places.all()[&service(1)], later);
        assert_eq!(places.all()[&service(2)], shown[&service(2)]);
    }

    #[test]
    fn nothing_is_saved_before_the_arrangement_of_others_is_known() {
        let mut places = Places::default();
        let mut shown = shown();
        shown.insert(service(1), at(50., 50.));
        places.moved([service(1)], &shown);
        assert_eq!(places.send(), None);

        // The other block is where someone put it, not where it showed.
        let theirs = place(service(2), at(-900., 7.));
        places.read(Some(std::slice::from_ref(&theirs)), &shown);
        assert_eq!(places.all()[&service(2)], at(-900., 7.));
        assert_eq!(places.send(), Some(vec![place(service(1), at(50., 50.))]));
    }

    #[test]
    fn a_first_move_gives_way_where_others_arranged_blocks_meanwhile() {
        let mut places = Places::default();
        let mut shown = shown();
        places.read(Some(&[]), &shown);
        assert!(!places.unsure());
        shown.insert(service(1), at(50., 50.));
        places.moved([service(1)], &shown);
        assert!(places.unsure(), "the other block was put nowhere by anyone");

        let theirs = [
            place(service(1), at(700., 7.)),
            place(service(2), at(-900., 7.)),
        ];
        places.read(Some(&theirs), &shown);
        assert_eq!(places.all()[&service(2)], at(-900., 7.));
        assert!(!places.unsure());
        assert_eq!(places.send(), Some(vec![place(service(1), at(50., 50.))]));
    }

    #[test]
    fn a_move_that_could_not_be_saved_gives_way_to_a_later_one() {
        let shown = shown();
        let ours = place(service(1), at(0., 0.));
        let theirs = [
            place(service(1), at(700., 7.)),
            place(service(2), at(-900., 7.)),
        ];
        // It was sent in vain, or the places could not be read before.
        for sent in [true, false] {
            let mut places = Places::default();
            places.read(Some(&[]), &shown);
            places.moved([service(1)], &shown);
            if sent {
                assert_eq!(places.send().unwrap().len(), 2);
                places.sent(false);
            } else {
                places.delayed();
            }
            assert!(places.unsure() && places.unsaved());
            places.read(Some(&theirs), &shown);
            assert_eq!(places.all()[&service(1)], at(700., 7.));
            assert_eq!(places.all()[&service(2)], at(-900., 7.));
            assert!(!places.unsaved());
            assert_eq!(places.send(), None);
        }

        // The save got there although its answer was lost. Nobody else moved
        // it, so a move after that counts.
        let mut places = Places::default();
        places.read(Some(&[]), &shown);
        places.moved([service(1)], &shown);
        places.send().unwrap();
        places.sent(false);
        places.read(Some(std::slice::from_ref(&ours)), &shown);
        assert!(places.unsaved());
        assert_eq!(places.send().unwrap().len(), 2);
        places.sent(true);
        assert!(!places.unsaved());
    }

    #[test]
    fn a_place_that_this_console_sent_itself_is_no_later_one_of_others() {
        // The save that took the other block along is still on its way when
        // that one is moved, or its answer was lost.
        for lost in [false, true] {
            let mut places = Places::default();
            let mut shown = shown();
            places.read(Some(&[]), &shown);
            places.moved([service(1)], &shown);
            let sent = places.send().unwrap();
            assert_eq!(sent.len(), 2);
            if lost {
                places.sent(false);
            }
            shown.insert(service(2), at(50., 50.));
            places.moved([service(2)], &shown);
            if !lost {
                places.sent(true);
                places.send().unwrap();
                places.sent(false);
            }
            places.delayed();
            places.read(Some(&sent), &shown);
            assert_eq!(places.all()[&service(2)], at(50., 50.), "lost: {lost}");
            assert!(places.unsaved());
        }
    }

    #[test]
    fn a_move_from_before_the_first_answer_is_no_later_one_of_others() {
        let mut places = Places::default();
        let shown = shown();
        places.moved([service(1)], &shown);
        places.delayed();
        assert!(places.waiting());
        let old = place(service(1), at(700., 7.));
        places.read(Some(std::slice::from_ref(&old)), &shown);
        places.send().unwrap();
        places.sent(false);
        places.read(Some(std::slice::from_ref(&old)), &shown);
        assert_eq!(places.all()[&service(1)], at(0., 0.));
        places.read(Some(&[place(service(1), at(1., 1.))]), &shown);
        assert_eq!(places.all()[&service(1)], at(1., 1.));
    }

    #[test]
    fn a_move_outlasts_an_older_answer_and_a_failed_save() {
        let mut places = Places::default();
        let mut shown = shown();
        let before: Vec<_> = shown.iter().map(|(thing, at)| place(*thing, *at)).collect();
        places.read(Some(&before), &shown);
        shown.insert(service(1), at(90., 0.));
        places.moved([service(1)], &shown);
        assert_eq!(places.send().unwrap().len(), 1);
        assert_eq!(places.send(), None, "one save at a time");

        // It moves again while the save is on its way, and an answer from
        // before the save comes in.
        shown.insert(service(1), at(120., 0.));
        places.moved([service(1)], &shown);
        places.read(Some(&before), &shown);
        assert_eq!(places.all()[&service(1)], at(120., 0.));

        places.sent(false);
        assert_eq!(places.all()[&service(1)], at(120., 0.));
        assert_eq!(places.send(), Some(vec![place(service(1), at(120., 0.))]));
        places.sent(true);
        assert_eq!(places.send(), None);
    }

    #[test]
    fn whoever_leaves_sends_only_what_is_not_on_its_way() {
        let mut places = Places::default();
        let mut shown = shown();
        places.read(Some(&[]), &shown);
        places.moved([service(1)], &shown);
        assert_eq!(places.send().unwrap().len(), 2);
        shown.insert(service(1), at(90., 0.));
        places.moved([service(1)], &shown);
        // Nobody knows by now whether others put it somewhere.
        shown.insert(service(3), at(900., 0.));
        places.read(Some(&[]), &shown);
        places.leave();
        assert_eq!(places.send(), Some(vec![place(service(1), at(90., 0.))]));
        places.leave();
        assert_eq!(places.send(), None);
    }

    #[test]
    fn a_saved_place_keeps_the_part_of_a_point() {
        let mut places = Places::default();
        let shown = shown();
        let saved: Vec<_> = shown.iter().map(|(thing, at)| place(*thing, *at)).collect();
        places.read(Some(&saved), &shown);
        assert_eq!(places.all(), shown);
        places.read(Some(&saved), &At::new());
        assert_eq!(places.all()[&service(2)], at(340., 0.));
    }

    #[test]
    fn a_cluster_that_keeps_no_places_gets_no_save() {
        let mut places = Places::default();
        let shown = shown();
        places.read(None, &shown);
        assert!(!places.only_here());
        places.moved([service(1)], &shown);
        assert_eq!(places.all(), shown);
        assert_eq!(places.send(), None);
        assert!(places.only_here());
    }
    #[test]
    fn a_local_move_draft_respects_the_latest_shared_place() {
        let thing = service(1);
        let mut places = Places::default();
        let original = at(0., 0.);
        let moved = at(40., 20.);
        let shown = [(thing, moved)].into();
        places.read(Some(&[place(thing, original)]), &shown);
        places.moved([thing], &shown);
        let draft = places.draft().unwrap();

        for (latest, expected, waits) in [
            (original, moved, true),
            (at(90., 20.), at(90., 20.), false),
            (moved, moved, false),
        ] {
            let mut reopened = Places::default();
            reopened.restore(&draft);
            reopened.read(Some(&[place(thing, latest)]), &At::new());
            assert_eq!(reopened.all()[&thing], expected);
            assert_eq!(reopened.unsaved(), waits);
        }
    }
}
