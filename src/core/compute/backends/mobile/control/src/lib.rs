//! What the borrower of an iOS simulator does with it: apps, pictures, touches, keys and
//! the elements on its screen. Everything goes through the lease's own companion, which
//! its supervisor ends with the lease. The caller checks the lease before every use.
//!
//! The driver of `canaveral-mobile` knows nothing of a borrower's requests. This crate
//! belongs to Access, like the agent inside a virtual machine that answers the same ones.
#![cfg(unix)]

use crate::companion::{wire as w, Companion, Fault};
use canaveral_capability::{
    AccessibilityAct, AccessibilityNode, AccessibilityQuery, AccessibilityTree, Advertisement,
    AppId, AppInstall, AppList, Empty, Error, GesturePoint, Gestures, Keys, Limits, Operation,
    Page, Pointer, Reply, Request, Result, Text, TransferPosition, Upload, Verifier, VERSION,
};
use canaveral_mobile::{SimulatorTarget, SimulatorTools};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use uuid::Uuid;

mod companion;
mod device;
mod diagnose;
mod record;

pub use record::recordings_ended;

/// The largest app a borrower can bring, as one file.
const APP_BYTES: u64 = 2 << 30;
const UPLOADS: usize = 2;
const PAYLOAD_BYTES: usize = 1 << 20;
const MAX_KEYS: usize = 32;
const MAX_POINTS: usize = 256;
/// The longest gesture. A call has to answer within half a minute.
const GESTURE_MS: u32 = 10_000;
/// How long a tap holds the screen.
const TAP: f64 = 0.05;
const DOWN: i32 = 0;
const UP: i32 = 1;

/// What a simulator can do for its borrower.
const OPERATIONS: &[Operation] = &[
    Operation::DisplayOpen,
    Operation::DisplayFrames,
    Operation::DisplayClose,
    Operation::DisplayRecord,
    Operation::InputPointer,
    Operation::InputKeys,
    Operation::InputText,
    Operation::InputGestures,
    Operation::AccessibilityTree,
    Operation::AccessibilityQuery,
    Operation::AccessibilityAct,
    Operation::FilesUpload,
    Operation::AppsInstall,
    Operation::AppsLaunch,
    Operation::AppsTerminate,
    Operation::AppsList,
    Operation::AppsRemove,
    Operation::AppsOpen,
    Operation::AppsNotify,
    Operation::AppsLog,
    Operation::AppsCrashes,
    Operation::AppsCrash,
    Operation::DeviceControls,
    Operation::DevicePress,
    Operation::DeviceSet,
];

/// A PNG of the whole screen.
#[derive(Debug)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

/// What a channel still holds down on the simulator.
#[derive(Default)]
struct Held {
    touch: Option<w::Point>,
    keys: BTreeSet<u64>,
    buttons: BTreeSet<i32>,
}

impl Held {
    fn let_go(&self) -> Vec<w::Event> {
        let touch = self.touch.map(|point| touch(point, UP));
        let keys = self.keys.iter().map(|&usage| key(usage, UP));
        let buttons = self.buttons.iter().map(|&number| button(number, UP));
        touch.into_iter().chain(keys).chain(buttons).collect()
    }
}

/// A longer name of an element or line of a log is cut, so that an answer stays small.
const TEXT_BYTES: usize = 4096;

fn cut(mut text: String) -> String {
    if text.len() > TEXT_BYTES {
        let end = (0..=TEXT_BYTES)
            .rev()
            .find(|&end| text.is_char_boundary(end));
        text.truncate(end.unwrap_or_default());
    }
    text
}

/// An upload by its channel and its number there.
type Transfer = (Uuid, u64);

struct Incoming {
    name: PathBuf,
    part: PathBuf,
    replace: bool,
    file: File,
    check: Verifier,
}

pub struct SimulatorControl {
    companion: Companion,
    udid: String,
    tools: SimulatorTools,
    uploads: PathBuf,
    recordings: PathBuf,
    film: tokio::sync::Mutex<Option<record::Film>>,
    incoming: Arc<Mutex<BTreeMap<Transfer, Incoming>>>,
    held: Mutex<BTreeMap<Uuid, Held>>,
    /// The screen's size in pixels and the pixels for each point.
    screen: Mutex<Option<(w::Size, f64)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl From<Fault> for Error {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Lost => Self::Io,
            Fault::Unsupported => Self::CapabilityUnsupported,
            Fault::Refused => Self::Io,
        }
    }
}

impl SimulatorControl {
    /// The simulator that `IosDriver::target` names, with the tools that `IosDriver::tools`
    /// gives for it. Ask `IosDriver::lent` before every use.
    pub fn new(target: SimulatorTarget, tools: SimulatorTools) -> Self {
        Self {
            // In the lease's own directory, which goes with the lease.
            uploads: target.companion.with_file_name("uploads"),
            recordings: target.companion.with_file_name("recordings"),
            udid: target.udid,
            tools,
            film: tokio::sync::Mutex::default(),
            companion: Companion {
                socket: target.companion,
            },
            incoming: Arc::default(),
            held: Mutex::default(),
            screen: Mutex::default(),
        }
    }

    pub fn advertisement() -> Advertisement {
        Advertisement {
            managed_staging: false,
            version: VERSION,
            operations: OPERATIONS.to_vec(),
            limits: Limits {
                file_bytes: APP_BYTES,
                transfer_bytes: APP_BYTES,
                concurrent_transfers: UPLOADS as u32,
                ..Limits::default()
            },
        }
    }

    /// Answers one request. Coordinates count the pixels of the largest picture of the
    /// screen that fits into `view`.
    pub async fn call(&self, channel: Uuid, request: &Request, view: (u32, u32)) -> Reply {
        use Operation::*;
        match request.operation {
            InputPointer => reply(self.pointer(channel, request, view).await),
            InputKeys => reply(self.keys(channel, request).await),
            InputText => reply(self.text(channel, request).await),
            InputGestures => reply(self.gestures(channel, request, view).await),
            AccessibilityTree => reply(self.tree(request).await),
            AccessibilityQuery => reply(self.query(request).await),
            AccessibilityAct => reply(self.act(request).await),
            FilesUpload => reply(self.upload(channel, request).await),
            AppsInstall => reply(self.install(request).await),
            AppsLaunch => reply(self.launch(request).await),
            AppsTerminate => reply(self.terminate(request).await),
            AppsList => reply(self.list(request).await),
            AppsRemove => reply(self.uninstall(request).await),
            AppsOpen => reply(self.open(request).await),
            AppsNotify => reply(self.notify(request).await),
            AppsLog => reply(self.log(request).await),
            AppsCrashes => reply(self.crashes(request).await),
            AppsCrash => reply(self.crash(request).await),
            DeviceControls => reply(Ok(self.controls())),
            DevicePress => reply(self.press(channel, request).await),
            DeviceSet => reply(self.set(request).await),
            DisplayRecord => reply(self.record(request).await),
            _ => Reply::Error(Error::CapabilityUnsupported),
        }
    }

    pub async fn picture(&self, width: u32, height: u32) -> Result<Picture> {
        let screenshot = w::Screenshot {
            format: 0,
            fit: Some(w::Size { width, height }),
        };
        let picture: w::Picture = self.companion.ask("screenshot", &screenshot).await?;
        let (Some(size), Some(source)) = (picture.size, picture.source) else {
            return Err(Error::Io);
        };
        if picture.format != "png" || picture.scale <= 0.0 {
            return Err(Error::Io);
        }
        *lock(&self.screen) = Some((source, picture.scale));
        Ok(Picture {
            width: size.width,
            height: size.height,
            png: picture.data,
        })
    }

    /// Lets go of everything a channel holds down, and of its unfinished uploads.
    pub async fn release(&self, channel: Uuid) {
        lock(&self.incoming).retain(|(owner, _), upload| {
            let kept = *owner != channel;
            if !kept {
                let _ = std::fs::remove_file(&upload.part);
            }
            kept
        });
        let Some(held) = lock(&self.held).remove(&channel) else {
            return;
        };
        let events = held.let_go();
        if !events.is_empty() {
            let _ = self.send(events).await;
        }
    }

    /// Lets go of everything, for when no channel can ask for it any more.
    pub async fn release_all(&self) {
        let mut channels: BTreeSet<_> = lock(&self.held).keys().copied().collect();
        channels.extend(lock(&self.incoming).keys().map(|(owner, _)| *owner));
        for channel in channels {
            self.release(channel).await;
        }
    }

    async fn send(&self, events: Vec<w::Event>) -> Result<()> {
        self.companion
            .call::<w::Empty>("hid", async move |sender| {
                for event in &events {
                    sender.send(event).await?;
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Sends events that press these keys and buttons and let go of them. What breaks off in
    /// between counts as held, so that the end of the channel lets go of it.
    async fn press_briefly(
        &self,
        channel: Uuid,
        pressed: Held,
        events: Vec<w::Event>,
    ) -> Result<()> {
        {
            let mut held = lock(&self.held);
            let held = held.entry(channel).or_default();
            held.keys.extend(&pressed.keys);
            held.buttons.extend(&pressed.buttons);
        }
        let sent = self.send(events).await;
        if sent.is_err() {
            let _ = self.send(pressed.let_go()).await;
        }
        if let Some(held) = lock(&self.held).get_mut(&channel) {
            held.keys.retain(|usage| !pressed.keys.contains(usage));
            held.buttons
                .retain(|number| !pressed.buttons.contains(number));
        }
        sent
    }

    /// A place in the view, in the points that touches count.
    async fn point(&self, x: i32, y: i32, view: (u32, u32)) -> Result<w::Point> {
        let known = *lock(&self.screen);
        let (screen, scale) = match known {
            Some(known) => known,
            None => {
                self.picture(view.0, view.1).await?;
                lock(&self.screen).ok_or(Error::Io)?
            }
        };
        place(x, y, view, screen, scale).ok_or(Error::InvalidRequest)
    }

    /// A pointer with its first button down is a finger on the screen.
    async fn pointer(&self, channel: Uuid, request: &Request, view: (u32, u32)) -> Result<Empty> {
        let args: Pointer = request.args()?;
        if args.buttons > 1 {
            return Err(Error::CapabilityUnsupported);
        }
        let point = self.point(args.x, args.y, view).await?;
        let before = lock(&self.held).entry(channel).or_default().touch;
        let direction = match (before, args.buttons) {
            // Nothing hovers over a touch screen.
            (None, 0) => return Ok(Empty {}),
            (_, 1) => DOWN,
            _ => UP,
        };
        lock(&self.held).entry(channel).or_default().touch = (direction == DOWN).then_some(point);
        self.send(vec![touch(point, direction)]).await?;
        Ok(Empty {})
    }

    async fn keys(&self, channel: Uuid, request: &Request) -> Result<Empty> {
        let args: Keys = request.args()?;
        if args.codes.len() > MAX_KEYS {
            return Err(Error::LimitExceeded);
        }
        let usages: Vec<_> = args
            .codes
            .iter()
            .map(|code| usage(code).ok_or(Error::InvalidRequest))
            .collect::<Result<_>>()?;
        {
            let mut held = lock(&self.held);
            let keys = &mut held.entry(channel).or_default().keys;
            for &usage in &usages {
                if args.pressed {
                    keys.insert(usage);
                } else {
                    keys.remove(&usage);
                }
            }
        }
        let direction = if args.pressed { DOWN } else { UP };
        let events = usages.iter().map(|&usage| key(usage, direction));
        self.send(events.collect()).await?;
        Ok(Empty {})
    }

    async fn text(&self, channel: Uuid, request: &Request) -> Result<Empty> {
        let args: Text = request.args()?;
        if lock(&self.held)
            .get(&channel)
            .is_some_and(|held| !held.keys.is_empty())
        {
            return Err(Error::Conflict);
        }
        let mut events = Vec::with_capacity(args.text.len() * 2);
        let mut pressed = Held::default();
        for letter in args.text.chars() {
            let (usage, shifted) = typed(letter).ok_or(Error::InvalidRequest)?;
            pressed.keys.insert(usage);
            pressed.keys.extend(shifted.then_some(SHIFT));
            let shift = |direction| shifted.then(|| key(SHIFT, direction));
            events.extend(shift(DOWN));
            events.extend([key(usage, DOWN), key(usage, UP)]);
            events.extend(shift(UP));
        }
        self.press_briefly(channel, pressed, events).await?;
        Ok(Empty {})
    }

    async fn gestures(&self, channel: Uuid, request: &Request, view: (u32, u32)) -> Result<Empty> {
        let args: Gestures = request.args()?;
        let points = args.points;
        let (Some(first), Some(last)) = (points.first(), points.last()) else {
            return Err(Error::InvalidRequest);
        };
        // The companion moves one finger.
        if points.iter().any(|point| point.touch != first.touch) {
            return Err(Error::CapabilityUnsupported);
        }
        if points.len() > MAX_POINTS || last.time_ms - first.time_ms.min(last.time_ms) > GESTURE_MS
        {
            return Err(Error::LimitExceeded);
        }
        if points
            .windows(2)
            .any(|pair| pair[1].time_ms < pair[0].time_ms)
        {
            return Err(Error::InvalidRequest);
        }
        if lock(&self.held)
            .get(&channel)
            .is_some_and(|held| held.touch.is_some())
        {
            return Err(Error::Conflict);
        }
        let mut places = Vec::with_capacity(points.len());
        for GesturePoint { x, y, time_ms, .. } in &points {
            places.push((self.point(*x, *y, view).await?, *time_ms));
        }
        self.send(stroke(&places)).await?;
        Ok(Empty {})
    }

    async fn elements(&self) -> Result<Vec<Element>> {
        let screen: w::Screen = self
            .companion
            .ask("accessibility_info", &w::ReadScreen { format: 1 })
            .await?;
        let roots: Vec<Raw> = serde_json::from_str(&screen.json).map_err(|_| Error::Io)?;
        let mut elements = Vec::new();
        for root in &roots {
            flatten(root, None, &mut elements);
        }
        Ok(elements)
    }

    async fn tree(&self, request: &Request) -> Result<Page<AccessibilityNode>> {
        let args: AccessibilityTree = request.args()?;
        let nodes = self.elements().await?.into_iter().map(|found| found.node);
        page(nodes.collect(), args.cursor.as_deref(), args.limit)
    }

    /// The elements whose name or role holds the text, whatever its case.
    async fn query(&self, request: &Request) -> Result<Page<AccessibilityNode>> {
        let args: AccessibilityQuery = request.args()?;
        let wanted = args.selector.to_lowercase();
        let matches = |node: &AccessibilityNode| {
            node.name.to_lowercase().contains(&wanted) || node.role.to_lowercase() == wanted
        };
        let nodes = self.elements().await?.into_iter().map(|found| found.node);
        page(
            nodes.filter(matches).collect(),
            args.cursor.as_deref(),
            args.limit,
        )
    }

    /// Presses the middle of an element that is still where it was when it was read.
    async fn act(&self, request: &Request) -> Result<Empty> {
        let args: AccessibilityAct = request.args()?;
        if args.action != "press" {
            return Err(Error::CapabilityUnsupported);
        }
        let elements = self.elements().await?;
        let found = elements
            .iter()
            .find(|found| found.node.id == args.node)
            .ok_or(Error::NotFound)?;
        let point = found.middle.ok_or(Error::CapabilityUnsupported)?;
        self.send(vec![touch(point, DOWN), delay(TAP), touch(point, UP)])
            .await?;
        Ok(Empty {})
    }

    async fn upload(&self, channel: Uuid, request: &Request) -> Result<serde_json::Value> {
        let args: Upload = request.args()?;
        let transfer = request.mutation;
        let (uploads, incoming) = (self.uploads.clone(), Arc::clone(&self.incoming));
        tokio::task::spawn_blocking(move || {
            receive(&uploads, &mut lock(&incoming), channel, transfer, args)
        })
        .await
        .map_err(|_| Error::Io)?
    }

    /// Installs an uploaded `.ipa`, or a `.app` in a zip or a tar.gz. The upload is gone
    /// whatever comes of it, and a newer one of its name stays.
    async fn install(&self, request: &Request) -> Result<AppId> {
        let args: AppInstall = request.args()?;
        let path = self.uploads.join(file_name(&args.path)?);
        let file = {
            // No other upload takes this name in between.
            let _incoming = lock(&self.incoming);
            let file = File::open(&path).map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => Error::NotFound,
                _ => Error::Io,
            })?;
            std::fs::remove_file(&path).map_err(|_| Error::Io)?;
            file
        };
        let (blocks, mut read) = tokio::sync::mpsc::channel(2);
        tokio::task::spawn_blocking(move || {
            let mut file = file;
            loop {
                let mut block = Vec::new();
                let count = Read::by_ref(&mut file)
                    .take(PAYLOAD_BYTES as u64)
                    .read_to_end(&mut block);
                let done = !matches!(count, Ok(count) if count > 0);
                if done || blocks.blocking_send(block).is_err() {
                    return;
                }
            }
        });
        let answers: std::result::Result<Vec<w::Installed>, _> = self
            .companion
            .call("install", async move |sender| {
                let frame = |value| w::Install { value: Some(value) };
                sender
                    .send(&frame(w::install::Value::Destination(0)))
                    .await?;
                while let Some(data) = read.recv().await {
                    let payload = w::Payload { data };
                    sender
                        .send(&frame(w::install::Value::Payload(payload)))
                        .await?;
                }
                Ok(())
            })
            .await;
        let answers = match answers {
            Ok(answers) => answers,
            // Not an app, or not one for a simulator.
            Err(Fault::Refused) => return Err(Error::InvalidRequest),
            Err(fault) => return Err(fault.into()),
        };
        let mut apps = answers.into_iter().map(|answer| answer.name);
        let app = apps.rfind(|name| !name.is_empty());
        Ok(AppId {
            app: app.ok_or(Error::Io)?,
        })
    }

    async fn apps(&self) -> Result<Vec<w::App>> {
        let list = w::ListApps {
            suppress_process_state: true,
        };
        let apps: w::Apps = self.companion.ask("list_apps", &list).await?;
        Ok(apps.apps)
    }

    async fn installed(&self, bundle: &str) -> Result<w::App> {
        let mut apps = self.apps().await?.into_iter();
        apps.find(|app| app.bundle_id == bundle)
            .ok_or(Error::NotFound)
    }

    async fn known(&self, request: &Request) -> Result<String> {
        let args: AppId = request.args()?;
        Ok(self.installed(&args.app).await?.bundle_id)
    }

    async fn uninstall(&self, request: &Request) -> Result<Empty> {
        let args: AppId = request.args()?;
        let app = self.installed(&args.app).await?;
        // iOS keeps its own apps.
        if app.install_type.eq_ignore_ascii_case("system") {
            return Err(Error::PermissionDenied);
        }
        let bundle = w::Bundle { id: app.bundle_id };
        self.told("uninstall", &bundle).await
    }

    async fn launch(&self, request: &Request) -> Result<Empty> {
        let launch = w::Launch {
            start: Some(w::LaunchStart {
                bundle_id: self.known(request).await?,
                foreground_if_running: true,
            }),
        };
        self.companion
            .call::<w::Empty>("launch", async move |sender| sender.send(&launch).await)
            .await?;
        Ok(Empty {})
    }

    async fn terminate(&self, request: &Request) -> Result<Empty> {
        let bundle = w::Bundle {
            id: self.known(request).await?,
        };
        match self.companion.ask::<w::Empty>("terminate", &bundle).await {
            // It was not running.
            Ok(_) | Err(Fault::Refused) => Ok(Empty {}),
            Err(fault) => Err(fault.into()),
        }
    }

    async fn list(&self, request: &Request) -> Result<Page<AppId>> {
        let args: AppList = request.args()?;
        let mut apps: Vec<_> = self
            .apps()
            .await?
            .into_iter()
            .map(|app| AppId { app: app.bundle_id })
            .collect();
        apps.sort_by(|a, b| a.app.cmp(&b.app));
        page(apps, args.cursor.as_deref(), args.limit)
    }
}

fn reply(result: Result<impl serde::Serialize>) -> Reply {
    Reply::from_result(result)
}

fn press(kind: w::action::Kind, direction: i32) -> w::Event {
    w::Event {
        kind: Some(w::event::Kind::Press(w::Press {
            action: Some(w::Action { kind: Some(kind) }),
            direction,
        })),
    }
}

fn touch(point: w::Point, direction: i32) -> w::Event {
    press(
        w::action::Kind::Touch(w::Touch { point: Some(point) }),
        direction,
    )
}

fn key(usage: u64, direction: i32) -> w::Event {
    press(w::action::Kind::Key(w::Key { usage }), direction)
}

fn button(button: i32, direction: i32) -> w::Event {
    press(w::action::Kind::Button(w::Button { button }), direction)
}

fn delay(seconds: f64) -> w::Event {
    w::Event {
        kind: Some(w::event::Kind::Delay(w::Delay { seconds })),
    }
}

/// One finger along these places, each at its time.
fn stroke(places: &[(w::Point, u32)]) -> Vec<w::Event> {
    let mut events = Vec::with_capacity(places.len() * 2 + 2);
    let mut before = None;
    for &(point, at) in places {
        if let Some(before) = before {
            events.push(delay(f64::from(at - before) / 1000.0));
        }
        events.push(touch(point, DOWN));
        before = Some(at);
    }
    if let [(point, _)] = *places {
        events.extend([delay(TAP), touch(point, UP)]);
    } else if let Some(&(point, _)) = places.last() {
        events.push(touch(point, UP));
    }
    events
}

/// The point under a pixel of the largest picture of the screen that fits the view.
fn place(x: i32, y: i32, view: (u32, u32), screen: w::Size, scale: f64) -> Option<w::Point> {
    let (width, height) = (f64::from(screen.width), f64::from(screen.height));
    let shrink = (f64::from(view.0) / width)
        .min(f64::from(view.1) / height)
        .min(1.0);
    let (x, y) = (f64::from(x), f64::from(y));
    // A side of the picture is rounded to whole pixels.
    let inside =
        x >= 0.0 && y >= 0.0 && x <= (width * shrink).ceil() && y <= (height * shrink).ceil();
    let point = |pixel: f64, side: f64| ((pixel + 0.5) / shrink).min(side) / scale;
    inside.then(|| w::Point {
        x: point(x, width),
        y: point(y, height),
    })
}

fn page<T: serde::Serialize>(entries: Vec<T>, cursor: Option<&str>, limit: u32) -> Result<Page<T>> {
    let limits = Limits::default();
    let start: usize = match cursor {
        Some(cursor) => cursor.parse().map_err(|_| Error::CursorExpired)?,
        None => 0,
    };
    let (total, mut bytes, mut taken) = (entries.len(), 0, Vec::new());
    let most = limit.clamp(1, limits.list_entries) as usize;
    for entry in entries.into_iter().skip(start).take(most) {
        bytes += serde_json::to_vec(&entry).map_err(|_| Error::Io)?.len() + 1;
        if bytes > limits.list_bytes as usize && !taken.is_empty() {
            break;
        }
        taken.push(entry);
    }
    let end = start + taken.len();
    Ok(Page {
        entries: taken,
        skipped: 0,
        cursor: (end < total).then(|| end.to_string()),
    })
}

/// An element as the companion describes it.
#[derive(Deserialize)]
struct Raw {
    #[serde(rename = "AXLabel")]
    label: Option<String>,
    #[serde(rename = "AXValue")]
    value: Option<serde_json::Value>,
    title: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    frame: Option<Frame>,
    #[serde(default)]
    children: Vec<Raw>,
}

#[derive(Clone, Copy, Deserialize)]
struct Frame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

struct Element {
    node: AccessibilityNode,
    middle: Option<w::Point>,
}

/// Names an element by what and where it is, so that a name never means another one after
/// the screen has changed.
fn flatten(raw: &Raw, parent: Option<&str>, found: &mut Vec<Element>) {
    let text = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let label = text(&raw.label).or_else(|| text(&raw.title));
    let value = raw.value.as_ref().and_then(|value| match value {
        serde_json::Value::String(text) => Some(text.clone()).filter(|text| !text.is_empty()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    });
    let name = match (label, value) {
        (Some(label), Some(value)) if label != value => format!("{label}: {value}"),
        (label, value) => label.or(value).unwrap_or_default(),
    };
    let role = raw.kind.clone().unwrap_or_default();
    let mut digest = Sha256::new();
    let place = raw
        .frame
        .map(|frame| [frame.x, frame.y, frame.width, frame.height].map(f64::to_bits));
    digest.update(format!("{parent:?}\n{role:?}\n{name:?}\n{place:?}"));
    let hash = digest.finalize();
    let mut id = String::with_capacity(16);
    for byte in &hash[..8] {
        id.push_str(&format!("{byte:02x}"));
    }
    // Two of a kind on one spot are one to a finger, but every node has its own name.
    if found.iter().any(|other| other.node.id == id) {
        id = format!("{id}-{}", found.len());
    }
    let middle = raw
        .frame
        .filter(|frame| frame.width > 0.0 && frame.height > 0.0)
        .map(|frame| w::Point {
            x: frame.x + frame.width / 2.0,
            y: frame.y + frame.height / 2.0,
        });
    found.push(Element {
        node: AccessibilityNode {
            id: id.clone(),
            parent: parent.map(str::to_owned),
            role,
            name: cut(name),
        },
        middle,
    });
    for child in &raw.children {
        flatten(child, Some(&id), found);
    }
}

/// An uploaded file has a name and no directory.
fn file_name(path: &str) -> Result<PathBuf> {
    let name = path.strip_prefix('/').unwrap_or(path);
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._- ".contains(&byte);
    if name.is_empty() || name.len() > 128 || name.starts_with('.') || !name.bytes().all(plain) {
        return Err(Error::InvalidPath);
    }
    Ok(name.into())
}

fn receive(
    uploads: &Path,
    incoming: &mut BTreeMap<Transfer, Incoming>,
    channel: Uuid,
    transfer: Option<u64>,
    step: Upload,
) -> Result<serde_json::Value> {
    let position = |transfer, offset| {
        serde_json::to_value(TransferPosition { transfer, offset }).map_err(|_| Error::Io)
    };
    let io = |_: std::io::Error| Error::Io;
    match step {
        Upload::Begin(args) => {
            let transfer = transfer.ok_or(Error::InvalidRequest)?;
            let name = file_name(&args.path)?;
            // One that was cut off and starts again takes the place of the first.
            incoming.retain(|(owner, _), upload| {
                let again = *owner == channel && upload.name == name;
                if again {
                    let _ = std::fs::remove_file(&upload.part);
                }
                !again
            });
            if incoming.len() >= UPLOADS || incoming.contains_key(&(channel, transfer)) {
                return Err(Error::LimitExceeded);
            }
            let check = Verifier::new(args.manifest, APP_BYTES)?;
            if !args.replace && uploads.join(&name).exists() {
                return Err(Error::Conflict);
            }
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(uploads)
                .map_err(io)?;
            let part = uploads.join(format!(".{channel}-{transfer}.part"));
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&part)
                .map_err(io)?;
            let replace = args.replace;
            incoming.insert(
                (channel, transfer),
                Incoming {
                    name,
                    part,
                    replace,
                    file,
                    check,
                },
            );
            position(transfer, 0)
        }
        Upload::Chunk(args) => {
            let owned = (channel, args.transfer);
            let upload = incoming.get_mut(&owned).ok_or(Error::NotFound)?;
            upload.check.check(args.offset, &args.data)?;
            upload.file.seek(SeekFrom::Start(args.offset)).map_err(io)?;
            upload.file.write_all(args.data.as_slice()).map_err(io)?;
            upload.check.chunk(args.offset, &args.data)?;
            position(args.transfer, upload.check.offset())
        }
        Upload::Status(args) => {
            let owned = (channel, args.transfer);
            let upload = incoming.get(&owned).ok_or(Error::NotFound)?;
            position(args.transfer, upload.check.offset())
        }
        Upload::Finish(args) => {
            let owned = (channel, args.transfer);
            let upload = incoming.remove(&owned).ok_or(Error::NotFound)?;
            let path = uploads.join(&upload.name);
            let whole = match upload.check.finish() {
                Ok(()) if !upload.replace && path.exists() => Err(Error::Conflict),
                whole => whole,
            };
            if let Err(error) = whole {
                let _ = std::fs::remove_file(&upload.part);
                return Err(error);
            }
            std::fs::rename(&upload.part, path).map_err(io)?;
            position(args.transfer, upload.check.offset())
        }
        Upload::Abort(args) => {
            let owned = (channel, args.transfer);
            let upload = incoming.remove(&owned).ok_or(Error::NotFound)?;
            std::fs::remove_file(&upload.part).map_err(io)?;
            serde_json::to_value(Empty {}).map_err(|_| Error::Io)
        }
        Upload::Unknown => Err(Error::CapabilityUnsupported),
    }
}

const SHIFT: u64 = 225;
/// The keys of a US keyboard in the order of their USB usages, from 30. The second row is
/// what they type with shift.
const PLAIN: &str = "1234567890\n\u{1b}\u{8}\t -=[]\\#;'`,./";
const SHIFTED: &str = "!@#$%^&*()\n\u{1b}\u{8}\t _+{}|~:\"~<>?";

/// The key that types this character, and whether it needs shift.
fn typed(letter: char) -> Option<(u64, bool)> {
    if letter.is_ascii_alphabetic() {
        let place = letter.to_ascii_lowercase() as u64 - u64::from(b'a');
        return Some((4 + place, letter.is_ascii_uppercase()));
    }
    // Backspace and escape are keys, not text, and `#` and `~` have their own places.
    let row = |row: &str, shifted: bool| {
        let place = row.chars().position(|other| other == letter)? as u64 + 30;
        (!matches!(place, 41 | 42 | 50)).then_some((place, shifted))
    };
    match letter {
        '#' => Some((32, true)),
        '~' => Some((53, true)),
        _ => row(PLAIN, false).or_else(|| row(SHIFTED, true)),
    }
}

/// The USB usage of a key by its name in the W3C's list of key codes.
fn usage(code: &str) -> Option<u64> {
    const NAMED: &[(&str, u64)] = &[
        ("Enter", 40),
        ("Escape", 41),
        ("Backspace", 42),
        ("Tab", 43),
        ("Space", 44),
        ("Minus", 45),
        ("Equal", 46),
        ("BracketLeft", 47),
        ("BracketRight", 48),
        ("Backslash", 49),
        ("Semicolon", 51),
        ("Quote", 52),
        ("Backquote", 53),
        ("Comma", 54),
        ("Period", 55),
        ("Slash", 56),
        ("CapsLock", 57),
        ("Insert", 73),
        ("Home", 74),
        ("PageUp", 75),
        ("Delete", 76),
        ("End", 77),
        ("PageDown", 78),
        ("ArrowRight", 79),
        ("ArrowLeft", 80),
        ("ArrowDown", 81),
        ("ArrowUp", 82),
        ("ControlLeft", 224),
        ("ShiftLeft", SHIFT),
        ("AltLeft", 226),
        ("MetaLeft", 227),
        ("ControlRight", 228),
        ("ShiftRight", 229),
        ("AltRight", 230),
        ("MetaRight", 231),
    ];
    match code.as_bytes() {
        [b'K', b'e', b'y', letter @ b'A'..=b'Z'] => Some(4 + u64::from(letter - b'A')),
        [b'D', b'i', b'g', b'i', b't', b'0'] => Some(39),
        [b'D', b'i', b'g', b'i', b't', digit @ b'1'..=b'9'] => Some(30 + u64::from(digit - b'1')),
        [b'F', number @ ..] => {
            let number: u64 = std::str::from_utf8(number).ok()?.parse().ok()?;
            (1..=12).contains(&number).then_some(57 + number)
        }
        _ => NAMED
            .iter()
            .find_map(|&(name, usage)| (name == code).then_some(usage)),
    }
}

#[cfg(test)]
mod tests;
