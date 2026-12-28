//! Where the blocks stand: what the project keeps, and on top of that the
//! moves that are not saved yet. This decides what to save and never sends it.

use std::collections::BTreeMap;

use canaveral_sdk::types::{CanvasKind, CanvasPlace};

use super::map::Thing;
use crate::canvas::BlockPosition;

/// The API takes this many blocks at a time.
const AT_ONCE: usize = 1_000;
/// The API takes no place further from the middle than this.
const EDGE: f32 = 1_000_000.;

type At = BTreeMap<Thing, BlockPosition>;

#[derive(Debug, Default)]
enum Kept {
    /// Not read yet, so it is unknown what a save would put aside.
    #[default]
    Unread,
    /// This cluster does not keep places.
    Never,
    Here(At),
}

#[derive(Debug, Default)]
pub struct Places {
    kept: Kept,
    moved: At,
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
        CanvasKind::Volume => Some(Thing::Volume(place.id)),
        // Not on this canvas yet. It keeps its place in the project.
        _ => None,
    }
}

/// None for what the project does not have yet, so that is never saved.
fn place(thing: Thing, at: BlockPosition) -> Option<CanvasPlace> {
    let (kind, id) = match thing {
        Thing::New => return None,
        Thing::Route(id) => (CanvasKind::Route, id),
        Thing::Service(id) => (CanvasKind::Service, id),
        Thing::Volume(id) => (CanvasKind::Volume, id),
    };
    let (x, y) = whole(at);
    Some(CanvasPlace { id, kind, x, y })
}

impl Places {
    /// Takes in what the project keeps, or that this cluster keeps nothing.
    /// `shown` is where the blocks are now.
    pub fn read(&mut self, answer: Option<&[CanvasPlace]>, shown: &At) {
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
                Kept::Here(places.collect())
            }
        };
        self.hold(shown);
    }

    /// Someone moved these blocks to where they are shown now.
    pub fn moved(&mut self, things: impl IntoIterator<Item = Thing>, shown: &At) {
        let things = things.into_iter();
        self.moved
            .extend(things.filter_map(|thing| Some((thing, *shown.get(&thing)?))));
        self.hold(shown);
    }

    /// A move also fixes every block without a place where it stands, so that
    /// nothing jumps when the project grows. Not before it is known which
    /// those are, or a save would undo what others arranged.
    fn hold(&mut self, shown: &At) {
        let kept = match &self.kept {
            _ if self.moved.is_empty() => return,
            Kept::Unread => return,
            Kept::Never => None,
            Kept::Here(kept) => Some(kept),
        };
        for (thing, at) in shown {
            if !kept.is_some_and(|kept| kept.contains_key(thing)) {
                self.moved.entry(*thing).or_insert(*at);
            }
        }
    }

    /// Where each block goes that has a place.
    pub fn all(&self) -> At {
        let mut places = match &self.kept {
            Kept::Here(kept) => kept.clone(),
            Kept::Unread | Kept::Never => At::new(),
        };
        places.extend(self.moved.iter().map(|(thing, at)| (*thing, *at)));
        places
    }

    /// What to save now, if there is anything and no save is on its way. Call
    /// [`Places::sent`] once it has settled.
    pub fn send(&mut self) -> Option<Vec<CanvasPlace>> {
        let ready = matches!(self.kept, Kept::Here(_)) && self.sending.is_empty();
        if !ready || self.moved.is_empty() {
            return None;
        }
        let moved = self.moved.iter().take(AT_ONCE);
        self.sending = moved.map(|(thing, at)| (*thing, *at)).collect();
        let sending = self.sending.iter();
        Some(
            sending
                .filter_map(|(thing, at)| place(*thing, *at))
                .collect(),
        )
    }

    /// The save has settled. What moved again meanwhile is still to be saved.
    pub fn sent(&mut self, saved: bool) {
        let sent = std::mem::take(&mut self.sending);
        let Kept::Here(kept) = &mut self.kept else {
            return;
        };
        if !saved {
            return;
        }
        for (thing, at) in sent {
            kept.insert(thing, at);
            if self.moved.get(&thing) == Some(&at) {
                self.moved.remove(&thing);
            }
        }
    }

    /// Gives up following the save that is on its way, as nobody will hear how
    /// it went. What it takes along is not sent again.
    pub fn leave(&mut self) {
        let sent = std::mem::take(&mut self.sending);
        self.moved.retain(|thing, at| sent.get(thing) != Some(at));
    }

    /// Whether a move waits for the first answer of the project.
    pub fn waiting(&self) -> bool {
        matches!(self.kept, Kept::Unread) && !self.moved.is_empty()
    }

    /// Whether blocks were moved on a cluster that does not keep places.
    pub fn only_here(&self) -> bool {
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
        in_project(thing, at).expect("the project has it")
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
}
