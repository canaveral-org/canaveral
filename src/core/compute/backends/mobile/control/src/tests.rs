//! The borrower's requests against a stand-in for the companion that speaks its protocol.

use super::*;
use hyper::body::{Bytes, Frame};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use prost::Message;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::net::UnixListener;

/// A portrait screen of 390 by 844 points, shown in a view of 1280 by 1024.
const SCREEN: w::Size = w::Size {
    width: 1170,
    height: 2532,
};
const VIEW: (u32, u32) = (1280, 1024);
const CHANNEL: Uuid = Uuid::from_u128(7);

enum Answer {
    Messages(Vec<Vec<u8>>),
    Status(u32),
    /// It ends in the middle of its answer.
    Broken,
}

/// The parts of an answer.
struct Parts(VecDeque<Frame<Bytes>>);

impl hyper::body::Body for Parts {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(self.0.pop_front().map(Ok))
    }
}

type Calls = Arc<Mutex<Vec<(String, Vec<Vec<u8>>)>>>;
type Answers = Arc<Mutex<BTreeMap<&'static str, Answer>>>;

struct Fake {
    control: SimulatorControl,
    calls: Calls,
    answers: Answers,
    folder: tempfile::TempDir,
}

fn messages(mut bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut found = Vec::new();
    while let Some((head, rest)) = bytes.split_first_chunk::<5>() {
        let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        found.push(rest[..length].to_vec());
        bytes = &rest[length..];
    }
    found
}

fn parts(answer: Option<&Answer>) -> VecDeque<Frame<Bytes>> {
    let end = |status: u32| {
        let mut trailers = hyper::HeaderMap::new();
        trailers.insert("grpc-status", status.into());
        Frame::trailers(trailers)
    };
    let framed = |message: &Vec<u8>| {
        let mut bytes = vec![0];
        bytes.extend((message.len() as u32).to_be_bytes());
        bytes.extend(message);
        Frame::data(Bytes::from(bytes))
    };
    match answer {
        Some(Answer::Messages(messages)) => messages.iter().map(framed).chain([end(0)]).collect(),
        Some(Answer::Status(status)) => [end(*status)].into(),
        Some(Answer::Broken) => [Frame::data(Bytes::from_static(&[0, 0, 0, 0, 9, 1]))].into(),
        // An empty message, which most answers are.
        None => [framed(&Vec::new()), end(0)].into(),
    }
}

impl Fake {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("idb.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let (calls, answers) = (Calls::default(), Answers::default());
        let (seen, scripted) = (Arc::clone(&calls), Arc::clone(&answers));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (seen, scripted) = (Arc::clone(&seen), Arc::clone(&scripted));
                let serve = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                    let (seen, scripted) = (Arc::clone(&seen), Arc::clone(&scripted));
                    async move {
                        let path = request.uri().path().to_owned();
                        let method = path.strip_prefix("/idb.CompanionService/").unwrap();
                        let body = http_body_util::BodyExt::collect(request.into_body()).await?;
                        let sent = messages(&body.to_bytes());
                        lock(&seen).push((method.to_owned(), sent));
                        let parts = Parts(parts(lock(&scripted).get(method)));
                        Ok::<_, hyper::Error>(hyper::Response::new(parts))
                    }
                });
                tokio::spawn(
                    hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), serve),
                );
            }
        });
        let control = SimulatorControl::new(SimulatorTarget {
            udid: "synthetic".into(),
            device_set: folder.path().into(),
            companion: socket,
        });
        let fake = Self {
            control,
            calls,
            answers,
            folder,
        };
        fake.answer("screenshot", &[picture()]);
        fake
    }

    fn answer(&self, method: &'static str, answers: &[impl Message]) {
        let answers = answers.iter().map(Message::encode_to_vec).collect();
        lock(&self.answers).insert(method, Answer::Messages(answers));
    }

    fn show(&self, elements: &Value) {
        let json = elements.to_string();
        self.answer("accessibility_info", &[w::Screen { json }]);
    }

    async fn call(&self, operation: Operation, number: u64, arguments: Value) -> Result<Value> {
        let request = Request::new(operation, None, arguments).unwrap();
        let mutation = request.requires_mutation().unwrap().then_some(number);
        let request = Request {
            mutation,
            ..request
        };
        self.control.call(CHANNEL, &request, VIEW).await.decode()
    }

    /// What was sent to a method since the last look, a list for each call.
    fn sent<M: Message + Default>(&self, method: &str) -> Vec<Vec<M>> {
        let mut calls = lock(&self.calls);
        let (found, rest) = calls.drain(..).partition(|(name, _)| name == method);
        *calls = rest;
        let found: Vec<(String, Vec<Vec<u8>>)> = found;
        found
            .iter()
            .map(|(_, sent)| sent.iter().map(|bytes| M::decode(&**bytes).unwrap()))
            .map(Iterator::collect)
            .collect()
    }

    fn events(&self) -> Vec<String> {
        let calls = self.sent::<w::Event>("hid");
        calls.iter().flatten().map(told).collect()
    }
}

fn picture() -> w::Picture {
    w::Picture {
        data: b"png".to_vec(),
        format: "png".into(),
        size: Some(w::Size {
            width: 473,
            height: 1024,
        }),
        source: Some(SCREEN),
        scale: 3.0,
    }
}

fn told(event: &w::Event) -> String {
    match event.kind.as_ref().unwrap() {
        w::event::Kind::Delay(delay) => format!("wait {}", delay.seconds),
        w::event::Kind::Press(press) => {
            let direction = ["down", "up"][press.direction as usize];
            match press.action.as_ref().unwrap().kind.as_ref().unwrap() {
                w::action::Kind::Key(key) => format!("key {} {direction}", key.usage),
                w::action::Kind::Touch(touch) => {
                    let point = touch.point.unwrap();
                    format!("touch {:.0},{:.0} {direction}", point.x, point.y)
                }
            }
        }
    }
}

#[tokio::test]
async fn touches_land_where_the_picture_shows_them() {
    let fake = Fake::new();
    let shown = fake.control.picture(VIEW.0, VIEW.1).await.unwrap();
    assert_eq!((shown.width, shown.height), (473, 1024));
    assert_eq!(shown.png, b"png");
    let asked = fake.sent::<w::Screenshot>("screenshot");
    assert_eq!(
        asked[0][0].fit,
        Some(w::Size {
            width: 1280,
            height: 1024
        })
    );

    let pointer = async |x: i32, y: i32, buttons: u32| {
        let arguments = json!({"x": x, "y": y, "buttons": buttons});
        fake.call(Operation::InputPointer, 1, arguments).await
    };
    // Nothing hovers over a touch screen.
    pointer(10, 10, 0).await.unwrap();
    assert!(fake.events().is_empty());
    pointer(236, 512, 1).await.unwrap();
    pointer(236, 100, 1).await.unwrap();
    pointer(236, 100, 0).await.unwrap();
    assert_eq!(
        fake.events(),
        ["touch 195,422 down", "touch 195,83 down", "touch 195,83 up"]
    );
    assert_eq!(
        pointer(236, 512, 2).await,
        Err(Error::CapabilityUnsupported)
    );
    // The picture is narrower than the view.
    assert_eq!(pointer(600, 512, 1).await, Err(Error::InvalidRequest));
    assert_eq!(pointer(-1, 512, 1).await, Err(Error::InvalidRequest));
    pointer(473, 1024, 1).await.unwrap();
    // A finger that is still down when its channel ends is lifted.
    fake.control.release(CHANNEL).await;
    assert_eq!(fake.events(), ["touch 390,844 down", "touch 390,844 up"]);
    fake.control.release(CHANNEL).await;
    assert!(fake.events().is_empty());
}

#[tokio::test]
async fn a_gesture_is_one_finger_with_its_own_times() {
    let fake = Fake::new();
    let gesture = async |points: &[(u32, i32, i32, u32)]| {
        let point = |&(touch, x, y, at): &(u32, i32, i32, u32)| json!({"touch": touch, "x": x, "y": y, "time_ms": at});
        let points: Vec<_> = points.iter().map(point).collect();
        let arguments = json!({ "points": points });
        fake.call(Operation::InputGestures, 1, arguments).await
    };
    gesture(&[(0, 236, 512, 0)]).await.unwrap();
    assert_eq!(
        fake.events(),
        ["touch 195,422 down", "wait 0.05", "touch 195,422 up"]
    );
    gesture(&[(3, 236, 512, 100), (3, 236, 100, 400)])
        .await
        .unwrap();
    assert_eq!(
        fake.events(),
        [
            "touch 195,422 down",
            "wait 0.3",
            "touch 195,83 down",
            "touch 195,83 up"
        ]
    );
    for (points, error) in [
        (&[][..], Error::InvalidRequest),
        (&[(0, 1, 1, 5), (0, 1, 1, 4)], Error::InvalidRequest),
        (&[(0, 1, 1, 0), (0, 900, 1, 4)], Error::InvalidRequest),
        (&[(0, 1, 1, 0), (1, 1, 1, 0)], Error::CapabilityUnsupported),
        (&[(0, 1, 1, 0), (0, 1, 1, 10_001)], Error::LimitExceeded),
    ] {
        assert_eq!(gesture(points).await, Err(error), "{points:?}");
    }
    assert!(fake.events().is_empty());
}

#[tokio::test]
async fn text_and_keys_are_those_of_a_us_keyboard() {
    let fake = Fake::new();
    let text = async |text: &str| {
        let arguments = json!({ "text": text });
        fake.call(Operation::InputText, 1, arguments).await
    };
    text("aB1").await.unwrap();
    assert_eq!(
        fake.events(),
        [
            "key 4 down",
            "key 4 up",
            "key 225 down",
            "key 5 down",
            "key 5 up",
            "key 225 up",
            "key 30 down",
            "key 30 up"
        ]
    );
    let typed = |letter| typed(letter).unwrap();
    for (letter, usage, shifted) in [
        ('z', 29, false),
        ('0', 39, false),
        ('\n', 40, false),
        ('\t', 43, false),
        (' ', 44, false),
        ('_', 45, true),
        ('#', 32, true),
        ('@', 31, true),
        ('\\', 49, false),
        (':', 51, true),
        ('\'', 52, false),
        ('`', 53, false),
        ('~', 53, true),
        ('.', 55, false),
        ('?', 56, true),
    ] {
        assert_eq!(typed(letter), (usage, shifted), "{letter:?}");
    }
    for letter in ["é", "a€", "\u{1b}", "\u{8}"] {
        assert_eq!(text(letter).await, Err(Error::InvalidRequest), "{letter:?}");
    }
    assert!(fake.events().is_empty());

    let keys = async |codes: &[&str], pressed: bool| {
        let arguments = json!({"codes": codes, "pressed": pressed});
        fake.call(Operation::InputKeys, 1, arguments).await
    };
    keys(&["MetaLeft", "KeyA"], true).await.unwrap();
    assert_eq!(fake.events(), ["key 227 down", "key 4 down"]);
    // Text would be typed with the command key held.
    assert_eq!(text("a").await, Err(Error::Conflict));
    keys(&["KeyA"], false).await.unwrap();
    assert_eq!(fake.events(), ["key 4 up"]);
    fake.control.release(CHANNEL).await;
    assert_eq!(fake.events(), ["key 227 up"]);
    assert_eq!(
        keys(&["KeyA", "Home button"], true).await,
        Err(Error::InvalidRequest)
    );
    assert_eq!(keys(&["F12", "Digit0"], true).await, Ok(json!({})));
    assert_eq!(fake.events(), ["key 69 down", "key 39 down"]);
}

fn sign_in(y: f64) -> Value {
    json!([{"type": "Application", "AXLabel": "Hello", "AXValue": null,
        "frame": {"x": 0, "y": 0, "width": 390, "height": 844}, "children": [
        {"type": "Button", "AXLabel": "Sign in", "AXValue": "",
            "frame": {"x": 20, "y": y, "width": 350, "height": 44}, "children": []},
        {"type": "TextField", "AXLabel": "Name", "AXValue": "Ada", "title": "ignored",
            "frame": {"x": 20, "y": 10, "width": 350, "height": 44}},
        {"type": "Image", "frame": {"x": 0, "y": 0, "width": 0, "height": 0}}]}])
}

#[tokio::test]
async fn elements_are_found_by_name_and_pressed_where_they_are() {
    let fake = Fake::new();
    fake.show(&sign_in(700.0));
    let tree = async |cursor: Option<&str>, limit: u32| {
        let arguments = json!({"cursor": cursor, "limit": limit});
        fake.call(Operation::AccessibilityTree, 0, arguments).await
    };
    let all = tree(None, 50).await.unwrap();
    let entries = all["entries"].as_array().unwrap();
    let told: Vec<_> = entries
        .iter()
        .map(|entry| (entry["role"].as_str().unwrap(), &entry["name"]))
        .collect();
    assert_eq!(
        json!(told),
        json!([
            ["Application", "Hello"],
            ["Button", "Sign in"],
            ["TextField", "Name: Ada"],
            ["Image", ""]
        ])
    );
    assert_eq!(all["cursor"], Value::Null);
    assert_eq!(entries[1]["parent"], entries[0]["id"]);
    // In pages it is the same list.
    let first = tree(None, 3).await.unwrap();
    let rest = tree(first["cursor"].as_str(), 3).await.unwrap();
    let pages = [&first["entries"], &rest["entries"]].map(|page| page.as_array().unwrap().clone());
    assert_eq!(&pages.concat(), entries);
    assert_eq!(tree(Some("x"), 3).await, Err(Error::CursorExpired));

    let query = json!({"selector": "SIGN", "cursor": null, "limit": 5});
    let found = fake.call(Operation::AccessibilityQuery, 0, query).await;
    let button = found.unwrap()["entries"][0].clone();
    assert_eq!(button, entries[1]);
    let act = async |node: &Value, action: &str| {
        let arguments = json!({"node": node, "action": action});
        fake.call(Operation::AccessibilityAct, 1, arguments).await
    };
    act(&button["id"], "press").await.unwrap();
    assert_eq!(
        fake.events(),
        ["touch 195,722 down", "wait 0.05", "touch 195,722 up"]
    );
    for (node, action) in [(&button["id"], "swipe"), (&entries[3]["id"], "press")] {
        assert_eq!(act(node, action).await, Err(Error::CapabilityUnsupported));
    }
    // It moved, so whatever is there now is not what the borrower saw.
    fake.show(&sign_in(300.0));
    assert_eq!(act(&button["id"], "press").await, Err(Error::NotFound));
    assert!(fake.events().is_empty());
}

#[tokio::test]
async fn an_app_is_uploaded_in_parts_and_installed() {
    let fake = Fake::new();
    let app: Vec<u8> = (0..PAYLOAD_BYTES as u32 + 9)
        .map(|byte| byte as u8)
        .collect();
    let upload = async |number: u64, arguments: Value| {
        fake.call(Operation::FilesUpload, number, arguments).await
    };
    let begin = |bytes: &[u8]| {
        json!({"step": "begin", "path": "app.ipa", "replace": true, "mode": 0o600,
        "manifest": canaveral_capability::Manifest::of(bytes)})
    };
    let encode = |bytes: &[u8]| canaveral_capability::Bytes::new(bytes.to_vec()).unwrap();
    // One that was cut off gives way to the next of its name.
    upload(1, begin(&app)).await.unwrap();
    let begun = upload(2, begin(&app)).await.unwrap();
    assert_eq!(begun, json!({"transfer": 2, "offset": 0}));
    let (mut number, mut offset) = (3, 0);
    for part in app.chunks(32 * 1024) {
        let chunk = json!({"step": "chunk", "transfer": 2, "offset": offset, "data": encode(part)});
        offset += part.len();
        let sent = upload(number, chunk).await.unwrap();
        assert_eq!(sent["offset"], offset);
        number += 1;
    }
    let install = json!({"path": "app.ipa"});
    // It is not there before it is whole.
    let early = fake
        .call(Operation::AppsInstall, number, install.clone())
        .await;
    assert_eq!(early, Err(Error::NotFound));
    upload(number, json!({"step": "finish", "transfer": 2}))
        .await
        .unwrap();
    let installed = |name: &str| w::Installed { name: name.into() };
    fake.answer("install", &[installed(""), installed("studio.example.app")]);
    let done = fake.call(Operation::AppsInstall, number, install.clone());
    assert_eq!(done.await, Ok(json!({"app": "studio.example.app"})));
    let sent = fake.sent::<w::Install>("install");
    let [first, rest @ ..] = &*sent[0] else {
        panic!("nothing was installed")
    };
    assert_eq!(first.value, Some(w::install::Value::Destination(0)));
    let received: Vec<_> = rest
        .iter()
        .flat_map(|part| match part.value.as_ref().unwrap() {
            w::install::Value::Payload(part) => part.data.clone(),
            w::install::Value::Destination(_) => panic!("two destinations"),
        })
        .collect();
    assert!(rest.len() > 1 && received == app);
    // The upload is gone once it is installed.
    let uploads = fake.folder.path().join("uploads");
    assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 0);

    // What is no app is kept from the simulator's answer, and stays the borrower's to
    // replace.
    upload(200, begin(b"abc")).await.unwrap();
    let wrong = json!({"step": "chunk", "transfer": 200, "offset": 1, "data": encode(b"abc")});
    assert!(upload(201, wrong).await.is_err());
    let chunk = json!({"step": "chunk", "transfer": 200, "offset": 0, "data": encode(b"abc")});
    upload(202, chunk).await.unwrap();
    upload(203, json!({"step": "finish", "transfer": 200}))
        .await
        .unwrap();
    lock(&fake.answers).insert("install", Answer::Status(2));
    let refused = fake.call(Operation::AppsInstall, 204, install.clone());
    assert_eq!(refused.await, Err(Error::InvalidRequest));

    for path in ["../app.ipa", "a/b", "", ".hidden", "/etc/hosts"] {
        let mut begin = begin(b"abc");
        begin["path"] = json!(path);
        assert_eq!(upload(300, begin).await, Err(Error::InvalidPath), "{path}");
    }
    // The end of a channel takes its unfinished upload along.
    let mut second = begin(b"abc");
    second["path"] = json!("other.zip");
    upload(301, second).await.unwrap();
    assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 2);
    fake.control.release(CHANNEL).await;
    assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 1);
}

#[tokio::test]
async fn only_an_installed_app_is_opened_and_closed() {
    let fake = Fake::new();
    let app = |id: &str| w::App {
        bundle_id: id.into(),
        name: "Hello".into(),
        install_type: "user".into(),
    };
    let apps = vec![app("studio.example.b"), app("studio.example.a")];
    fake.answer("list_apps", &[w::Apps { apps }]);
    let list = fake.call(Operation::AppsList, 0, json!({"cursor": null, "limit": 10}));
    assert_eq!(
        list.await.unwrap()["entries"],
        json!([{"app": "studio.example.a"}, {"app": "studio.example.b"}])
    );
    let on = async |operation, id: &str| fake.call(operation, 1, json!({ "app": id })).await;
    on(Operation::AppsLaunch, "studio.example.a").await.unwrap();
    let start = fake.sent::<w::Launch>("launch")[0][0].start.clone();
    let start = start.unwrap();
    assert_eq!(start.bundle_id, "studio.example.a");
    assert!(start.foreground_if_running);
    on(Operation::AppsTerminate, "studio.example.a")
        .await
        .unwrap();
    // Closing an app that is not running changes nothing.
    lock(&fake.answers).insert("terminate", Answer::Status(2));
    on(Operation::AppsTerminate, "studio.example.a")
        .await
        .unwrap();
    for operation in [Operation::AppsLaunch, Operation::AppsTerminate] {
        assert_eq!(
            on(operation, "studio.example.c").await,
            Err(Error::NotFound)
        );
    }
}

#[tokio::test]
async fn a_companion_that_cannot_or_is_gone_gives_a_clear_answer() {
    let fake = Fake::new();
    let list = json!({"cursor": null, "limit": 10});
    let apps = async || fake.call(Operation::AppsList, 0, list.clone()).await;
    lock(&fake.answers).insert("list_apps", Answer::Status(12));
    assert_eq!(apps().await, Err(Error::CapabilityUnsupported));
    lock(&fake.answers).insert("list_apps", Answer::Broken);
    assert_eq!(apps().await, Err(Error::Io));
    let bundle = w::Bundle::default();
    let companion = &fake.control.companion;
    let answer = companion.ask::<w::Empty>("terminate", &bundle);
    assert!(answer.await.is_ok());
    lock(&fake.answers).insert("terminate", Answer::Status(2));
    let answer = companion.ask::<w::Empty>("terminate", &bundle);
    assert!(matches!(answer.await, Err(Fault::Refused)));
    std::fs::remove_file(fake.folder.path().join("idb.sock")).unwrap();
    assert_eq!(apps().await, Err(Error::Io));
    // Everything it says it can do has an answer other than that it cannot.
    for operation in SimulatorControl::advertisement().operations {
        if operation.capability() != canaveral_capability::Capability::Display {
            let request = Request::new(operation, None, json!({})).unwrap();
            let answer = fake.control.call(CHANNEL, &request, VIEW);
            assert_eq!(
                answer.await,
                Reply::Error(Error::InvalidRequest),
                "{operation:?}"
            );
        }
    }
}
