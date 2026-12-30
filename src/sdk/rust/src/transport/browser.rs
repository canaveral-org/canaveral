//! Same-origin Fetch and WebSocket on the browser's main thread.

use super::{invalid_frame, Failure, Frame, Request, Response, Socket, Upgrade};
use crate::{capability::within, ApiOrigin, ConfigError, Error, MachineKeys, TransportError};
use futures_util::task::AtomicWaker;
use js_sys::{Array, ArrayBuffer, Reflect, Uint8Array};
use std::{
    cell::RefCell,
    collections::VecDeque,
    future::poll_fn,
    rc::Rc,
    task::{Context, Poll},
    time::Duration,
};
use wasm_bindgen::{closure::Closure, JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AbortController, BinaryType, CloseEvent, Event, MessageEvent, ReadableStreamDefaultReader,
    RequestCredentials, RequestInit, RequestMode, RequestRedirect, WebSocket,
};

pub(crate) struct Http {
    base: String,
    socket_base: String,
    timeout: Duration,
}

impl Http {
    pub fn new(
        origin: &ApiOrigin,
        ca: Option<&[u8]>,
        machine: Option<&MachineKeys>,
        timeout: Duration,
    ) -> Result<Self, ConfigError> {
        if ca.is_some() || machine.is_some() {
            return Err(ConfigError::Unavailable);
        }
        let window = web_sys::window().ok_or(ConfigError::Unavailable)?;
        let location = window
            .location()
            .origin()
            .map_err(|_| ConfigError::Unavailable)?;
        let origin = origin.to_string();
        if origin != location {
            return Err(ConfigError::InvalidOrigin);
        }
        Ok(Self {
            socket_base: format!(
                "ws{}/api/v1",
                origin.strip_prefix("http").expect("HTTP origin")
            ),
            base: format!("{origin}/api/v1"),
            timeout,
        })
    }

    pub async fn send(
        &self,
        request: &Request,
        max_bytes: Option<usize>,
    ) -> Result<Response, Failure> {
        let window = web_sys::window().ok_or_else(send_failed)?;
        let controller = AbortOnDrop(AbortController::new().map_err(|_| send_failed())?);
        let abort = controller.0.clone();
        let _deadline = gloo_timers::callback::Timeout::new(
            self.timeout.as_millis().min(i32::MAX as u128) as u32,
            move || abort.abort(),
        );
        let init = RequestInit::new();
        init.set_method(request.method);
        init.set_mode(RequestMode::SameOrigin);
        init.set_credentials(if request.browser_session {
            RequestCredentials::SameOrigin
        } else {
            RequestCredentials::Omit
        });
        init.set_redirect(RequestRedirect::Error);
        init.set_signal(Some(&controller.0.signal()));
        if let Some(body) = &request.body {
            init.set_body(&Uint8Array::from(body.as_slice()));
        }
        let outgoing = web_sys::Request::new_with_str_and_init(&request.url(&self.base), &init)
            .map_err(|_| send_failed())?;
        let headers = outgoing.headers();
        if request.body.is_some() {
            headers
                .set("Content-Type", "application/json")
                .map_err(|_| send_failed())?;
        }
        if let Some(credential) = &request.authorization {
            headers
                .set("Authorization", credential)
                .map_err(|_| send_failed())?;
        }
        if let Some(account) = request.account {
            headers
                .set("Canaveral-Account", &account.to_string())
                .map_err(|_| send_failed())?;
        }
        for (name, value) in &request.headers {
            headers.set(name, value).map_err(|_| send_failed())?;
        }
        let incoming = JsFuture::from(window.fetch_with_request(&outgoing))
            .await
            .map_err(|_| send_failed())?
            .dyn_into::<web_sys::Response>()
            .map_err(|_| send_failed())?;
        read(incoming, max_bytes).await
    }

    pub async fn upgrade(
        &self,
        request: &Request,
        protocol: &'static str,
        max_message_bytes: usize,
        _max_bytes: Option<usize>,
    ) -> Result<Upgrade, Failure> {
        // The browser supplies Origin and the cookie; it cannot attach SDK headers.
        if !request.browser_session || !request.headers.is_empty() || request.body.is_some() {
            return Err(failed(Error::InvalidRequest {
                reason:
                    "browser WebSockets require a cookie session and cannot send custom headers",
            }));
        }
        let protocols = Array::of1(&protocol.into());
        if let Some(account) = request.account {
            protocols.push(&format!("canaveral.account.{account}").into());
        }
        let url = request.url(&self.socket_base);
        let socket = HttpSocket::open(&url, &protocols, max_message_bytes).map_err(failed)?;
        within(self.timeout, poll_fn(|cx| socket.poll_open(cx)))
            .await
            .map_err(failed)?;
        if socket.socket.protocol() != protocol {
            return Err(failed(invalid_frame()));
        }
        Ok(Upgrade::Socket(Socket::Http(Box::new(socket))))
    }
}

fn failed(error: Error) -> Failure {
    Failure {
        status: None,
        retry_after: None,
        error,
    }
}

fn send_failed() -> Failure {
    failed(TransportError::ended().into())
}

struct AbortOnDrop(AbortController);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn read(incoming: web_sys::Response, max_bytes: Option<usize>) -> Result<Response, Failure> {
    let mut response = Response {
        status: incoming.status(),
        headers: incoming
            .headers()
            .entries()
            .into_iter()
            .filter_map(|pair| {
                let pair = pair.ok()?.dyn_into::<Array>().ok()?;
                Some((pair.get(0).as_string()?, pair.get(1).as_string()?))
            })
            .collect(),
        body: Vec::new(),
    };
    let status = response.status;
    let retry_after = response.header("retry-after").map(str::to_owned);
    let failure = |error| Failure {
        status: Some(status),
        retry_after: retry_after.clone(),
        error,
    };
    let Some(body) = incoming.body() else {
        return Ok(response);
    };
    let reader = body
        .get_reader()
        .unchecked_into::<ReadableStreamDefaultReader>();
    let unreadable = || failure(TransportError::ended().into());
    loop {
        let item = JsFuture::from(reader.read())
            .await
            .map_err(|_| unreadable())?;
        let field = |key| Reflect::get(&item, &JsValue::from_str(key)).map_err(|_| unreadable());
        if field("done")?.as_bool() == Some(true) {
            return Ok(response);
        }
        let bytes = field("value")?
            .dyn_into::<Uint8Array>()
            .map_err(|_| unreadable())?;
        let size = response.body.len().saturating_add(bytes.length() as usize);
        if let Some(limit) = max_bytes.filter(|limit| size > *limit) {
            return Err(failure(Error::ResponseTooLarge { limit }));
        }
        let previous = response.body.len();
        response.body.resize(size, 0);
        bytes.copy_to(&mut response.body[previous..]);
    }
}

const QUEUE_LIMIT: usize = 32;

#[derive(Default)]
struct Incoming {
    frames: VecDeque<Frame>,
    end: Option<Error>,
}

pub(crate) struct HttpSocket {
    socket: WebSocket,
    incoming: Rc<RefCell<Incoming>>,
    waker: Rc<AtomicWaker>,
    limit: usize,
    _opened: Closure<dyn FnMut(Event)>,
    _message: Closure<dyn FnMut(MessageEvent)>,
    _closed: Closure<dyn FnMut(CloseEvent)>,
}

impl HttpSocket {
    fn open(url: &str, protocols: &Array, limit: usize) -> Result<Self, Error> {
        let socket = WebSocket::new_with_str_sequence(url, protocols)
            .map_err(|_| TransportError::ended())?;
        socket.set_binary_type(BinaryType::Arraybuffer);
        let incoming = Rc::new(RefCell::new(Incoming::default()));
        let waker = Rc::new(AtomicWaker::new());

        let wake = waker.clone();
        let opened = Closure::<dyn FnMut(Event)>::new(move |_| wake.wake());
        socket.set_onopen(Some(opened.as_ref().unchecked_ref()));

        let state = incoming.clone();
        let wake = waker.clone();
        let receiving = socket.clone();
        let message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let mut queue = state.borrow_mut();
            if queue.end.is_some() {
                return;
            }
            let frame = if queue.frames.len() == QUEUE_LIMIT {
                // Browser WebSocket has no receive backpressure. Close so that
                // a resumable watch can continue at its last delivered cursor.
                Err(TransportError::ended().into())
            } else {
                read_frame(event.data(), limit)
            };
            match frame {
                Ok(frame) => queue.frames.push_back(frame),
                Err(error) => {
                    queue.end = Some(error);
                    let _ = receiving.close();
                }
            }
            drop(queue);
            wake.wake();
        });
        socket.set_onmessage(Some(message.as_ref().unchecked_ref()));

        let state = incoming.clone();
        let wake = waker.clone();
        let closed = Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
            state
                .borrow_mut()
                .end
                .get_or_insert_with(|| match event.code() {
                    // This covers failed HTTP upgrades too. The DOM exposes no
                    // HTTP response status or problem body for those failures.
                    1006 => TransportError::ended().into(),
                    1005 => Error::Closed { code: None },
                    code => Error::Closed { code: Some(code) },
                });
            wake.wake();
        });
        socket.set_onclose(Some(closed.as_ref().unchecked_ref()));

        Ok(Self {
            socket,
            incoming,
            waker,
            limit,
            _opened: opened,
            _message: message,
            _closed: closed,
        })
    }

    fn poll_open(&self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.waker.register(cx.waker());
        if let Some(error) = &self.incoming.borrow().end {
            return Poll::Ready(Err(error.clone()));
        }
        match self.socket.ready_state() {
            WebSocket::OPEN => Poll::Ready(Ok(())),
            _ => Poll::Pending,
        }
    }

    fn check_send(&self, bytes: usize) -> Result<(), Error> {
        if bytes > self.limit {
            return Err(Error::ResponseTooLarge { limit: self.limit });
        }
        if self.socket.ready_state() != WebSocket::OPEN
            || (self.socket.buffered_amount() as usize).saturating_add(bytes)
                > self.limit * QUEUE_LIMIT
        {
            return Err(TransportError::ended().into());
        }
        Ok(())
    }

    pub async fn send(&mut self, text: String) -> Result<(), Error> {
        self.check_send(text.len())?;
        self.socket
            .send_with_str(&text)
            .map_err(|_| TransportError::ended().into())
    }

    pub async fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), Error> {
        self.check_send(bytes.len())?;
        self.socket
            .send_with_u8_array(&bytes)
            .map_err(|_| TransportError::ended().into())
    }

    pub fn poll_receive(&mut self, cx: &mut Context<'_>) -> Poll<Result<Frame, Error>> {
        self.waker.register(cx.waker());
        let mut incoming = self.incoming.borrow_mut();
        if let Some(frame) = incoming.frames.pop_front() {
            return Poll::Ready(Ok(frame));
        }
        match &incoming.end {
            Some(error) => Poll::Ready(Err(error.clone())),
            None => Poll::Pending,
        }
    }
}

impl Drop for HttpSocket {
    fn drop(&mut self) {
        self.socket.set_onopen(None);
        self.socket.set_onmessage(None);
        self.socket.set_onclose(None);
        let _ = self.socket.close();
    }
}

fn read_frame(data: JsValue, limit: usize) -> Result<Frame, Error> {
    if let Some(text) = data.as_string() {
        if text.len() > limit {
            return Err(Error::ResponseTooLarge { limit });
        }
        return Ok(Frame::Text(text));
    }
    let buffer = data
        .dyn_into::<ArrayBuffer>()
        .map_err(|_| invalid_frame())?;
    let binary = Uint8Array::new(&buffer);
    if binary.length() as usize > limit {
        return Err(Error::ResponseTooLarge { limit });
    }
    Ok(Frame::Binary(binary.to_vec()))
}
