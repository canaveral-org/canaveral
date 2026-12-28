//! Calls to a lease's own `idb_companion` over its private socket.
//!
//! The messages are the few this crate uses of `idb.proto`, by their field numbers. A
//! connection serves one call, so a companion that ended is noticed by the next one.

use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame};
use hyper::{client::conn::http2, Request};
use hyper_util::rt::{TokioExecutor, TokioIo};
use prost::Message;
use std::convert::Infallible;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::sync::mpsc;

/// The largest answer: a picture of an iPad's whole screen fits.
const ANSWER_BYTES: usize = 32 << 20;
const CONNECT: Duration = Duration::from_secs(5);
/// gRPC's status for a method the companion does not have.
const UNIMPLEMENTED: u32 = 12;

#[derive(Debug)]
pub(crate) enum Fault {
    /// The companion is gone, or it broke off: nobody knows whether the call ran.
    Lost,
    /// This companion or this device cannot do it.
    Unsupported,
    /// The companion answered that it failed.
    Refused,
}

pub(crate) type Result<T> = std::result::Result<T, Fault>;

/// The messages of one call, sent as they come.
struct Outgoing(mpsc::Receiver<Bytes>);

impl Body for Outgoing {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, Infallible>>> {
        self.0
            .poll_recv(context)
            .map(|message| message.map(|message| Ok(Frame::data(message))))
    }
}

/// Sends the messages of a call that takes several.
pub(crate) struct Sender(mpsc::Sender<Bytes>);

impl Sender {
    pub(crate) async fn send(&self, message: &impl Message) -> Result<()> {
        self.0.send(framed(message)?).await.map_err(|_| Fault::Lost)
    }
}

fn framed(message: &impl Message) -> Result<Bytes> {
    let length = u32::try_from(message.encoded_len()).map_err(|_| Fault::Lost)?;
    let mut bytes = Vec::with_capacity(length as usize + 5);
    bytes.push(0);
    bytes.extend(length.to_be_bytes());
    message.encode(&mut bytes).map_err(|_| Fault::Lost)?;
    Ok(bytes.into())
}

#[derive(Clone)]
pub(crate) struct Companion {
    pub(crate) socket: PathBuf,
}

impl Companion {
    /// One message, one answer.
    pub(crate) async fn ask<A: Message + Default>(
        &self,
        method: &str,
        message: &impl Message,
    ) -> Result<A> {
        let message = framed(message)?;
        let answers = self
            .call(method, async move |sender| {
                sender.0.send(message).await.map_err(|_| Fault::Lost)
            })
            .await?;
        answers.into_iter().next().ok_or(Fault::Lost)
    }

    /// `send` writes the messages. All answers of the companion come back together.
    pub(crate) async fn call<A: Message + Default>(
        &self,
        method: &str,
        send: impl AsyncFnOnce(Sender) -> Result<()>,
    ) -> Result<Vec<A>> {
        let (sender, messages) = mpsc::channel(4);
        let receive = async {
            let stream = UnixStream::connect(&self.socket)
                .await
                .map_err(|_| Fault::Lost)?;
            let own = rustix::process::geteuid().as_raw();
            if stream.peer_cred().map_err(|_| Fault::Lost)?.uid() != own {
                return Err(Fault::Lost);
            }
            let (mut client, connection) = tokio::time::timeout(
                CONNECT,
                http2::handshake(TokioExecutor::new(), TokioIo::new(stream)),
            )
            .await
            .map_err(|_| Fault::Lost)?
            .map_err(|_| Fault::Lost)?;
            let request = Request::post(format!("http://localhost/idb.CompanionService/{method}"))
                .header("content-type", "application/grpc")
                .header("te", "trailers")
                .body(Outgoing(messages))
                .map_err(|_| Fault::Lost)?;
            let answer = async move { answers(client.send_request(request).await).await };
            tokio::pin!(answer, connection);
            tokio::select! {
                answer = &mut answer => answer,
                // The answer can still be on its way when the connection has ended.
                _ = &mut connection => answer.await,
            }
        };
        let sending = send(Sender(sender));
        tokio::pin!(sending, receive);
        tokio::select! {
            // A companion that refuses early stops reading; its answer says why.
            answers = &mut receive => answers,
            _ = &mut sending => receive.await,
        }
    }
}

async fn answers<A: Message + Default>(
    response: std::result::Result<hyper::Response<hyper::body::Incoming>, hyper::Error>,
) -> Result<Vec<A>> {
    let response = response.map_err(|_| Fault::Lost)?;
    if !response.status().is_success() {
        return Err(Fault::Lost);
    }
    // An answer without messages carries its status in the headers.
    let mut status = status(response.headers());
    let (mut body, mut data) = (response.into_body(), Vec::new());
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| Fault::Lost)?;
        if let Some(trailers) = frame.trailers_ref() {
            status = self::status(trailers);
        } else if let Ok(part) = frame.into_data() {
            if data.len() + part.len() > ANSWER_BYTES {
                return Err(Fault::Lost);
            }
            data.extend_from_slice(&part);
        }
    }
    match status {
        Some(0) => {}
        Some(UNIMPLEMENTED) => return Err(Fault::Unsupported),
        Some(_) => return Err(Fault::Refused),
        None => return Err(Fault::Lost),
    }
    let (mut rest, mut messages) = (data.as_slice(), Vec::new());
    while !rest.is_empty() {
        let (head, tail) = rest.split_first_chunk::<5>().ok_or(Fault::Lost)?;
        let [0, length @ ..] = *head else {
            return Err(Fault::Lost);
        };
        let length = u32::from_be_bytes(length) as usize;
        let (message, tail) = tail.split_at_checked(length).ok_or(Fault::Lost)?;
        messages.push(A::decode(message).map_err(|_| Fault::Lost)?);
        rest = tail;
    }
    Ok(messages)
}

fn status(headers: &hyper::HeaderMap) -> Option<u32> {
    headers.get("grpc-status")?.to_str().ok()?.parse().ok()
}

/// Declares the messages in the form of `idb.proto`: a type, a name and a number.
pub(crate) mod wire {
    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Empty {}

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Bundle {
        #[prost(string, tag = "1")]
        pub(crate) id: String,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct ListApps {
        #[prost(bool, tag = "1")]
        pub(crate) suppress_process_state: bool,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Apps {
        #[prost(message, repeated, tag = "1")]
        pub(crate) apps: Vec<App>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct App {
        #[prost(string, tag = "1")]
        pub(crate) bundle_id: String,
        #[prost(string, tag = "2")]
        pub(crate) name: String,
        #[prost(string, tag = "4")]
        pub(crate) install_type: String,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Link {
        #[prost(string, tag = "1")]
        pub(crate) url: String,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Notification {
        #[prost(string, tag = "1")]
        pub(crate) bundle_id: String,
        #[prost(string, tag = "2")]
        pub(crate) json: String,
    }

    /// The same for an approval and for taking one back.
    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Permit {
        #[prost(string, tag = "1")]
        pub(crate) bundle_id: String,
        #[prost(int32, repeated, tag = "2")]
        pub(crate) permissions: Vec<i32>,
    }

    #[derive(Clone, Copy, PartialEq, prost::Message)]
    pub(crate) struct Rotate {
        #[prost(int32, tag = "1")]
        pub(crate) orientation: i32,
    }

    #[derive(Clone, Copy, PartialEq, prost::Message)]
    pub(crate) struct Locate {
        #[prost(message, optional, tag = "1")]
        pub(crate) location: Option<Location>,
    }

    #[derive(Clone, Copy, PartialEq, prost::Message)]
    pub(crate) struct Location {
        #[prost(double, tag = "1")]
        pub(crate) latitude: f64,
        #[prost(double, tag = "2")]
        pub(crate) longitude: f64,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Setting {
        #[prost(message, optional, tag = "2")]
        pub(crate) text: Option<TextSetting>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct TextSetting {
        /// 1 is a setting by its name.
        #[prost(int32, tag = "1")]
        pub(crate) setting: i32,
        #[prost(string, tag = "2")]
        pub(crate) value: String,
        #[prost(string, tag = "3")]
        pub(crate) name: String,
        #[prost(string, tag = "5")]
        pub(crate) kind: String,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct ReadLog {
        #[prost(string, repeated, tag = "1")]
        pub(crate) arguments: Vec<String>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct LogOutput {
        #[prost(bytes = "vec", tag = "1")]
        pub(crate) output: Vec<u8>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Record {
        #[prost(oneof = "record::Control", tags = "1, 2")]
        pub(crate) control: Option<record::Control>,
    }

    pub(crate) mod record {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(crate) enum Control {
            #[prost(message, tag = "1")]
            Start(super::RecordStart),
            #[prost(message, tag = "2")]
            Stop(super::Empty),
        }
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct RecordStart {
        #[prost(string, tag = "1")]
        pub(crate) file_path: String,
        #[prost(double, tag = "6")]
        pub(crate) bits_per_second: f64,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Install {
        #[prost(oneof = "install::Value", tags = "1, 2")]
        pub(crate) value: Option<install::Value>,
    }

    pub(crate) mod install {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(crate) enum Value {
            /// 0 is an app.
            #[prost(int32, tag = "1")]
            Destination(i32),
            #[prost(message, tag = "2")]
            Payload(super::Payload),
        }
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Payload {
        #[prost(bytes = "vec", tag = "2")]
        pub(crate) data: Vec<u8>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Installed {
        #[prost(string, tag = "1")]
        pub(crate) name: String,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Launch {
        #[prost(message, optional, tag = "1")]
        pub(crate) start: Option<LaunchStart>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct LaunchStart {
        #[prost(string, tag = "1")]
        pub(crate) bundle_id: String,
        #[prost(bool, tag = "4")]
        pub(crate) foreground_if_running: bool,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Screenshot {
        /// 0 is PNG.
        #[prost(int32, tag = "1")]
        pub(crate) format: i32,
        #[prost(message, optional, tag = "5")]
        pub(crate) fit: Option<Size>,
    }

    #[derive(Clone, Copy, PartialEq, prost::Message)]
    pub(crate) struct Size {
        #[prost(uint32, tag = "1")]
        pub(crate) width: u32,
        #[prost(uint32, tag = "2")]
        pub(crate) height: u32,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Picture {
        #[prost(bytes = "vec", tag = "1")]
        pub(crate) data: Vec<u8>,
        #[prost(string, tag = "2")]
        pub(crate) format: String,
        #[prost(message, optional, tag = "3")]
        pub(crate) size: Option<Size>,
        #[prost(message, optional, tag = "4")]
        pub(crate) source: Option<Size>,
        /// Pixels for each point.
        #[prost(double, tag = "5")]
        pub(crate) scale: f64,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct ReadScreen {
        /// 1 is a tree.
        #[prost(int32, tag = "3")]
        pub(crate) format: i32,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Screen {
        #[prost(string, tag = "1")]
        pub(crate) json: String,
    }

    #[derive(Clone, Copy, PartialEq, prost::Message)]
    pub(crate) struct Point {
        #[prost(double, tag = "1")]
        pub(crate) x: f64,
        #[prost(double, tag = "2")]
        pub(crate) y: f64,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Event {
        #[prost(oneof = "event::Kind", tags = "1, 3")]
        pub(crate) kind: Option<event::Kind>,
    }

    pub(crate) mod event {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(crate) enum Kind {
            #[prost(message, tag = "1")]
            Press(super::Press),
            #[prost(message, tag = "3")]
            Delay(super::Delay),
        }
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Delay {
        #[prost(double, tag = "1")]
        pub(crate) seconds: f64,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Press {
        #[prost(message, optional, tag = "1")]
        pub(crate) action: Option<Action>,
        /// 0 is down and 1 is up.
        #[prost(int32, tag = "2")]
        pub(crate) direction: i32,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub(crate) struct Action {
        #[prost(oneof = "action::Kind", tags = "1, 2, 3")]
        pub(crate) kind: Option<action::Kind>,
    }

    pub(crate) mod action {
        #[derive(Clone, Copy, PartialEq, prost::Oneof)]
        pub(crate) enum Kind {
            #[prost(message, tag = "1")]
            Touch(super::Touch),
            #[prost(message, tag = "2")]
            Button(super::Button),
            #[prost(message, tag = "3")]
            Key(super::Key),
        }
    }

    #[derive(Clone, Copy, PartialEq, prost::Message)]
    pub(crate) struct Touch {
        #[prost(message, optional, tag = "1")]
        pub(crate) point: Option<Point>,
    }

    #[derive(Clone, Copy, PartialEq, prost::Message)]
    pub(crate) struct Button {
        #[prost(int32, tag = "1")]
        pub(crate) button: i32,
    }

    #[derive(Clone, Copy, PartialEq, prost::Message)]
    pub(crate) struct Key {
        #[prost(uint64, tag = "1")]
        pub(crate) usage: u64,
    }
}
