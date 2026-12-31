//! A cursor belongs to one open Logs view and one confirmed sign-in.

use std::time::Duration;

use canaveral_sdk::{Error, GetServiceLogsOptions, types::ServiceLogs};
use gpui_kit::{App, Context, Entity, Subscription, Task};

use crate::{
    bridge,
    model::format,
    service_panel::model::logs::{History, PageChanges},
};

use super::{Place, Session};

const FOLLOW: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadState {
    Loading,
    Current,
    Behind(u64),
    Refused,
    Missing,
}

pub(crate) struct LogReader {
    place: Place,
    session: Entity<Session>,
    sign_in: Option<(canaveral_sdk::types::Id, u64)>,
    cursor: Option<String>,
    /// No position was accepted since one was refused.
    refused: bool,
    reading: Option<Task<()>>,
    pub(crate) history: History,
    pub(crate) state: ReadState,
    pub(crate) changes: PageChanges,
    pub(crate) revision: u64,
    drawn: bool,
    held: bool,
    paused: bool,
    _session: Subscription,
}

impl LogReader {
    pub(crate) fn new(place: Place, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let sign_in = session.read(cx).confirmed_sign_in();
        Self {
            _session: cx.observe(&session, |this, _, cx| {
                if !this.authorized(cx) {
                    this.clear(cx);
                }
            }),
            place,
            session,
            sign_in,
            cursor: None,
            refused: false,
            reading: None,
            history: History::default(),
            state: ReadState::Loading,
            changes: PageChanges::default(),
            revision: 0,
            drawn: false,
            held: true,
            paused: false,
        }
    }

    pub(crate) fn authorized(&self, cx: &App) -> bool {
        self.sign_in.is_some() && self.sign_in == self.session.read(cx).confirmed_sign_in()
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.history = History::default();
        self.changes = PageChanges::default();
        self.revision += 1;
        self.cursor = None;
        self.reading = None;
        self.state = ReadState::Refused;
        cx.notify();
    }

    pub(crate) fn set_paused(&mut self, paused: bool) {
        if paused && !self.paused && !matches!(self.state, ReadState::Refused | ReadState::Missing)
        {
            self.reading = None;
            self.held = true;
        }
        self.paused = paused;
    }

    pub(crate) fn seen(&mut self, cx: &mut Context<Self>) {
        if self.paused {
            return;
        }
        self.drawn = true;
        if std::mem::take(&mut self.held) {
            self.read(cx);
        }
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        if !self.authorized(cx) {
            return;
        }
        let Some(client) = self.session.read(cx).client.as_ref() else {
            return;
        };
        let (org, project, id) = self.place;
        let call = client.get_service_logs(
            org,
            project,
            id,
            GetServiceLogsOptions {
                replica: None,
                cursor: self.cursor.clone(),
            },
        );
        let answer = bridge::run(cx, async move { call.await?.decode::<ServiceLogs>() });
        self.reading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let delay = this.update(cx, |this, cx| this.answered(answer, cx));
            if let Ok(Some(delay)) = delay {
                if !delay.is_zero() {
                    cx.background_executor().timer(delay).await;
                }
                let _ = this.update(cx, |this, cx| {
                    if this.drawn {
                        this.read(cx);
                    } else {
                        this.held = true;
                    }
                });
            }
        }));
    }

    fn behind(&mut self) {
        if !matches!(self.state, ReadState::Behind(_)) {
            self.state = ReadState::Behind(format::now());
        }
    }

    fn answered(
        &mut self,
        answer: Result<ServiceLogs, Error>,
        cx: &mut Context<Self>,
    ) -> Option<Duration> {
        if !self.authorized(cx) {
            self.clear(cx);
            return None;
        }
        self.changes = PageChanges::default();
        self.revision += 1;
        let delay = match answer {
            Ok(mut answer) => {
                let delay = if answer.more { Duration::ZERO } else { FOLLOW };
                self.refused &= self.cursor.is_none();
                self.cursor = Some(std::mem::take(&mut answer.cursor));
                self.changes = self.history.add(answer);
                self.state = ReadState::Current;
                Some(delay)
            }
            Err(error) if error.status() == Some(401) => {
                self.clear(cx);
                self.session
                    .update(cx, |session, cx| session.report(&error, cx));
                None
            }
            Err(error) if matches!(error.status(), Some(403 | 404)) => {
                self.clear(cx);
                if error.status() == Some(404) {
                    self.state = ReadState::Missing;
                }
                None
            }
            Err(error)
                if matches!(error.status(), Some(400 | 410)) && self.cursor.take().is_some() =>
            {
                self.history.replay();
                if std::mem::replace(&mut self.refused, true) {
                    self.behind();
                    Some(RETRY)
                } else {
                    Some(Duration::ZERO)
                }
            }
            Err(error) => {
                self.behind();
                let interval = if error.is_transient() { FOLLOW } else { RETRY };
                Some(interval.max(error.retry_after().unwrap_or_default()))
            }
        };
        // A visible view draws the answer and immediately resumes a held
        // read when more is ready. A hidden view waits for its next frame.
        self.drawn = false;
        cx.notify();
        delay
    }
}
