//! How requests reach the API. No other module knows how bytes travel, so a
//! transport can be added here without touching an operation.

#[cfg(target_arch = "wasm32")]
#[path = "transport/browser.rs"]
mod http;
#[cfg(not(target_arch = "wasm32"))]
mod http;
#[cfg(not(target_arch = "wasm32"))]
mod machine;

#[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
use crate::testing::{FakeApi, FakeSocket};
use crate::{ApiOrigin, ConfigError, Error, InvalidResponseError, MachineKeys};
use std::{
    task::{Context, Poll},
    time::Duration,
};
use url::form_urlencoded;
use zeroize::Zeroizing;

/// A request below `/api/v1`, complete and ready to be sent again.
pub(crate) struct Request {
    /// Only the fake API selects its answer by it.
    #[cfg_attr(
        any(target_arch = "wasm32", not(feature = "testing")),
        allow(dead_code, reason = "only tests use it")
    )]
    pub operation_id: &'static str,
    pub method: &'static str,
    pub path: String,
    pub query: Vec<(&'static str, String)>,
    pub headers: Vec<(&'static str, String)>,
    pub authorization: Option<Zeroizing<String>>,
    #[cfg(target_arch = "wasm32")]
    pub browser_session: bool,
    /// The only account that the browser's session may be of.
    #[cfg(target_arch = "wasm32")]
    pub account: Option<uuid::Uuid>,
    pub client_device: Option<Zeroizing<String>>,
    pub body: Option<Zeroizing<Vec<u8>>>,
}

impl Request {
    fn url(&self, base: &str) -> String {
        let mut url = format!("{base}{}", self.path);
        if !self.query.is_empty() {
            url.push('?');
            url.push_str(
                &form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(&self.query)
                    .finish(),
            );
        }
        url
    }
}

pub(crate) struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let matches = |(candidate, _): &&(String, String)| candidate.eq_ignore_ascii_case(name);
        self.headers
            .iter()
            .find(matches)
            .map(|(_, value)| value.as_str())
    }
}

/// No complete response arrived.
pub(crate) struct Failure {
    /// The status, if the failure came after the response headers.
    pub status: Option<u16>,
    pub retry_after: Option<String>,
    pub error: Error,
}

pub(crate) enum Upgrade {
    Socket(Socket),
    #[cfg(not(target_arch = "wasm32"))]
    Refused(Response),
}

pub(crate) enum Transport {
    Http(http::Http),
    #[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
    Fake(FakeApi),
}

impl Transport {
    pub(crate) fn http(
        origin: &ApiOrigin,
        ca_certificate: Option<&[u8]>,
        machine: Option<&MachineKeys>,
        timeout: Duration,
    ) -> Result<Self, ConfigError> {
        http::Http::new(origin, ca_certificate, machine, timeout).map(Self::Http)
    }

    pub(crate) async fn send(
        &self,
        request: &Request,
        max_bytes: Option<usize>,
    ) -> Result<Response, Failure> {
        match self {
            Self::Http(http) => http.send(request, max_bytes).await,
            #[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
            Self::Fake(api) => api.send(request, max_bytes).await,
        }
    }

    /// Open a WebSocket. An API that refuses the upgrade answers in HTTP.
    pub(crate) async fn upgrade(
        &self,
        request: &Request,
        protocol: &'static str,
        max_message_bytes: usize,
        max_bytes: Option<usize>,
    ) -> Result<Upgrade, Failure> {
        match self {
            Self::Http(http) => {
                http.upgrade(request, protocol, max_message_bytes, max_bytes)
                    .await
            }
            #[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
            Self::Fake(api) => api.upgrade(request, max_message_bytes, max_bytes).await,
        }
    }
}

/// A frame that does not match the contract of its stream.
pub(crate) fn invalid_frame() -> Error {
    InvalidResponseError {
        status: 101,
        retry_after: None,
    }
    .into()
}

pub(crate) enum Frame {
    Text(String),
    Binary(Vec<u8>),
}

/// An open WebSocket. Dropping it closes the connection.
pub(crate) enum Socket {
    Http(Box<http::HttpSocket>),
    #[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
    Fake(FakeSocket),
}

impl Socket {
    pub(crate) async fn send(&mut self, text: String) -> Result<(), Error> {
        match self {
            Self::Http(socket) => socket.send(text).await,
            #[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
            Self::Fake(socket) => socket.send(text),
        }
    }

    /// Send one binary frame.
    pub(crate) async fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), Error> {
        match self {
            Self::Http(socket) => socket.send_binary(bytes).await,
            #[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
            Self::Fake(socket) => socket.send_binary(bytes),
        }
    }

    pub(crate) async fn receive(&mut self) -> Result<Frame, Error> {
        std::future::poll_fn(|context| self.poll_receive(context)).await
    }

    /// The next frame, for a reader that is itself polled.
    pub(crate) fn poll_receive(&mut self, context: &mut Context<'_>) -> Poll<Result<Frame, Error>> {
        match self {
            Self::Http(socket) => socket.poll_receive(context),
            #[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
            Self::Fake(socket) => socket.poll_receive(context),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_url_keeps_each_query_value_in_its_own_parameter() {
        let request = Request {
            operation_id: "watchResources",
            method: "GET",
            path: "/watch".into(),
            query: vec![("scope", "project".into()), ("cursor", "a&b=+/% #".into())],
            headers: Vec::new(),
            authorization: None,
            #[cfg(target_arch = "wasm32")]
            browser_session: false,
            #[cfg(target_arch = "wasm32")]
            account: None,
            client_device: None,
            body: None,
        };
        let url = url::Url::parse(&request.url("wss://example.test/api/v1")).unwrap();
        assert_eq!(url.path(), "/api/v1/watch");
        assert_eq!(
            url.query_pairs().into_owned().collect::<Vec<_>>(),
            vec![
                ("scope".into(), "project".into()),
                ("cursor".into(), "a&b=+/% #".into())
            ],
        );
        assert!(url.fragment().is_none());
    }
}
