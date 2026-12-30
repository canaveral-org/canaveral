//! Whether a TCP route takes visitors, for every screen that shows one. How an
//! HTTPS route does is in the claim of its hostname.

use canaveral_sdk::types::{
    HostnameCertificateStatusState, HostnameState, HostnameStatus, IngressStatus,
    IngressStatusReason, IngressStatusState,
};

pub(crate) fn hostname_unsettled(status: &HostnameStatus) -> bool {
    matches!(
        status.state,
        HostnameState::Pending | HostnameState::Verified | HostnameState::Withdrawing
    ) || matches!(
        status.certificate.state,
        HostnameCertificateStatusState::Issuing
            | HostnameCertificateStatusState::Renewing
            | HostnameCertificateStatusState::Withdrawing
    )
}

pub(crate) fn publication_unsettled(status: &IngressStatus) -> bool {
    matches!(
        status.state,
        IngressStatusState::Pending | IngressStatusState::Withdrawing
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    Yes,
    /// It has as many connections as it may have.
    Full,
    No,
}

impl Open {
    /// Nothing is said of a state that this version does not know.
    pub fn of(status: &IngressStatus) -> Option<Self> {
        use IngressStatusReason::{NodeConnectionLimitExhausted, ProjectConnectionShareExhausted};
        match (&status.state, &status.reason) {
            // The API calls this serving too: the visitors it has can stay.
            (
                IngressStatusState::Serving,
                NodeConnectionLimitExhausted | ProjectConnectionShareExhausted,
            ) => Some(Self::Full),
            (IngressStatusState::Serving, _) => Some(Self::Yes),
            (IngressStatusState::Unknown(_), _) => None,
            _ => Some(Self::No),
        }
    }
}
