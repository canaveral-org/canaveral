//! The latest service list that belongs to the current sign-in.

use canaveral_sdk::types::ServiceResource;
use gpui_kit::App;

use crate::api::{Live, Session};

#[derive(Default)]
pub(super) struct ProjectServices {
    epoch: Option<u64>,
    last: Option<Vec<ServiceResource>>,
}

impl ProjectServices {
    pub(super) fn update(
        &mut self,
        live: &Live<Vec<ServiceResource>>,
        session: &Session,
        cx: &App,
    ) {
        let epoch = session.epoch();
        if self.epoch != epoch {
            self.last = None;
            self.epoch = epoch;
        }
        if !live.for_current_session(cx) || live.refused() {
            self.last = None;
        } else if let Some(items) = live.state().items() {
            self.last = Some(items.to_vec());
        }
    }

    pub(super) fn list<'a>(&'a self, session: &Session) -> Option<&'a [ServiceResource]> {
        (self.epoch.is_some() && self.epoch == session.epoch())
            .then_some(self.last.as_deref())
            .flatten()
    }
}
