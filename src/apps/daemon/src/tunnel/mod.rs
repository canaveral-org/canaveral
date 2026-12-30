//! Provider operations and the node-side connector for managed hostname ingress.

use std::{fmt, future::Future, path::PathBuf, time::Duration};
use uuid::Uuid;
use zeroize::Zeroizing;

pub mod cloudflare;
#[cfg(any(target_os = "linux", test))]
pub mod connector;
pub mod credentials;
pub mod reconcile;

/// The caller commits a random intent before the first provider call and keeps
/// it until deletion is confirmed. An ID, once learned, must be remembered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Intent {
    pub nonce: Uuid,
    pub id: Option<String>,
}

/// A socket name shared by the provider configuration and each eligible node.
/// A new claim generation uses a new socket, so stale routes cannot reach it.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]

pub struct Origin(Uuid);

impl Origin {
    pub fn new(id: Uuid) -> Option<Self> {
        (!id.is_nil()).then_some(Self(id))
    }

    pub fn path(&self) -> PathBuf {
        PathBuf::from("/run/canaveral-tunnel")
            .join("origin")
            .join(self.filename())
    }

    pub(crate) fn filename(&self) -> String {
        format!("{}.sock", self.0.simple())
    }
}

pub struct Route {
    pub hostname: String,
    pub origin: Origin,
}

/// The bearer credential for one tunnel. Only the connector needs its bytes.
pub struct ConnectorToken(Zeroizing<String>);

impl ConnectorToken {
    pub fn new(value: Zeroizing<String>) -> Result<Self, Error> {
        if value.is_empty() || value.len() > 8192 || !value.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::BadReply);
        }
        Ok(Self(value))
    }

    pub fn as_secret_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    KeyDenied,
    InvalidConfiguration,
    ForeignTunnel,
    HostnameOccupied,
    RecordChanged,
    MissingTunnel,
    ConnectionsRemain,
    RateLimited(Duration),
    Unavailable,
    BadReply,
}

impl Error {
    pub fn retry_after(self) -> Option<Duration> {
        match self {
            Self::RateLimited(delay) => Some(delay),
            Self::Unavailable | Self::BadReply | Self::ConnectionsRemain => {
                Some(Duration::from_secs(5))
            }
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::KeyDenied => "Replace the provider key or grant tunnel and DNS access.",
            Self::InvalidConfiguration => "Check the provider account, zone and hostname settings.",
            Self::ForeignTunnel => {
                "Check tunnel ownership in the provider account before retrying."
            }
            Self::HostnameOccupied => {
                "An existing DNS record uses this hostname. Remove it or choose another name."
            }
            Self::RecordChanged => "Check the changed DNS record at the provider before retrying.",
            Self::MissingTunnel => {
                "The managed tunnel is missing. Restore it or request a new tunnel."
            }
            Self::ConnectionsRemain => "Waiting for the managed tunnel's connectors to disconnect.",
            Self::RateLimited(_) => "Waiting for the provider's rate limit to clear.",
            Self::Unavailable => "Waiting for the provider to answer.",
            Self::BadReply => "Waiting for a usable reply from the provider.",
        })
    }
}

impl std::error::Error for Error {}

/// One writer reconciles a complete desired route list for each managed
/// tunnel. Successful removal means absence was checked at the provider.
pub trait Provider: Send + Sync {
    fn check_key(&self) -> impl Future<Output = Result<(), Error>> + Send;
    fn ensure_tunnel(&self, intent: &Intent) -> impl Future<Output = Result<String, Error>> + Send;
    fn token(&self, tunnel: &Intent) -> impl Future<Output = Result<ConnectorToken, Error>> + Send;
    /// Change the credential and disconnect any replicas using the earlier one.
    fn rotate_token(
        &self,
        tunnel: &Intent,
        secret: &[u8; 32],
    ) -> impl Future<Output = Result<ConnectorToken, Error>> + Send;
    fn set_routes(
        &self,
        tunnel: &Intent,
        routes: &[Route],
    ) -> impl Future<Output = Result<(), Error>> + Send;
    fn ensure_dns(
        &self,
        tunnel: &Intent,
        record: &Intent,
        hostname: &str,
    ) -> impl Future<Output = Result<String, Error>> + Send;
    /// Look up the exact name and verify ownership without creating a record.
    fn find_dns(
        &self,
        tunnel: &Intent,
        record: &Intent,
        hostname: &str,
    ) -> impl Future<Output = Result<Option<String>, Error>> + Send;
    fn remove_dns(
        &self,
        tunnel: &Intent,
        record: &Intent,
        hostname: &str,
    ) -> impl Future<Output = Result<(), Error>> + Send;
    fn has_connections(&self, tunnel: &Intent) -> impl Future<Output = Result<bool, Error>> + Send;
    /// Clear stale connection entries only after the assigned connectors have
    /// stopped or have been fenced and cannot reconnect with this credential.
    fn disconnect(&self, tunnel: &Intent) -> impl Future<Output = Result<(), Error>> + Send;
    /// Call after fenced/stopped connector assignments, and after DNS cleanup.
    fn remove_tunnel(&self, tunnel: &Intent) -> impl Future<Output = Result<(), Error>> + Send;
}
