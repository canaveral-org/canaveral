// Only the macOS check of access control lists on stored credentials calls C.
#![deny(unsafe_code)]
#![doc = include_str!("../README.md")]

mod backoff;
#[path = "access/capability.rs"]
mod capability;
mod client;
#[path = "access/client_device.rs"]
mod client_device;
#[path = "access/credentials.rs"]
mod credentials;
mod decode;
mod error;
mod error_code;
mod generated;
mod generated_support;
#[path = "networking/hostname.rs"]
mod hostname;
#[path = "cluster/join.rs"]
mod join;
#[path = "access/link.rs"]
mod link;
#[cfg(all(not(target_arch = "wasm32"), feature = "local-port"))]
#[path = "networking/local_port.rs"]
mod local_port;
#[path = "access/machine_keys.rs"]
mod machine_keys;
mod mutation;
#[path = "networking/network.rs"]
mod network;
mod operations;
mod pages;
#[path = "access/secret.rs"]
mod secret;
#[cfg(all(not(target_arch = "wasm32"), feature = "stack"))]
#[path = "compute/stack.rs"]
pub mod stack;
#[cfg(all(unix, feature = "stored-credentials"))]
#[path = "access/stored/mod.rs"]
pub mod stored;
mod stream;
#[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
pub mod testing;
mod transport;
#[path = "networking/tunnel.rs"]
mod tunnel;
mod watch;

pub use capability::{
    ByteRange, CapabilityCall, CapabilityConnection, CapabilitySession, CommandStatus,
    DisplayFrame, TerminalOutput,
};
pub use client::{ApiOrigin, ApiResponse, Body, Call, CanaveralClient, ClientOptions, ConfigError};
pub use client_device::ClientDeviceCredential;
pub use credentials::{
    CredentialError, CredentialKind, Credentials, generate_credential, setup_account_id,
};
pub use decode::Decoded;
pub use error::{
    ApiError, CertificateProblem, Error, InvalidResponseError, Problem, TransportError,
};
pub use error_code::ErrorCode;
pub use generated::options::*;
/// The wire types of the API, generated from its contract.
pub use generated::types;
pub use hostname::explain_hostname;
pub use join::{ControlAuthority, JoinMaterial, JoinStringError, compose_join_string};
pub use link::{ConnectionLink, LinkError};
#[cfg(all(not(target_arch = "wasm32"), feature = "local-port"))]
pub use local_port::{
    LocalPort, LocalPortError, LocalPortEvent, ServicePortAddress, TargetPortAddress,
};
pub use machine_keys::MachineKeys;
pub use mutation::{
    UncertainMutationError, UncertainReason, establishes_outcome, refused_before_change,
};
pub use network::{MAX_FRAME_BYTES, NetworkListener, NetworkStream};
#[cfg(all(not(target_arch = "wasm32"), feature = "testing"))]
#[doc(hidden)]
pub use operations::sample_id;
pub use operations::{Route, routes};
pub use pages::{Collected, Page, collect_pages, pages};
pub use secret::Secret;
pub use stream::EventStream;
pub use url::Url;
pub use uuid::Uuid;
pub use watch::{WatchEvent, WatchKind, WatchMessage, WatchScope, WatchSubject};
