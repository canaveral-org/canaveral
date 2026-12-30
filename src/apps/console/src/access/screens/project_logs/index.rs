//! A project log's visible rows, updated by page rather than by frame.

use std::collections::BTreeSet;

use canaveral_sdk::types::Id;
use gpui_kit::{FollowMode, ListOffset, ListState};

use crate::service_panel::model::logs::{Entry, History, Key, PageChanges, Row};

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct LineKey(u64, pub Id, u64, u64);

impl LineKey {
    pub fn new(service: Id, (time, copy, sequence): Key) -> Self {
        Self(time, service, copy, sequence)
    }

    pub fn source(self) -> Key {
        (self.0, self.2, self.3)
    }
}

#[derive(Default)]
pub(super) struct Index {
    pub keys: Vec<LineKey>,
    pub notices: Vec<String>,
    unread: BTreeSet<LineKey>,
}

impl Index {
    pub fn new_lines(&self) -> usize {
        self.unread.len()
    }

    pub fn mark_seen(&mut self) {
        self.unread.clear();
    }

    pub fn notices(&mut self, notes: Vec<String>, list: &ListState) {
        if self.notices != notes {
            list.splice(0..self.notices.len(), notes.len());
            self.notices = notes;
        }
    }

    pub fn replace(&mut self, mut keys: Vec<LineKey>, list: &ListState) {
        keys.sort_unstable();
        let offset = list.logical_scroll_top();
        let prefix = self.notices.len();
        let next = offset
            .item_ix
            .checked_sub(prefix)
            .and_then(|index| self.keys.get(index))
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

    pub fn add_page(
        &mut self,
        service: Id,
        history: &History,
        page: &PageChanges,
        shows: impl Fn(&Row) -> bool,
        list: &ListState,
    ) {
        let prefix = self.notices.len();
        for &(key, _) in &page.evicted {
            self.unread.remove(&LineKey::new(service, key));
        }
        let mut removed: Vec<_> = page
            .evicted
            .iter()
            .map(|(key, _)| key)
            .chain(&page.moved)
            .filter_map(|&key| self.keys.binary_search(&LineKey::new(service, key)).ok())
            .collect();
        removed.sort_unstable();
        removed.dedup();
        while let Some(last) = removed.pop() {
            let mut first = last;
            while removed.last().is_some_and(|&index| index + 1 == first) {
                first = removed.pop().expect("adjacent removed row");
            }
            self.keys.drain(first..=last);
            list.splice(prefix + first..prefix + last + 1, 0);
        }

        // Every page's keys are already sorted. Group adjacent insertions so
        // the list preserves the measurements and anchor of its existing rows.
        let following = list.is_following_tail();
        if following {
            self.mark_seen();
        }
        let mut inserts: Vec<(usize, Vec<LineKey>)> = Vec::new();
        for &source in &page.added {
            let Some(row) = history.rows.get(&source).filter(|row| shows(row)) else {
                continue;
            };
            let key = LineKey::new(service, source);
            let index = match self.keys.binary_search(&key) {
                Ok(_) => continue,
                Err(index) => index,
            };
            if !following && matches!(row.entry, Entry::Line(_)) {
                self.unread.insert(key);
            }
            if let Some((_, keys)) = inserts.last_mut().filter(|(at, _)| *at == index) {
                keys.push(key);
            } else {
                inserts.push((index, vec![key]));
            }
        }
        for (index, keys) in inserts.into_iter().rev() {
            list.splice(prefix + index..prefix + index, keys.len());
            self.keys.splice(index..index, keys);
        }
        if following {
            list.set_follow_mode(FollowMode::Tail);
        }
    }
}
