//! TCP over a WebSocket per stream: to a port of a service with
//! `canaveral.connect.v1`, and through a lease's target with
//! `canaveral.network.v1`. `network.tunnel` dials a port of the target, and `network.forward`
//! listens on one and hands out tickets for the connections that arrive.
//!
//! These streams have no Operation-Id, resume cursor or replay: a lost
//! stream is a lost connection, and the caller opens another.

use crate::{
    capability::{parse_event, within, CapabilitySession},
    client::Call,
    generated::routes::{CONNECT_SERVICE, OPEN_VM_SCREEN, OPEN_VM_SSH},
    generated::types::{
        NetworkControl, NetworkControlReject, NetworkControlVariant1, NetworkControlVariant1Type,
        NetworkEvent, NetworkOpen, NetworkOpenRequest, NetworkOpenRequestAccept,
        NetworkOpenRequestVariant1, NetworkOpenRequestVariant1Operation,
    },
    transport::{invalid_frame, Frame, Socket},
    CanaveralClient, Error,
};
use futures_util::Stream;
use std::{
    collections::VecDeque,
    fmt,
    pin::Pin,
    task::{Context, Poll},
};
#[cfg(feature = "local-port")]
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{sleep_until, Duration, Instant},
};
use uuid::Uuid;

const NETWORK_PROTOCOL: &str = "canaveral.network.v1";
const CONNECT_PROTOCOL: &str = "canaveral.connect.v1";
const DEVICE_PROTOCOL: &str = "canaveral.connect.device.v1";
/// A frame of data, or a problem.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// The most that one binary frame carries, which is also the most that one
/// credit event grants.
pub const MAX_FRAME_BYTES: usize = 32768;
/// How much a relayed connection holds for a slow local program before it
/// stops reading from the API.
#[cfg(feature = "local-port")]
const MAX_WAITING_BYTES: usize = 8 * MAX_FRAME_BYTES;

impl CanaveralClient {
    /// Open one TCP connection to the named port of a service, which has to
    /// be open to clients. The API picks a healthy copy and is connected to
    /// it when this returns. The client's timeout covers the wait.
    ///
    /// The API ends the connection with a problem when the caller may no
    /// longer use the port, or the copy goes. A connection cannot be resumed;
    /// a new one can reach another copy.
    pub async fn connect_service(
        &self,
        organisation_id: Uuid,
        project_id: Uuid,
        service_id: Uuid,
        port_name: &str,
    ) -> Result<NetworkStream, Error> {
        self.connect_service_mode(organisation_id, project_id, service_id, port_name, false)
            .await
    }

    pub(crate) async fn connect_service_mode(
        &self,
        organisation_id: Uuid,
        project_id: Uuid,
        service_id: Uuid,
        port_name: &str,
        probe: bool,
    ) -> Result<NetworkStream, Error> {
        let params = [
            organisation_id.to_string(),
            project_id.to_string(),
            service_id.to_string(),
            port_name.to_owned(),
        ];
        let call = Call::new(self, &CONNECT_SERVICE, &params);
        let mut request = call.request();
        request.service_probe = probe;
        if !self.credentials.is_session() {
            return within(self.shared.timeout, async {
                let socket = self
                    .connect_request(request, CONNECT_PROTOCOL, MAX_MESSAGE_BYTES)
                    .await?;
                NetworkStream::opened(socket).await
            })
            .await;
        }
        within(self.shared.timeout, async {
            let device = if let Some(device) = &self.device {
                device.clone()
            } else {
                #[cfg(all(unix, feature = "stored-credentials"))]
                if let Some(local) = &self.local_device {
                    local.bind(self).await?
                } else {
                    return Err(device_required());
                }
                #[cfg(not(all(unix, feature = "stored-credentials")))]
                return Err(device_required());
            };
            request.client_device = Some(device.header());
            let socket = self.connect_request(request, DEVICE_PROTOCOL, MAX_MESSAGE_BYTES).await
                .map_err(|error| {
                    if error.code() == Some(&crate::ErrorCode::UpgradeRequired) {
                        Error::InvalidRequest {
                            reason: "This control node does not support devices yet. Finish updating the control nodes, then connect again.",
                        }
                    } else { error }
                })?;
            NetworkStream::opened(socket).await
        }).await
    }

    /// Open the screen of a virtual machine. The stream carries RFB 3.8, as a
    /// VNC viewer speaks it. The screen is there before the system inside has
    /// started. The API ends the connection when the caller may no longer
    /// operate the virtual machine, or it stops.
    pub async fn open_vm_screen(
        &self,
        organisation_id: Uuid,
        project_id: Uuid,
        vm_id: Uuid,
    ) -> Result<NetworkStream, Error> {
        let params = [organisation_id, project_id, vm_id].map(|id| id.to_string());
        self.dial(Call::new(self, &OPEN_VM_SCREEN, &params)).await
    }

    /// Open one TCP connection to the SSH server of a virtual machine, which
    /// then asks for a key of its own.
    pub async fn open_vm_ssh(
        &self,
        organisation_id: Uuid,
        project_id: Uuid,
        vm_id: Uuid,
    ) -> Result<NetworkStream, Error> {
        let params = [organisation_id, project_id, vm_id].map(|id| id.to_string());
        self.dial(Call::new(self, &OPEN_VM_SSH, &params)).await
    }

    async fn dial(&self, call: Call) -> Result<NetworkStream, Error> {
        within(self.shared.timeout, async {
            let socket = self
                .connect(call, CONNECT_PROTOCOL, MAX_MESSAGE_BYTES)
                .await?;
            NetworkStream::opened(socket).await
        })
        .await
    }
}

fn device_required() -> Error {
    Error::InvalidRequest {
        reason: "Bind a client device to this sign-in before connecting to a service.",
    }
}

impl CapabilitySession {
    /// Dial a TCP port of the target, which the API pins to its loopback
    /// address. The stream is ready when this returns. The client's timeout
    /// covers the wait.
    pub async fn network_tunnel(&self, channel: Uuid, port: u16) -> Result<NetworkStream, Error> {
        self.open_stream(
            channel,
            dial(NetworkOpenRequestVariant1Operation::NetworkTunnel, port)?,
        )
        .await
    }

    /// Listen on a TCP port of the target. Each connection to it arrives as a
    /// ticket on the returned [`NetworkListener`], which is ready when this
    /// returns. The client's timeout covers the wait.
    pub async fn network_forward(
        &self,
        channel: Uuid,
        port: u16,
    ) -> Result<NetworkListener, Error> {
        let request = dial(NetworkOpenRequestVariant1Operation::NetworkForward, port)?;
        within(self.timeout(), async {
            let mut socket = self.open_network(channel, request).await?;
            await_open(&mut socket).await?;
            Ok(NetworkListener {
                session: self.clone(),
                channel,
                socket: Some(socket),
            })
        })
        .await
    }

    async fn open_stream(
        &self,
        channel: Uuid,
        request: NetworkOpenRequest,
    ) -> Result<NetworkStream, Error> {
        within(self.timeout(), async {
            let socket = self.open_network(channel, request).await?;
            NetworkStream::opened(socket).await
        })
        .await
    }

    async fn open_network(
        &self,
        channel: Uuid,
        request: NetworkOpenRequest,
    ) -> Result<Socket, Error> {
        let mut socket = self.open(NETWORK_PROTOCOL).await?;
        let open = serde_json::to_string(&NetworkOpen { channel, request })
            .expect("a network open request is JSON");
        socket.send(open).await?;
        Ok(socket)
    }
}

fn dial(
    operation: NetworkOpenRequestVariant1Operation,
    port: u16,
) -> Result<NetworkOpenRequest, Error> {
    if port == 0 {
        return Err(Error::InvalidRequest {
            reason: "a network port is between 1 and 65535",
        });
    }
    Ok(NetworkOpenRequest::Variant1(NetworkOpenRequestVariant1 {
        operation,
        port: port.into(),
    }))
}

fn decode_event(frame: Frame) -> Result<Result<NetworkEvent, Vec<u8>>, Error> {
    match frame {
        Frame::Text(text) => {
            // A problem frame becomes an API error here.
            let value = parse_event(&text)?;
            serde_json::from_value(value)
                .map(Ok)
                .map_err(|_| invalid_frame())
        }
        Frame::Binary(bytes) => Ok(Err(bytes)),
    }
}

async fn control(socket: &mut Socket, control: &NetworkControl) -> Result<(), Error> {
    let text = serde_json::to_string(control).expect("a network control is JSON");
    socket.send(text).await
}

fn bare(kind: NetworkControlVariant1Type) -> NetworkControl {
    NetworkControl::Variant1(NetworkControlVariant1 { r#type: kind })
}

async fn await_open(socket: &mut Socket) -> Result<(), Error> {
    match decode_event(socket.receive().await?)? {
        Ok(NetworkEvent::Variant1(event)) if event.r#type.as_str() == "open" => Ok(()),
        _ => Err(invalid_frame()),
    }
}

/// One TCP connection to a service or through a lease's target. It carries one call at a
/// time. Dropping it closes the connection, which cancels the stream.
///
/// To pass data both ways, alternate: `read` while nothing is left to send,
/// and let `write` run between reads. A `write` also reads the API's events,
/// and keeps the data that arrives meanwhile for `read`.
pub struct NetworkStream {
    /// `None` once the connection is gone.
    socket: Option<Socket>,
    opened: bool,
    /// Bytes that the API still accepts.
    credit: usize,
    /// Data that arrived while `write` waited for credit.
    pending: VecDeque<Vec<u8>>,
    /// The peer sends no more.
    peer_done: bool,
    /// The API ended the stream cleanly.
    finished: bool,
    /// This side sends no more.
    half_closed: bool,
}

impl NetworkStream {
    /// The stream of `socket` once the API reports it ready.
    async fn opened(socket: Socket) -> Result<Self, Error> {
        let mut stream = Self::new(socket);
        while !stream.opened {
            stream.step().await?;
        }
        Ok(stream)
    }

    fn new(socket: Socket) -> Self {
        Self {
            socket: Some(socket),
            opened: false,
            credit: 0,
            pending: VecDeque::new(),
            peer_done: false,
            finished: false,
            half_closed: false,
        }
    }

    /// The next bytes from the peer, at most 32768 of them, or `None` after
    /// the peer's last: it half-closed or the stream ended. Sending can
    /// continue after a half close.
    ///
    /// A close of the connection without a `close` event is
    /// [`Error::Closed`], and a problem frame is [`Error::Api`].
    pub async fn read(&mut self) -> Result<Option<Vec<u8>>, Error> {
        loop {
            if let Some(bytes) = self.pending.pop_front() {
                return Ok(Some(bytes));
            }
            if self.peer_done || self.finished {
                return Ok(None);
            }
            self.step().await?;
        }
    }

    /// Send bytes in frames of 1 to 32768 bytes, each within the credit that
    /// the API announced. Waits for more credit when it is used up.
    pub async fn write(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.half_closed {
            return Err(Error::InvalidRequest {
                reason: "the stream is half closed for sending",
            });
        }
        let mut rest = data;
        while !rest.is_empty() {
            while self.credit == 0 {
                if self.finished {
                    return Err(Error::Closed { code: None });
                }
                self.step().await?;
            }
            if self.finished {
                return Err(Error::Closed { code: None });
            }
            let size = rest.len().min(self.credit).min(MAX_FRAME_BYTES);
            let (frame, after) = rest.split_at(size);
            let socket = self.socket.as_mut().ok_or(Error::Closed { code: None })?;
            socket.send_binary(frame.to_vec()).await?;
            self.credit -= size;
            rest = after;
        }
        Ok(())
    }

    /// Send no more, and tell the peer so. Reading continues.
    pub async fn half_close(&mut self) -> Result<(), Error> {
        if !self.half_closed {
            self.half_closed = true;
            let socket = self.socket.as_mut().ok_or(Error::Closed { code: None })?;
            control(socket, &bare(NetworkControlVariant1Type::HalfClose)).await?;
        }
        Ok(())
    }

    /// Cancel the stream, and with it the connection in the target.
    pub async fn close(mut self) -> Result<(), Error> {
        match self.socket.take() {
            Some(mut socket) => {
                control(&mut socket, &bare(NetworkControlVariant1Type::Close)).await
            }
            None => Ok(()),
        }
    }

    /// Pass bytes between this stream and `local` until both have sent their
    /// last, so that a program can use the connection as if it were its own.
    ///
    /// An error is the API's reason or a lost connection, also when the API
    /// ends the stream before the peer's last. What `local` got until then may
    /// be only a part, so close it in a way that shows that.
    /// When `local` itself fails, the stream ends without an error.
    #[cfg(feature = "local-port")]
    pub async fn relay(
        self,
        local: &mut (impl AsyncRead + AsyncWrite + Unpin),
    ) -> Result<(), Error> {
        self.relay_until_quiet(local, None).await
    }

    /// Like [`NetworkStream::relay`]. With `quiet`, the stream also ends once
    /// `local` has the peer's last and nothing moved for that long. A peer that
    /// closed its connection looks the same as one that only sends no more, and
    /// `local` can keep its own side open for hours.
    #[cfg(feature = "local-port")]
    pub(crate) async fn relay_until_quiet(
        mut self,
        local: &mut (impl AsyncRead + AsyncWrite + Unpin),
        quiet: Option<Duration>,
    ) -> Result<(), Error> {
        let (mut read, mut write) = tokio::io::split(local);
        let mut buffer = vec![0; MAX_FRAME_BYTES];
        // The data being written to `local`, and how much of it is.
        let mut front = Vec::new();
        let mut written = 0;
        let mut local_told = false;
        let mut moved = Instant::now();
        loop {
            if written == front.len() {
                front = self.pending.pop_front().unwrap_or_default();
                written = 0;
            }
            if front.is_empty() && self.finished && !self.peer_done {
                return Err(Error::Closed { code: None });
            }
            if front.is_empty() && self.peer_done && !local_told {
                local_told = true;
                moved = Instant::now();
                if write.shutdown().await.is_err() {
                    return self.close().await;
                }
            }
            if front.is_empty() && self.finished {
                return Ok(());
            }
            let room = self.credit.min(MAX_FRAME_BYTES);
            let waiting: usize = self.pending.iter().map(Vec::len).sum();
            tokio::select! {
                stepped = self.step(), if waiting < MAX_WAITING_BYTES && !self.finished => {
                    stepped?;
                    moved = Instant::now();
                }
                read = read.read(&mut buffer[..room]), if room > 0 && !self.half_closed && !self.finished => match read {
                    Ok(0) => self.half_close().await?,
                    Ok(bytes) => {
                        self.write(&buffer[..bytes]).await?;
                        moved = Instant::now();
                    }
                    Err(_) => return self.close().await,
                },
                wrote = write.write(&front[written..]), if !front.is_empty() => match wrote {
                    Ok(bytes) if bytes > 0 => written += bytes,
                    _ => return self.close().await,
                },
                () = sleep_until(moved + quiet.unwrap_or_default()), if local_told && quiet.is_some() => {
                    return self.close().await;
                }
            }
        }
    }

    /// The send credit that is left.
    pub fn credit(&self) -> usize {
        self.credit
    }

    /// Read and apply one frame. After an error the stream is gone.
    async fn step(&mut self) -> Result<(), Error> {
        let Some(socket) = self.socket.as_mut() else {
            return Err(Error::Closed { code: None });
        };
        let frame = match socket.receive().await {
            // Only a `close` event makes the end of the connection clean.
            Err(Error::Closed { .. }) if self.finished => return Ok(()),
            frame => frame,
        };
        let outcome = frame.and_then(|frame| self.apply(frame));
        if outcome.is_err() {
            self.socket = None;
        }
        outcome
    }

    fn apply(&mut self, frame: Frame) -> Result<(), Error> {
        match decode_event(frame)? {
            Err(bytes) => {
                let ended = self.peer_done || self.finished;
                if !self.opened || ended || !(1..=MAX_FRAME_BYTES).contains(&bytes.len()) {
                    return Err(invalid_frame());
                }
                self.pending.push_back(bytes);
            }
            Ok(NetworkEvent::Variant1(event)) => match event.r#type.as_str() {
                "open" if !self.opened => self.opened = true,
                "half_close" if self.opened => self.peer_done = true,
                "close" if self.opened => self.finished = true,
                _ => return Err(invalid_frame()),
            },
            Ok(NetworkEvent::Credit(event)) => {
                let bytes = usize::try_from(event.bytes).unwrap_or(usize::MAX);
                if !(1..=MAX_FRAME_BYTES).contains(&bytes) {
                    return Err(invalid_frame());
                }
                self.credit = self.credit.saturating_add(bytes);
            }
            Ok(NetworkEvent::Incoming(_)) => return Err(invalid_frame()),
        }
        Ok(())
    }
}

impl fmt::Debug for NetworkStream {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("NetworkStream")
    }
}

/// A listener in the target. As a [`Stream`] it yields the ticket of each
/// connection that arrives; [`NetworkListener::accept`] attaches it to a
/// stream and [`NetworkListener::reject`] refuses it. A ticket is single use
/// and valid only while this listener is open. The first error ends the
/// stream, and dropping the listener closes it.
pub struct NetworkListener {
    session: CapabilitySession,
    channel: Uuid,
    /// `None` once the stream ended.
    socket: Option<Socket>,
}

impl NetworkListener {
    /// Attach the connection of a ticket to a new stream. The client's
    /// timeout covers the wait for it to open.
    pub async fn accept(&self, ticket: Uuid) -> Result<NetworkStream, Error> {
        let request = NetworkOpenRequest::Accept(NetworkOpenRequestAccept {
            operation: "accept".into(),
            ticket,
        });
        self.session.open_stream(self.channel, request).await
    }

    /// Refuse the connection of a ticket.
    pub async fn reject(&mut self, ticket: Uuid) -> Result<(), Error> {
        let socket = self.socket.as_mut().ok_or(Error::Closed { code: None })?;
        let reject = NetworkControl::Reject(NetworkControlReject {
            ticket,
            r#type: "reject".into(),
        });
        control(socket, &reject).await
    }

    /// Close the listener. The API invalidates its tickets and waits for the
    /// target to close the listener and its connections.
    pub async fn close(mut self) -> Result<(), Error> {
        match self.socket.take() {
            Some(mut socket) => {
                control(&mut socket, &bare(NetworkControlVariant1Type::Close)).await
            }
            None => Ok(()),
        }
    }
}

impl Stream for NetworkListener {
    type Item = Result<Uuid, Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(socket) = self.socket.as_mut() else {
            return Poll::Ready(None);
        };
        let frame = match socket.poll_receive(context) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(frame) => frame,
        };
        let event = frame.and_then(decode_event);
        match event {
            Ok(Ok(NetworkEvent::Incoming(event))) => Poll::Ready(Some(Ok(event.ticket))),
            // The listener ended cleanly.
            Ok(Ok(NetworkEvent::Variant1(event))) if event.r#type.as_str() == "close" => {
                self.socket = None;
                Poll::Ready(None)
            }
            Ok(_) => {
                self.socket = None;
                Poll::Ready(Some(Err(invalid_frame())))
            }
            Err(error) => {
                self.socket = None;
                Poll::Ready(Some(Err(error)))
            }
        }
    }
}

impl fmt::Debug for NetworkListener {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("NetworkListener")
    }
}
