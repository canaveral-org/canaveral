//! Keep the current browser tab's places and drafts in memory.

use std::{cell::RefCell, collections::BTreeMap};

use canaveral_sdk::types::Id;

use super::Session;
use crate::model::route::Route;

#[derive(Default)]
pub(super) struct Visits(RefCell<BTreeMap<Id, Visit>>);

#[derive(Default)]
struct Visit {
    route: Option<Route>,
    project: Option<(Id, Id)>,
    drafts: BTreeMap<Id, String>,
}

impl Session {
    pub fn follow_places(&mut self) {
        self.keeps_places = true;
    }

    fn account_for_places(&self) -> Option<Id> {
        self.keeps_places
            .then(|| self.state.me())
            .flatten()
            .map(|me| me.account.id)
    }

    pub fn last_place(&self) -> Option<Route> {
        let account = self.account_for_places()?;
        self.visits.0.borrow().get(&account)?.route
    }

    pub fn keep_place(&self, route: Route) {
        if route.keep().is_some() {
            if let Some(account) = self.account_for_places() {
                self.visits.0.borrow_mut().entry(account).or_default().route = Some(route);
            }
        }
    }

    pub fn last_project(&self) -> Option<(Id, Id)> {
        let account = self.account_for_places()?;
        self.visits.0.borrow().get(&account)?.project
    }

    pub fn keep_project(&self, organisation: Id, project: Id) {
        if let Some(account) = self.account_for_places() {
            self.visits
                .0
                .borrow_mut()
                .entry(account)
                .or_default()
                .project = Some((organisation, project));
        }
    }

    pub fn last_drafts(&self, account: Id, project: Id) -> Option<String> {
        self.visits
            .0
            .borrow()
            .get(&account)?
            .drafts
            .get(&project)
            .cloned()
    }

    pub fn keep_drafts(&self, account: Id, project: Id, drafts: Option<&str>) {
        if !self.keeps_places {
            return;
        }
        let mut visits = self.visits.0.borrow_mut();
        let visit = visits.entry(account).or_default();
        match drafts {
            Some(drafts) => {
                visit.drafts.insert(project, drafts.to_owned());
            }
            None => {
                visit.drafts.remove(&project);
            }
        }
    }
}
