//! The screen of a simulator that the signed-in person borrowed, for as long as they
//! look at it, and what they do on it.

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    panic,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use canaveral_sdk::{
    types::{EphemeralGeneration, EphemeralRequest, Id},
    CanaveralClient, CapabilityCall, CapabilitySession, Credentials, DisplayFrame, Error,
};
use gpui_kit::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, Subscription, Task, WeakEntity,
};
use image::ImageFormat;
use serde_json::{json, Value};
use tokio::sync::Notify;

use super::{
    changes::{client, report},
    Session,
};
use crate::{
    bridge,
    model::{
        errors::{self, Wording},
        screen_keys::Press,
        session::{Session as State, SignedOut},
        simulator_keys::code,
    },
};

/// The largest picture that the API sends.
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 1024;

/// What the simulator shows: rows from the top, each pixel as blue, green, red and opacity.
#[derive(Debug, PartialEq, Eq)]
pub struct SimulatorPicture {
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug)]
pub enum SimulatorState {
    Connecting,
    Shown(Arc<SimulatorPicture>),
    /// The connection ended, or was refused.
    Ended(Wording),
}

/// Who borrowed a simulator, and where: nobody else may use its key.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Borrower {
    installation: String,
    account: Id,
}

impl Borrower {
    /// The person who is signed in now.
    fn of(session: &Session) -> Option<Self> {
        session.state().me().map(|me| Self {
            installation: session.address().to_owned(),
            account: me.account.id,
        })
    }
}

/// The leases whose key this Console holds. The API gives a key once, so they stay until
/// their borrower signs out, also while the API does not answer.
#[derive(Default)]
struct Held {
    leases: HashMap<(Borrower, Id), Arc<Lease>>,
    session: Option<Subscription>,
}

impl Global for Held {}

/// Forgets the keys of this installation that are not of the person who is signed in.
fn forget(session: Entity<Session>, cx: &mut App) {
    let session = session.read(cx);
    let now = Borrower::of(session);
    let signed_out = matches!(
        session.state(),
        State::SignedOut(SignedOut::NotSignedIn | SignedOut::OtherInstallation)
    );
    // In every other state it is not known yet who goes on.
    if now.is_none() && !signed_out {
        return;
    }
    let installation = session.address().to_owned();
    let leases = &mut cx.default_global::<Held>().leases;
    leases.retain(|(borrower, _), _| {
        borrower.installation != installation || Some(borrower) == now.as_ref()
    });
}

struct Lease {
    request: EphemeralRequest,
    id: Id,
    line: Arc<tokio::sync::Mutex<Line>>,
}

/// The way into the simulator. Whoever has it makes the next change, so they arrive one
/// at a time and in order.
#[derive(Default)]
struct Line {
    session: Option<CapabilitySession>,
    channel: Id,
    /// The number of the last change on this channel.
    last: u64,
    view: Option<u64>,
}

struct Opened {
    frames: canaveral_sdk::EventStream<DisplayFrame>,
    channel: Id,
    view: u64,
    buttons: Vec<String>,
}

impl Line {
    fn session(&self) -> Result<&CapabilitySession, Error> {
        self.session.as_ref().ok_or(Error::InvalidRequest {
            reason: "the screen is not open",
        })
    }

    async fn change(&mut self, operation: &str, arguments: Value) -> Result<Value, Error> {
        let session = self.session()?.clone();
        self.last += 1;
        self.call(&session, operation, Some(self.last), arguments)
            .await
    }

    async fn call(
        &self,
        session: &CapabilitySession,
        operation: &str,
        mutation: Option<u64>,
        arguments: Value,
    ) -> Result<Value, Error> {
        let call = CapabilityCall {
            channel: self.channel,
            operation: operation.into(),
            mutation,
            arguments,
        };
        Ok(session.invoke(call).await?.data)
    }

    async fn close(&mut self) {
        if let Some(view) = self.view.take() {
            let _ = self.change("display.close", json!({ "view": view })).await;
        }
    }
}

impl Lease {
    async fn claim(&self, client: &CanaveralClient) -> Result<CapabilitySession, Error> {
        let scope = &self.request.project;
        let (organisation, project) = (scope.organisation_id, scope.project_id);
        let generation = self.request.generation;
        let issued = client
            .issue_lease_key(
                organisation,
                project,
                self.request.id,
                self.id,
                EphemeralGeneration { generation },
            )
            .await?
            .value()?
            .value;
        let key = Credentials::lease_key(issued.lease_key).map_err(|_| {
            let reason = "the lease key is not one";
            Error::InvalidRequest { reason }
        })?;
        Ok(client.capability_session(organisation, project, self.request.id, self.id, key))
    }

    async fn open(&self, client: &CanaveralClient) -> Result<Opened, Error> {
        let mut line = self.line.lock().await;
        let session = match &line.session {
            Some(session) => session.clone(),
            None => line.session.insert(self.claim(client).await?).clone(),
        };
        let channel = session.get_capabilities().await?.value()?.value.channel;
        if line.channel != channel {
            *line = Line {
                session: line.session.take(),
                channel,
                ..Line::default()
            };
        }
        // The last screen may not have ended yet, and the simulator shows one.
        line.close().await;
        let size = json!({ "max_width": WIDTH, "max_height": HEIGHT });
        let opened = line.change("display.open", size).await?;
        let view = opened["view"].as_u64().unwrap_or_default();
        line.view = Some(view);
        let controls = line
            .call(&session, "device.controls", None, json!({}))
            .await?;
        let buttons = controls["buttons"].as_array().into_iter().flatten();
        Ok(Opened {
            frames: session.display_frames(channel, view),
            channel,
            view,
            buttons: buttons
                .filter_map(|button| Some(button.as_str()?.to_owned()))
                .collect(),
        })
    }
}

/// Opens the screen in a task of its own. The API gives the key once, so its answer has
/// to arrive also when the person closes the screen meanwhile.
async fn open(client: CanaveralClient, lease: Arc<Lease>) -> Result<Opened, Error> {
    match tokio::spawn(async move { lease.open(&client).await }).await {
        Ok(opened) => opened,
        Err(error) if error.is_panic() => panic::resume_unwind(error.into_panic()),
        // The Console quits.
        Err(_) => std::future::pending().await,
    }
}

/// The key that this Console holds for a lease, or will claim for it.
fn lease(request: &EphemeralRequest, id: Id, cx: &mut App) -> Result<Arc<Lease>, Wording> {
    let session = Session::global(cx);
    let borrower = Borrower::of(session.read(cx)).ok_or(errors::NOT_SIGNED_IN)?;
    if cx.default_global::<Held>().session.is_none() {
        let watching = cx.observe(&session, forget);
        cx.default_global::<Held>().session = Some(watching);
    }
    let leases = &mut cx.default_global::<Held>().leases;
    let lease = leases.entry((borrower, id)).or_insert_with(|| {
        Arc::new(Lease {
            request: request.clone(),
            id,
            line: Arc::default(),
        })
    });
    Ok(lease.clone())
}

/// Something the borrower does on the simulator.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Act {
    Finger {
        at: (u16, u16),
        down: bool,
    },
    /// The finger goes on, from wherever it is.
    Move {
        at: (u16, u16),
    },
    Key {
        code: String,
        down: bool,
    },
    Press {
        button: String,
    },
}

impl Act {
    fn call(self) -> (&'static str, Value) {
        let pointer = |(x, y): (u16, u16), down: bool| {
            let arguments = json!({ "x": x, "y": y, "buttons": u8::from(down) });
            ("input.pointer", arguments)
        };
        match self {
            Self::Finger { at, down } => pointer(at, down),
            Self::Move { at } => pointer(at, true),
            Self::Key { code, down } => ("input.keys", json!({ "codes": [code], "pressed": down })),
            Self::Press { button } => ("device.press", json!({ "button": button, "hold_ms": 0 })),
        }
    }
}

/// What the borrower did and the simulator did not get yet.
#[derive(Default)]
struct Acts {
    waiting: Mutex<Waiting>,
    more: Notify,
}

#[derive(Default)]
struct Waiting {
    acts: VecDeque<Act>,
    finger: Option<(u16, u16)>,
    keys: BTreeSet<String>,
    over: bool,
}

impl Acts {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn point(&self, at: (u16, u16), down: bool) {
        let mut waiting = self.waiting();
        if waiting.over {
            return;
        }
        match (waiting.finger, down) {
            // Nothing hovers over a touch screen.
            (None, false) => return,
            (Some(_), true) => {
                // One that did not go out yet is overtaken.
                if matches!(waiting.acts.back(), Some(Act::Move { .. })) {
                    waiting.acts.pop_back();
                }
                waiting.acts.push_back(Act::Move { at });
            }
            _ => waiting.acts.push_back(Act::Finger { at, down }),
        }
        waiting.finger = down.then_some(at);
        drop(waiting);
        self.more.notify_one();
    }

    fn key(&self, code: String, down: bool) {
        let mut waiting = self.waiting();
        if waiting.over {
            return;
        }
        let changed = if down {
            waiting.keys.insert(code.clone())
        } else {
            waiting.keys.remove(&code)
        };
        // The simulator repeats a key that stays down by itself.
        if changed {
            waiting.acts.push_back(Act::Key { code, down });
            self.more.notify_one();
        }
    }

    fn press(&self, button: String) {
        let mut waiting = self.waiting();
        if !waiting.over {
            waiting.acts.push_back(Act::Press { button });
            self.more.notify_one();
        }
    }

    /// Lets go of everything. Nothing comes after it.
    fn end(&self) {
        let mut waiting = self.waiting();
        if let Some(at) = waiting.finger.take() {
            waiting.acts.push_back(Act::Finger { at, down: false });
        }
        for code in std::mem::take(&mut waiting.keys) {
            waiting.acts.push_back(Act::Key { code, down: false });
        }
        waiting.over = true;
        self.more.notify_one();
    }

    async fn next(&self) -> Option<Act> {
        loop {
            {
                let mut waiting = self.waiting();
                if let Some(act) = waiting.acts.pop_front() {
                    return Some(act);
                }
                if waiting.over {
                    return None;
                }
            }
            self.more.notified().await;
        }
    }
}

/// Carries out what the borrower does until the screen closes or ends.
async fn follow(line: Arc<tokio::sync::Mutex<Line>>, channel: Id, view: u64, acts: Arc<Acts>) {
    while let Some(act) = acts.next().await {
        let mut line = line.lock().await;
        // On another channel nothing of this screen is held down.
        if line.channel != channel {
            return;
        }
        let (operation, arguments) = act.call();
        // The picture shows what came of it. When the lease ended, it ends too.
        let _ = line.change(operation, arguments).await;
    }
    let mut line = line.lock().await;
    // The numbers of the views start again on every channel.
    if (line.channel, line.view) == (channel, Some(view)) {
        line.close().await;
    }
}

fn picture(frame: &DisplayFrame) -> Option<Arc<SimulatorPicture>> {
    let image = image::load_from_memory_with_format(&frame.png, ImageFormat::Png).ok()?;
    let image = image.into_rgba8();
    let (width, height) = image.dimensions();
    let mut pixels = image.into_raw();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(SimulatorPicture {
        width: width.try_into().ok()?,
        height: height.try_into().ok()?,
        pixels,
    }))
}

/// One connection to a simulator. Dropping it ends the connection.
pub struct SimulatorScreen {
    state: SimulatorState,
    buttons: Vec<String>,
    acts: Arc<Acts>,
    _task: Task<()>,
}

impl Drop for SimulatorScreen {
    fn drop(&mut self) {
        self.acts.end();
    }
}

impl SimulatorScreen {
    /// `id` is the lease of the request.
    pub fn open(request: &EphemeralRequest, id: Id, cx: &mut App) -> Entity<Self> {
        let lease = client(cx).and_then(|client| Ok((client, lease(request, id, cx)?)));
        cx.new(|cx| {
            let acts = Arc::<Acts>::default();
            let (state, task) = match lease {
                Ok((client, lease)) => (
                    SimulatorState::Connecting,
                    Self::watch(client, lease, acts.clone(), cx),
                ),
                Err(wording) => (SimulatorState::Ended(wording), Task::ready(())),
            };
            Self {
                state,
                buttons: Vec::new(),
                acts,
                _task: task,
            }
        })
    }

    fn watch(
        client: CanaveralClient,
        lease: Arc<Lease>,
        acts: Arc<Acts>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let opened = bridge::run(cx, open(client, lease.clone()));
        cx.spawn(async move |this, cx| {
            let Opened {
                mut frames,
                channel,
                view,
                buttons,
            } = match opened.await {
                Ok(opened) => opened,
                Err(error) => return Self::ended(&this, &error, cx),
            };
            // It goes on after the screen is closed, to let go of what is held down.
            cx.update(|cx| {
                bridge::listen(cx, follow(lease.line.clone(), channel, view, acts)).detach()
            });
            if this.update(cx, |this, _| this.buttons = buttons).is_err() {
                return;
            }
            loop {
                let next = cx.update(|cx| {
                    bridge::listen(cx, async move {
                        let next = match frames.next().await {
                            Some(Ok(frame)) => picture(&frame).ok_or(Error::IntegrityMismatch),
                            Some(Err(error)) => Err(error),
                            None => Err(Error::Closed { code: None }),
                        };
                        (frames, next)
                    })
                });
                let next = match next.await {
                    (rest, Ok(next)) => {
                        frames = rest;
                        next
                    }
                    (_, Err(error)) => return Self::ended(&this, &error, cx),
                };
                let shown = this.update(cx, |this, cx| {
                    this.state = SimulatorState::Shown(next);
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
        })
    }

    fn ended(this: &WeakEntity<Self>, error: &Error, cx: &mut AsyncApp) {
        let _ = this.update(cx, |this, cx| {
            this.state = SimulatorState::Ended(errors::describe_simulator_screen(error));
            this.acts.end();
            cx.notify();
            report(error, cx);
        });
    }

    pub fn state(&self) -> &SimulatorState {
        &self.state
    }

    /// The names of the buttons that this device has.
    pub fn buttons(&self) -> &[String] {
        &self.buttons
    }

    pub fn press(&self, button: String) {
        self.acts.press(button);
    }

    pub fn keys(&self, presses: impl IntoIterator<Item = Press>) {
        for (keysym, down) in presses {
            if let Some(code) = code(keysym) {
                self.acts.key(code, down);
            }
        }
    }

    /// Puts a finger on the picture, moves it or lifts it. Only the first button of a
    /// mouse is a finger.
    pub fn point(&self, at: (u16, u16), buttons: u8) {
        self.acts.point(at, buttons & 1 == 1);
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use canaveral_sdk::{
        generate_credential,
        testing::{FakeApi, FakeResponse},
        CredentialKind,
    };

    use super::*;

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        runtime.unwrap().block_on(future)
    }

    #[test]
    fn a_screen_that_ended_leaves_the_one_after_it_alone() {
        let id = |last: u8| Id::from_bytes([last; 16]);
        let (first, second) = (id(1), id(2));
        // Every channel counts its views from the start.
        for (now, sent) in [
            (first, &["input.pointer", "display.close"][..]),
            (second, &[]),
        ] {
            let api = FakeApi::new();
            for _ in sent {
                api.reply("invokeCapability", FakeResponse::new(200, json!({})));
            }
            let key = generate_credential(CredentialKind::LeaseKey).unwrap();
            let key = Credentials::lease_key(key.expose().to_owned()).unwrap();
            let session = api
                .client()
                .capability_session(id(3), id(4), id(5), id(6), key);
            let line = Arc::new(tokio::sync::Mutex::new(Line {
                session: Some(session),
                channel: now,
                last: 1,
                view: Some(1),
            }));
            let acts = Arc::<Acts>::default();
            acts.point((2, 2), true);
            acts.waiting().acts.clear();
            acts.end();
            block_on(follow(line.clone(), first, 1, acts));
            let requests = api.requests().into_iter();
            let requests: Vec<_> = requests
                .map(|sent| sent.body["request"]["operation"].clone())
                .collect();
            assert_eq!(requests, sent);
            assert_eq!(block_on(line.lock()).view.is_some(), now == second);
        }
    }

    #[test]
    fn nothing_is_held_down_after_the_end() {
        let acts = Acts::default();
        acts.end();
        acts.point((1, 1), true);
        acts.key("KeyA".into(), true);
        acts.press("home".into());
        assert_eq!(block_on(acts.next()), None);
    }

    #[test]
    fn a_slow_simulator_gets_a_drag_in_fewer_steps_and_is_let_go() {
        let acts = Acts::default();
        acts.point((1, 1), false);
        acts.point((2, 2), true);
        acts.point((3, 3), true);
        acts.point((4, 4), true);
        acts.key("KeyA".into(), true);
        acts.key("KeyA".into(), true);
        acts.point((5, 5), true);
        acts.end();
        let done = block_on(async {
            let mut done = Vec::new();
            while let Some(act) = acts.next().await {
                done.push(act);
            }
            done
        });
        let key = |down| Act::Key {
            code: "KeyA".into(),
            down,
        };
        let finger = |at, down| Act::Finger { at, down };
        assert_eq!(
            done,
            [
                finger((2, 2), true),
                Act::Move { at: (4, 4) },
                key(true),
                Act::Move { at: (5, 5) },
                finger((5, 5), false),
                key(false),
            ]
        );
    }
}
