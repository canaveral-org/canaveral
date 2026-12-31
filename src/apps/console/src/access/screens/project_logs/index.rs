//! A project log's visible rows, updated by page rather than by frame.

use std::collections::{BTreeMap, BTreeSet};

use canaveral_sdk::types::Id;
use gpui_kit::{FollowMode, ListOffset, ListState};

use crate::service_panel::model::logs::{Entry, History, Key, PageChanges, Row};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct LineKey(u64, pub Id, u64, u64);

impl LineKey {
    pub(super) fn new(service: Id, (time, copy, sequence): Key) -> Self {
        Self(time, service, copy, sequence)
    }

    pub(super) fn source(self) -> Key {
        (self.0, self.2, self.3)
    }
}

#[derive(Default)]
pub(super) struct Index {
    pub keys: Vec<LineKey>,
    unread: BTreeSet<LineKey>,
}

impl Index {
    pub(super) fn new_lines(&self) -> usize {
        self.unread.len()
    }

    pub(super) fn mark_seen(&mut self) {
        self.unread.clear();
    }

    pub(super) fn replace(&mut self, mut keys: Vec<LineKey>, list: &ListState, prefix: usize) {
        keys.sort_unstable();
        let offset = list.logical_scroll_top();
        let next = self
            .keys
            .get(
                offset
                    .item_ix
                    .checked_sub(prefix)
                    .unwrap_or(self.keys.len()),
            )
            .and_then(|key| keys.binary_search(key).ok());
        list.splice(prefix..prefix + self.keys.len(), keys.len());
        self.keys = keys;
        if let Some(index) = next.filter(|_| !list.is_following_tail()) {
            list.scroll_to(ListOffset {
                item_ix: prefix + index,
                ..offset
            });
        }
        self.mark_seen();
    }

    pub(super) fn add_page(
        &mut self,
        service: Id,
        history: &History,
        page: &PageChanges,
        shows: impl Fn(&Row) -> bool,
        list: &ListState,
        prefix: usize,
    ) {
        let mut edits = BTreeMap::<usize, RowEdit>::new();
        for &(key, _) in &page.evicted {
            self.unread.remove(&LineKey::new(service, key));
        }
        for &source in page.evicted.iter().map(|(key, _)| key).chain(&page.moved) {
            if let Ok(index) = self.keys.binary_search(&LineKey::new(service, source)) {
                edits.entry(index).or_default().remove = true;
            }
        }
        let following = list.is_following_tail();
        if following {
            self.mark_seen();
        }
        for &source in &page.added {
            let Some(row) = history.rows.get(&source).filter(|row| shows(row)) else {
                continue;
            };
            let key = LineKey::new(service, source);
            let index = match self.keys.binary_search(&key) {
                Ok(index) if edits.get(&index).is_some_and(|edit| edit.remove) => index,
                Ok(_) => continue,
                Err(index) => index,
            };
            if !following && matches!(row.entry, Entry::Line(_)) {
                self.unread.insert(key);
            }
            edits.entry(index).or_default().insert.push(key);
        }
        let splices = splices(edits);
        merge(&mut self.keys, &splices);
        // Updating the view from the end preserves the measurements and anchor
        // of every row between edits, even when logs from readers interleave.
        for edit in splices.into_iter().rev() {
            list.splice(prefix + edit.start..prefix + edit.end, edit.insert.len());
        }
        if following {
            list.set_follow_mode(FollowMode::Tail);
        }
    }
}

#[derive(Default)]
struct RowEdit {
    remove: bool,
    insert: Vec<LineKey>,
}

struct Splice {
    start: usize,
    end: usize,
    insert: Vec<LineKey>,
}

fn splices(edits: BTreeMap<usize, RowEdit>) -> Vec<Splice> {
    let mut splices: Vec<Splice> = Vec::new();
    for (index, edit) in edits {
        let end = index + usize::from(edit.remove);
        if let Some(last) = splices.last_mut().filter(|last| last.end == index) {
            last.insert.extend(edit.insert);
            last.end = end;
        } else {
            splices.push(Splice {
                start: index,
                end,
                insert: edit.insert,
            });
        }
    }
    splices
}

fn merge(keys: &mut Vec<LineKey>, splices: &[Splice]) {
    match splices {
        [] => return,
        [edit] if edit.start == keys.len() => {
            keys.extend_from_slice(&edit.insert);
            return;
        }
        _ => {}
    }
    let inserted = splices.iter().map(|edit| edit.insert.len()).sum::<usize>();
    let removed = splices
        .iter()
        .map(|edit| edit.end - edit.start)
        .sum::<usize>();
    let mut combined = Vec::with_capacity(keys.len() - removed + inserted);
    let mut previous = 0;
    for edit in splices {
        combined.extend_from_slice(&keys[previous..edit.start]);
        combined.extend_from_slice(&edit.insert);
        previous = edit.end;
    }
    combined.extend_from_slice(&keys[previous..]);
    *keys = combined;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{ListAlignment, px};

    use super::*;
    use crate::service_panel::model::logs::Line;

    #[test]
    fn a_page_can_evict_interleaved_rows_and_move_a_gap_without_losing_other_rows() {
        let first = Id::from_u128(1);
        let second = Id::from_u128(2);
        let source = |time| (time, 0, time);
        let one = |time| LineKey::new(first, source(time));
        let two = |time| LineKey::new(second, source(time));
        let mut index = Index::default();
        let list = ListState::new(0, ListAlignment::Top, px(100.));
        index.replace(
            vec![one(1), two(2), one(3), two(4), one(5), two(6), one(7)],
            &list,
            0,
        );
        index.unread.extend([one(1), one(5)]);
        let mut history = History::default();
        for time in [2, 6, 8] {
            let entry = if time == 6 {
                Entry::Gap(crate::service_panel::model::logs::Gap::Lines)
            } else {
                Entry::Line(Line {
                    container: "main".into(),
                    text: "fresh".into(),
                    error: false,
                })
            };
            history.rows.insert(
                source(time),
                Arc::new(Row {
                    millis: Some(time),
                    machine: None,
                    entry,
                }),
            );
        }
        index.add_page(
            first,
            &history,
            &PageChanges {
                added: [2, 6, 8].map(source).into(),
                moved: vec![source(3)],
                evicted: vec![(source(1), true), (source(5), true)],
                ..PageChanges::default()
            },
            |_| true,
            &list,
            0,
        );
        assert_eq!(
            index.keys,
            [one(2), two(2), two(4), one(6), two(6), one(7), one(8)]
        );
        assert_eq!(list.item_count(), index.keys.len());
        assert_eq!(index.new_lines(), 2);
    }
}
