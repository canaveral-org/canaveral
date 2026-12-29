//! A cursor belongs to one open Logs view and one confirmed sign-in.

use std::time::Duration;

use canaveral_sdk::{types::ServiceLogs, Error, GetServiceLogsOptions};
use gpui_kit::{App, Context, Entity, Subscription, Task};

use crate::{bridge, model::format, service_panel::model::logs::History};

use super::{expired, Place, Session};

const FOLLOW: Duration = Duration::from_secs(2);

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
    reading: Option<Task<()>>,
    pub(crate) history: History,
    pub(crate) state: ReadState,
    pub(crate) changes: Vec<u64>,
    _session: Subscription,
}

impl LogReader {
    pub(crate) fn new(place: Place, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let sign_in = session.read(cx).confirmed_sign_in();
        let mut this = Self {
            _session: cx.observe(&session, |this, _, cx| {
                if !this.authorized(cx) {
                    this.clear(cx);
                }
            }),
            place,
            session,
            sign_in,
            cursor: None,
            reading: None,
            history: History::default(),
            state: ReadState::Loading,
            changes: Vec::new(),
        };
        this.read(cx);
        this
    }

    pub(crate) fn authorized(&self, cx: &App) -> bool {
        self.sign_in.is_some() && self.sign_in == self.session.read(cx).confirmed_sign_in()
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.history = History::default();
        self.changes.clear();
        self.cursor = None;
        self.reading = None;
        self.state = ReadState::Refused;
        cx.notify();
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
                let _ = this.update(cx, |this, cx| this.read(cx));
            }
        }));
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
        self.changes.clear();
        let delay = match answer {
            Ok(mut answer) => {
                let delay = if answer.more { Duration::ZERO } else { FOLLOW };
                self.cursor = Some(std::mem::take(&mut answer.cursor));
                self.changes = self.history.add(answer);
                self.state = ReadState::Current;
                Some(delay)
            }
            Err(error) if expired(&error) => {
                self.clear(cx);
                self.session
                    .update(cx, |session, cx| session.report(&error, cx));
                None
            }
            Err(error)
                if error.is_transient()
                    || error.status().is_some_and(|s| (200..300).contains(&s)) =>
            {
                if !matches!(self.state, ReadState::Behind(_)) {
                    self.state = ReadState::Behind(format::now());
                }
                Some(FOLLOW.max(error.retry_after().unwrap_or_default()))
            }
            Err(error) => {
                self.clear(cx);
                if error.status() == Some(404) {
                    self.state = ReadState::Missing;
                }
                None
            }
        };
        cx.notify();
        delay
    }
}
