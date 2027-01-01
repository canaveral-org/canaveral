#![cfg(unix)]
#![forbid(unsafe_code)]
#![warn(unreachable_pub)]
// See `main.rs`: a daemon must outlive its log.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

//! HTTP control plane and local host supervision for Canaveral.

use canaveral_domain_access as access;
pub mod acme;
mod api;
mod auth;
mod capability_store;
#[doc(hidden)]
pub mod client_history;
#[doc(hidden)]
pub mod client_stream;
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
#[path = "config/compose.rs"]
pub mod compose;
#[cfg(not(any(test, feature = "testing")))]
#[allow(
    dead_code,
    unreachable_pub,
    reason = "public only for the integration tests"
)]
#[path = "config/compose.rs"]
mod compose;
pub mod compute;
mod console;
pub mod container_output;
pub mod control_features;
pub mod control_membership;
#[doc(hidden)]
pub mod private_file;
pub use control_membership::{ControlDomainEffect, ControlMembershipRequest, MembershipRefusal};
pub mod control_proof;
pub mod control_renewal;
mod cursor;
use access::remote as capability_channel;
/// The targets of nodes that connect to this one, for the daemon's program.
#[doc(hidden)]
pub mod capability_lines {
    pub use crate::access::{
        Answer, Ask, CarriedConnector, CarriedTargets, Carrier, DISPLAY_FRAME_BYTES, Job,
        contract_error,
    };
}

mod diagnostics;
#[doc(hidden)]
pub mod ephemeral_scheduler;
mod host;
pub mod ingress;
mod limits;
#[doc(hidden)]
pub mod metrics;
#[doc(hidden)]
pub mod node_system;
pub mod openapi;
// The local reconciler and the workload driver it steps are public only to
// the integration tests, through the `testing` feature.
#[cfg(feature = "testing")]
pub mod reconcile;
#[cfg(not(feature = "testing"))]
#[allow(
    dead_code,
    unreachable_pub,
    unused_imports,
    reason = "public only for the integration tests"
)]
mod reconcile;
// The Linux control host runs detached volume work through NodeIdentity.
// Only tests can drive individual storage steps directly.
#[cfg(feature = "testing")]
#[path = "config/storage.rs"]
pub mod storage_compose;
#[cfg(not(feature = "testing"))]
#[allow(
    dead_code,
    unreachable_pub,
    unused_imports,
    reason = "public only for the integration tests"
)]
#[path = "config/storage.rs"]
mod storage_compose;
#[cfg(feature = "testing")]
pub mod storage_host;
#[cfg(not(feature = "testing"))]
#[allow(
    dead_code,
    unreachable_pub,
    unused_imports,
    reason = "public only for the integration tests"
)]
mod storage_host;
#[doc(hidden)]
pub use storage_host::member as member_volumes;
mod secret_custody;
#[doc(hidden)]
pub mod software;
mod transport;
pub mod tunnel;

mod unknown_callers;
mod watch;
#[cfg(feature = "testing")]
pub mod workload_host;
#[cfg(not(feature = "testing"))]
#[allow(
    dead_code,
    unreachable_pub,
    unused_imports,
    reason = "public only for the integration tests"
)]
mod workload_host;

pub use access::{
    AgentConnection, CapabilityCall, CapabilityFuture, CapabilityHop, CapabilityProvider,
    CapabilityResult, DisplayImage, DisplayStream, FileTransferRoute, HostCapabilityProvider,
    LifecycleAttempt, LifecycleAuthority, LifecycleDriver, LifecycleObservation,
    LifecycleOperation, LifecyclePower, LifecycleProvider, LifecycleSequence, LifecycleStatus,
    NetworkEvent, NetworkHandle, NetworkOperation, ProviderBindings, RfbEndpoint, RfbProvider,
    RfbSocket, SshBinding, SshCredential, SshEndpoint, SshHostKey, SshKey, SshProjectSecret,
    SshProvider, SshSecretResolver, SshSocket, SshTransports, SshUnresolved, TargetAdvertisement,
    TargetConnector,
};
pub use api::{
    ApiConfig, ApiPorts, CapabilityPorts, HostnameTxtResolver, ImageInspection, ImageRegistry,
    TxtLookup, build, machine_router,
};

pub use diagnostics::{
    CONTAINER_RENEWAL_DISABLED, CONTAINER_RENEWAL_REQUIRES_REPLICATION, ControlSetReport,
    Diagnostics, UnconfirmedMember, container_renewal_problem, renewal_problem_message,
};
pub use host::{
    Bootstrap, CONTROL_CHANGE_FEATURE, EXECUTOR_FEATURES_FILE, LossBootstrap, NodeIdentity,
    executor_features_beside, host_inventory, initialise, initialise_durable,
    initialise_durable_with_loss_policy, inventory,
};
pub use limits::Limits;
pub use secret_custody::{Sealing, SecretCustody, SecretIntent};
pub use transport::{BoundListener, ListenConfig, serve_ports};
pub use watch::ChangeSignal;

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use canaveral_domain::{ErrorCode, Problem, StoreError, Timestamp};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug)]
pub(crate) struct ApiError(
    ErrorCode,
    /// Seconds before the next attempt, when they are not the code's own.
    Option<u32>,
);

type ApiResult<T> = Result<T, ApiError>;

impl From<ErrorCode> for ApiError {
    fn from(code: ErrorCode) -> Self {
        Self(code, None)
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Corrupt => ErrorCode::Internal,
            StoreError::Unavailable => ErrorCode::Unavailable,
            StoreError::LossRetentionFull => ErrorCode::LossRetentionFull,
        }
        .into()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let detail = (self.0 == ErrorCode::ControlMembershipRequired).then(|| {
            "Remove the learner from the control set first. For a voter, change its role through a control-set transition.".into()
        });
        self.problem_response(detail)
    }
}

impl ApiError {
    fn retry_after(code: ErrorCode, seconds: u32) -> Self {
        Self(code, Some(seconds))
    }

    fn with_detail(self, detail: String) -> Response {
        self.problem_response(Some(detail))
    }

    fn problem_response(self, detail: Option<String>) -> Response {
        #[derive(serde::Serialize)]
        struct Body {
            #[serde(flatten)]
            problem: Problem,
            #[serde(skip_serializing_if = "Option::is_none")]
            detail: Option<String>,
        }
        let problem = Problem::from(self.0);
        let status = StatusCode::from_u16(problem.status).expect("fixed error status");
        let mut response = (status, Json(Body { problem, detail })).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        match self.0 {
            ErrorCode::RateLimited | ErrorCode::LossRetentionFull => {
                headers.insert(header::RETRY_AFTER, HeaderValue::from(self.1.unwrap_or(60)));
            }
            ErrorCode::CapabilityBusy
            | ErrorCode::LeaseKeyClaimRaced
            | ErrorCode::ClientConnectionLimit => {
                headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            }
            ErrorCode::HostnameVerificationLimited => {
                headers.insert(
                    header::RETRY_AFTER,
                    HeaderValue::from(canaveral_domain::HOSTNAME_FAILED_PROOF_INTERVAL),
                );
            }
            _ => {}
        }
        response
    }
}

fn now() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
