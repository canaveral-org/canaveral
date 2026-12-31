use crate::tunnel::Error;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, StatusCode, body::Bytes, header};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client as HyperClient, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;
use zeroize::Zeroizing;

const BASE: &str = "https://api.cloudflare.com/client/v4";
const MAX_REPLY: usize = 1024 * 1024;
const PAGE_SIZE: usize = 50;
const MAX_PAGES: usize = 20;

pub(super) struct Client {
    root: String,
    authorization: header::HeaderValue,
    http: HyperClient<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Envelope<T> {
    success: bool,
    #[serde(default, deserialize_with = "present_result")]
    result: Option<T>,
    result_info: Option<Page>,
}

// Distinguish an explicit JSON null (valid for an empty connection list)
// from an envelope which omitted its result.
fn present_result<'de, D, T>(value: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(value).map(Some)
}

#[derive(Deserialize)]
struct Page {
    total_pages: Option<usize>,
}

impl Client {
    pub(super) fn new(key: Zeroizing<String>) -> Result<Self, Error> {
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_native_roots(rustls::crypto::ring::default_provider())
            .map_err(|_| Error::Unavailable)?
            .https_only()
            .enable_http1()
            .build();
        Self::with_connector(BASE.to_owned(), key, connector)
    }

    #[cfg(test)]
    pub(super) fn fixture(root: String, key: Zeroizing<String>) -> Self {
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_native_roots(rustls::crypto::ring::default_provider())
            .unwrap()
            .https_or_http()
            .enable_http1()
            .build();
        Self::with_connector(root, key, connector).unwrap()
    }

    fn with_connector(
        root: String,
        key: Zeroizing<String>,
        connector: HttpsConnector<HttpConnector>,
    ) -> Result<Self, Error> {
        if key.is_empty() || key.len() > 8192 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(Error::KeyDenied);
        }
        let bearer = Zeroizing::new(format!("Bearer {}", key.as_str()));
        let mut authorization =
            header::HeaderValue::from_str(&bearer).map_err(|_| Error::KeyDenied)?;
        authorization.set_sensitive(true);
        Ok(Self {
            root,
            authorization,
            http: HyperClient::builder(TokioExecutor::new()).build(connector),
        })
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>, Error> {
        match self.request::<T>(Method::GET, path, None).await? {
            None => Ok(None),
            Some(envelope) => envelope.result.map(Some).ok_or(Error::BadReply),
        }
    }

    pub(super) async fn list<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, Error> {
        let mut rows = Vec::new();
        for page in 1..=MAX_PAGES {
            let path = format!("{path}&page={page}&per_page={PAGE_SIZE}");
            let reply: Envelope<Vec<T>> = self
                .request(Method::GET, &path, None)
                .await?
                .ok_or(Error::InvalidConfiguration)?;
            let mut chunk = reply.result.ok_or(Error::BadReply)?;
            let last = reply
                .result_info
                .and_then(|info| info.total_pages)
                .map_or(chunk.len() < PAGE_SIZE, |total| page >= total);
            rows.append(&mut chunk);
            if last {
                return Ok(rows);
            }
        }
        Err(Error::BadReply)
    }

    pub(super) async fn expect<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T, Error> {
        self.request(method, path, body)
            .await?
            .ok_or(Error::InvalidConfiguration)?
            .result
            .ok_or(Error::BadReply)
    }

    pub(super) async fn delete(&self, path: &str) -> Result<(), Error> {
        self.request::<Value>(Method::DELETE, path, None).await?;
        Ok(())
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Option<Envelope<T>>, Error> {
        let request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.root))
            .header(header::AUTHORIZATION, self.authorization.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(body.map_or_else(Bytes::new, |value| {
                Bytes::from(value.to_string())
            })))
            .map_err(|_| Error::InvalidConfiguration)?;
        tokio::time::timeout(Duration::from_secs(10), async {
            let response = self
                .http
                .request(request)
                .await
                .map_err(|_| Error::Unavailable)?;
            let status = response.status();
            match status {
                StatusCode::NOT_FOUND => return Ok(None),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Error::KeyDenied),
                StatusCode::TOO_MANY_REQUESTS => {
                    let seconds = response
                        .headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<u64>().ok())
                        .unwrap_or(60);
                    return Err(Error::RateLimited(Duration::from_secs(
                        seconds.clamp(1, canaveral_domain::tunnel::MAX_PROVIDER_RETRY_SECONDS),
                    )));
                }
                _ if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
                    return Err(Error::Unavailable);
                }
                _ if status.is_client_error() => return Err(Error::InvalidConfiguration),
                _ if !status.is_success() => return Err(Error::BadReply),
                _ => {}
            }
            // Bodies and error messages may reflect credentials. Return only
            // our closed set of reasons and never format a provider response.
            let bytes = Limited::new(response.into_body(), MAX_REPLY)
                .collect()
                .await
                .map_err(|_| Error::BadReply)?
                .to_bytes();
            let reply: Envelope<T> = serde_json::from_slice(&bytes).map_err(|_| Error::BadReply)?;
            if !reply.success {
                return Err(Error::BadReply);
            }
            Ok(Some(reply))
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
}
