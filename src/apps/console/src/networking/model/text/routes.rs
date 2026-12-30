//! What the Routes screens say: the routes of a project, one of them, the
//! hostname claim of an HTTPS route and the publication of a TCP one.

use canaveral_sdk::types::{
    HostnameCertificateStatusState, HostnameState, HostnameStatus, HostnameVerificationResult, Id,
    IngressStatus, IngressStatusReason, IngressStatusState, PermanentRouteConfigAudience,
    PermanentRouteConfigBackend, PermanentRouteConfigListener, PermanentState, RouteResource,
};

use super::{nodes::Names, permanent};
use crate::model::{databases::ServiceName, format, ingress::Open, look::Tone, specs};

pub const LIST: &str = "Routes";
pub const LOADING: &str = "Loading routes…";
pub const EMPTY: &str = "This project has no route.";
pub const NEW: &str = "New route";
pub const NEW_INTRO: &str = "A route takes traffic for an HTTPS hostname or a TCP port and sends it to a service or an ephemeral request of the project.";
pub const NEW_JSON_TITLE: &str = "New route from JSON";
pub const EDIT_TITLE: &str = "Edit route";
pub const EDIT_INTRO: &str = "What this form does not show stays as it is.";
pub const EDIT_JSON_TITLE: &str = "Edit route as JSON";
pub const DELETE_TITLE: &str = "Delete route";
pub const DELETE_INTRO: &str = "The route is marked for deletion. The installation removes it once its hostname claim or publication is withdrawn.";
pub const DELETE_LOST: &str = "The address and its routing settings.";
pub const DELETE_KEPT: &str = "The project, its services and their data.";

pub const LISTENER: &str = "Listens on";
pub const HTTPS: &str = "HTTPS, on a hostname";
pub const TCP: &str = "TCP, on a port";
pub const ADDRESS: &str = "Hostname (HTTPS) or port (TCP)";
pub const BACKEND: &str = "Sends to";
pub const SERVICE: &str = "A service";
pub const ENVIRONMENT: &str = "An ephemeral request";
pub const TARGET: &str = "Name of the service, or ID of the ephemeral request";
pub const PORT: &str = "Port: a service's port name, or a port number";
pub const AUDIENCE: &str = "Audience";

pub const DETAILS_SECTION: &str = "Details";
pub const SETTINGS_SECTION: &str = "Settings";
pub const ROUTE_LOADING: &str = "Loading the route…";
pub const ROUTE_MISSING: &str = "There is no address to show.";

pub const HOSTNAME_SECTION: &str = "Hostname";
pub const HOSTNAME_LOADING: &str = "Loading the hostname claim…";
pub const NO_HOSTNAME: &str = "No hostname is claimed for this route.";
pub const CLAIM: &str = "Claim hostname";
pub const CLAIM_TITLE: &str = "Claim the hostname";
pub const CLAIM_INTRO: &str = "This claims the route's exact hostname for the project. Name the ingress machines that serve it; each needs the shared web ports reserved.";
pub const NODES: &str = "Serving machine IDs, separated by commas";
pub const VERIFY: &str = "Check now";
pub const VERIFY_TITLE: &str = "Verify the hostname";
pub const VERIFY_INTRO: &str =
    "The installation looks up the TXT record and keeps what it finds. Add the record first.";
pub const WITHDRAW_HOSTNAME: &str = "Withdraw hostname";
pub const WITHDRAW_HOSTNAME_TITLE: &str = "Withdraw the hostname claim";
pub const WITHDRAW_HOSTNAME_INTRO: &str =
    "The project stops holding the hostname. Another project may then claim it.";
pub const WITHDRAW_KEPT: &str = "The route and its service stay.";
pub const WITHDRAW: &str = "Withdraw";

pub const PUBLICATION_SECTION: &str = "Publication";
pub const PUBLICATION_LOADING: &str = "Loading the publication…";
pub const NO_PUBLICATION: &str = "This route has no published port.";
pub const PUBLISH: &str = "Publish";
pub const PUBLISH_TITLE: &str = "Publish the TCP port";
pub const PUBLISH_INTRO: &str = "This reserves the route's port on the addresses given. Each address must be delegated to the project on its machine.";
pub const BINDS: &str = "Binds: machine ID@address, separated by commas";
pub const WITHDRAW_PUBLICATION: &str = "Withdraw publication";
pub const WITHDRAW_PUBLICATION_TITLE: &str = "Withdraw the publication";
pub const WITHDRAW_PUBLICATION_INTRO: &str =
    "The installation stops listening on the port once the connections have closed.";

pub const HOSTNAME: &str = "Hostname";
pub const CLAIM_STATE: &str = "Claim";
pub const TXT_NAME: &str = "TXT record";
pub const TXT_VALUE: &str = "TXT value";
pub const VERIFICATION: &str = "Verification";
pub const CERTIFICATE: &str = "Certificate";
pub const SERVING_NODES: &str = "Serving machines";
pub const READY_NODES: &str = "Ready machines";
pub const VERIFYING_NODE: &str = "Verifying machine";
pub const PORT_LABEL: &str = "Port";
pub const REASON: &str = "Reason";
pub const CLAIM_GENERATION: &str = "Claim generation";
pub const NOT_YET: &str = "Not yet";
pub const NONE: &str = "None";

pub fn audience(audience: &PermanentRouteConfigAudience) -> String {
    match audience {
        PermanentRouteConfigAudience::Public => "Anyone".into(),
        PermanentRouteConfigAudience::ProjectMembers => "Members of the project".into(),
        PermanentRouteConfigAudience::MeshOnly => "Only the installation's mesh".into(),
        PermanentRouteConfigAudience::Unknown(other) => format!("Other ({other})"),
    }
}

pub fn audience_options() -> Vec<(String, String)> {
    specs::AUDIENCES
        .iter()
        .map(|option| (format!("audience-{}", option.as_str()), audience(option)))
        .collect()
}

pub fn listener(route: &RouteResource) -> String {
    match &route.spec.workload.config.listener {
        PermanentRouteConfigListener::Https(https) => format!("HTTPS {}", https.hostname),
        PermanentRouteConfigListener::Tcp(tcp) => format!("TCP port {}", tcp.port),
    }
}

/// Where a route sends, with the names of the project's `services`.
pub fn backend(route: &RouteResource, services: &Names) -> String {
    match &route.spec.workload.config.backend {
        PermanentRouteConfigBackend::Service(service) => {
            format!("{}, port {}", services.of(service.service_id), service.port)
        }
        PermanentRouteConfigBackend::Environment(environment) => format!(
            "ephemeral request {}, port {}",
            environment.request_id, environment.port
        ),
    }
}

/// Whether the route listens on a hostname rather than a TCP port.
pub fn is_https(route: &RouteResource) -> bool {
    matches!(
        route.spec.workload.config.listener,
        PermanentRouteConfigListener::Https(_)
    )
}

fn publication_state(status: &IngressStatus) -> String {
    if Open::of(status) == Some(Open::Full) {
        return "full, new visitors are refused".into();
    }
    match &status.state {
        IngressStatusState::Inert => "not published".into(),
        IngressStatusState::Pending => "publication pending".into(),
        IngressStatusState::Serving => "serving".into(),
        IngressStatusState::Withdrawing => "being withdrawn".into(),
        IngressStatusState::Unknown(other) => format!("publication in another state ({other})"),
    }
}

fn publication_reason(reason: &IngressStatusReason) -> String {
    use IngressStatusReason::*;
    let text = match reason {
        PublicationRequired => "it has to be published",
        ListenerPending => "the listener is being set up",
        BackendUnresolved => "what it leads to is not known yet",
        NoReadyReplica => "no copy of what it leads to is ready",
        NodeUnavailable => "a machine is unavailable",
        NodeBindingWithdrawn => "a machine's binding was withdrawn",
        BindAddressRevoked => "an address was revoked",
        DelegationRevoked => "the port's delegation was revoked",
        WithdrawalPending => "its withdrawal is pending",
        Serving => "it serves",
        ProjectConnectionShareExhausted => "the project's share of connections is used up",
        NodeConnectionLimitExhausted => "the machine's connections are used up",
        ConnectionSharePending => "its share of connections is pending",
        DescriptorLimitInsufficient => "the machine cannot open enough connections",
        ListenerAddressInUse => "the address is in use on the machine",
        Unknown(other) => return format!("a reason this Console does not know ({other})"),
    };
    text.into()
}

/// Said where how a route does could not be read.
pub const STATE_UNREAD: &str = "Could not be checked";
/// Instead of where a route leads, when that is gone.
pub const NO_SERVICE: &str = "No service";
/// Where a route leads whose service has no port of that name.
pub const NO_PORT: &str = "No such port";
/// How a route does whose service is gone.
pub const SERVICE_GONE: &str = "Its service no longer exists";

/// The address that people use, and what to say below it. A port has no name of
/// its own, so it goes by the one of its route, as on the canvas.
pub fn address(route: &RouteResource) -> (String, String) {
    let name = route.spec.name.clone();
    match &route.spec.workload.config.listener {
        PermanentRouteConfigListener::Https(https) => (https.hostname.clone(), name),
        PermanentRouteConfigListener::Tcp(_) => (name, listener(route)),
    }
}

pub fn destination(service: &str, port: &str) -> String {
    format!("to {service}, {port}")
}

/// Where a route leads and at which port, for its card, or which of the two is
/// gone. `services` are those of the project, once they are read.
pub fn leads_to(
    route: &RouteResource,
    services: Option<&[ServiceName]>,
) -> Result<(String, String), &'static str> {
    let service = match &route.spec.workload.config.backend {
        PermanentRouteConfigBackend::Service(service) => service,
        PermanentRouteConfigBackend::Environment(environment) => {
            return Ok((ON_LOAN.into(), format!("port {}", environment.port)));
        }
    };
    let name = match services {
        None => "A service".into(),
        Some(services) => {
            let mut services = services.iter();
            let known = services.find(|known| known.id == service.service_id);
            let known = known.ok_or(NO_SERVICE)?;
            if known.lacks_port(&service.port) {
                return Err(NO_PORT);
            }
            known.name.clone()
        }
    };
    Ok((name, format!("port {}", service.port)))
}

/// Something that was borrowed for a while, which has no name.
const ON_LOAN: &str = "Something on loan";

pub fn on_loan(port: u64) -> String {
    format!("{ON_LOAN}, port {port}")
}

pub fn open(route: &RouteResource) -> String {
    format!("Open route {}", route.spec.name)
}

pub fn detail_title(route: &RouteResource) -> String {
    let (name, detail) = address(route);
    if is_https(route) {
        name
    } else {
        detail
    }
}

pub fn standing(
    route: &RouteResource,
    hostname: Option<&HostnameStatus>,
    publication: Option<&IngressStatus>,
) -> (Tone, String) {
    if route.state == PermanentState::Deleting {
        return (Tone::Busy, permanent::state(&route.state));
    }
    if let Some(hostname) = hostname {
        return match (&hostname.state, &hostname.certificate.state) {
            (HostnameState::Pending, _) => (Tone::Busy, "Waiting for the DNS record".into()),
            (
                _,
                HostnameCertificateStatusState::Failed | HostnameCertificateStatusState::Expired,
            ) => (Tone::Warning, "The certificate needs attention".into()),
            (HostnameState::Active, _) => (Tone::Active, "Works".into()),
            (HostnameState::Verified, _) => (Tone::Busy, "DNS record checked".into()),
            (state, _) => (Tone::Idle, hostname_state(state)),
        };
    }
    if let Some(publication) = publication {
        let tone = if Open::of(publication) == Some(Open::Full) {
            Tone::Warning
        } else if publication.state == IngressStatusState::Serving {
            Tone::Active
        } else {
            Tone::Idle
        };
        return (tone, capitalized_publication(publication));
    }
    (Tone::Idle, permanent::state(&route.state))
}

pub fn technical(route: &RouteResource, services: &Names) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("Name", route.spec.name.clone()),
        (LISTENER, listener(route)),
        (BACKEND, backend(route, services)),
        (permanent::VERSION, route.version.to_string()),
        (permanent::GENERATION, route.generation.to_string()),
        (permanent::ID, route.id.to_string()),
    ];
    if !route.conditions.is_empty() {
        fields.push((
            permanent::CONDITIONS,
            permanent::conditions(&route.conditions),
        ));
    }
    fields.extend(permanent::management(
        &route.managed_by,
        route.drift.as_ref(),
    ));
    fields
}

fn hostname_state(state: &HostnameState) -> String {
    match state {
        HostnameState::Pending => "Pending: waiting for its proof".into(),
        HostnameState::Verified => "Verified".into(),
        HostnameState::Active => "Active".into(),
        HostnameState::Withdrawing => "Being withdrawn".into(),
        HostnameState::Released => "Released".into(),
        HostnameState::Unknown(other) => format!("Other state ({other})"),
    }
}

fn verification(result: &HostnameVerificationResult) -> String {
    use HostnameVerificationResult::*;
    let text = match result {
        Matched => "the record matched",
        TokenMissing => "the record was not found, or its value differs",
        LookupFailed => "the lookup failed",
        LookupTimedOut => "the lookup timed out",
        AnswerLimitExceeded => "the answer was too large",
        InvalidAnswer => "the answer was not valid",
        HostnameUnavailable => "another project holds the hostname",
        Unknown(other) => return format!("a result this Console does not know ({other})"),
    };
    text.into()
}

/// What the check of a hostname found, from the API's answer to it.
pub fn checked(answer: &serde_json::Value) -> String {
    let status = serde_json::from_value::<HostnameStatus>(answer.clone());
    let found = status.ok().and_then(|status| status.verification);
    match found {
        Some(found) => format!("Hostname check: {}.", verification(&found.result)),
        None => "The hostname was checked. The details say what was found.".into(),
    }
}

fn certificate(state: &HostnameCertificateStatusState) -> String {
    use HostnameCertificateStatusState::*;
    let text = match state {
        NotRequested => "Not requested",
        Issuing => "Being issued",
        Ready => "Ready",
        Renewing => "Being renewed",
        Expired => "Expired",
        Failed => "Failed",
        Withdrawing => "Being withdrawn",
        Unknown(other) => return format!("Other state ({other})"),
    };
    text.into()
}

fn nodes(nodes: &[Id]) -> String {
    let list = specs::id_list(nodes.iter().copied());
    if list.is_empty() {
        NONE.into()
    } else {
        list
    }
}

/// The most recent check, if it has been run.
pub fn last_check(status: &HostnameStatus) -> Option<String> {
    let reading = status.verification.as_ref()?;
    Some(format!(
        "On {}, {}.",
        format::moment(reading.observed_at),
        verification(&reading.result),
    ))
}

pub fn hostname_notice(status: &HostnameStatus) -> Vec<String> {
    use HostnameCertificateStatusState::*;
    let certificate = &status.certificate.state;
    let summary = match (&status.state, certificate) {
        (HostnameState::Active, Ready) => return vec!["The certificate renews itself.".into()],
        (_, NotRequested) => None,
        (_, Failed | Expired) => Some(format!(
            "Certificate {}. Check the hostname's DNS record and contact the operator if it is correct.",
            self::certificate(certificate).to_lowercase()
        )),
        (_, certificate) => Some(format!("Certificate: {}.", self::certificate(certificate))),
    };
    summary.into_iter().chain(last_check(status)).collect()
}

/// Identifiers of a hostname claim and its machines.
pub fn hostname_technical(status: &HostnameStatus) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        (SERVING_NODES, nodes(&status.nodes)),
        (READY_NODES, nodes(&status.ready_nodes)),
        (CLAIM_GENERATION, status.generation.to_string()),
        (CLAIM_STATE, hostname_state(&status.state)),
        (TXT_NAME, status.txt_name.clone()),
        (TXT_VALUE, status.txt_value.clone()),
        (CERTIFICATE, certificate(&status.certificate.state)),
    ];
    fields.extend(last_check(status).map(|check| (VERIFICATION, check)));
    if let Some(verification) = &status.verification {
        fields.push((VERIFYING_NODE, verification.verifier.node_id.to_string()));
    }
    fields
}

fn capitalized_publication(status: &IngressStatus) -> String {
    let mut state = publication_state(status);
    if let Some(first) = state.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    state
}

/// Where a TCP publication stands, under plain labels.
pub fn publication_notice(status: &IngressStatus) -> Vec<String> {
    let mut reason = publication_reason(&status.reason);
    if let Some(first) = reason.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    vec![format!("{reason}.")]
}

pub fn publication(status: &IngressStatus) -> Vec<(&'static str, String)> {
    vec![
        (permanent::STATE, capitalized_publication(status)),
        (REASON, publication_reason(&status.reason)),
        (
            PORT_LABEL,
            status
                .port
                .map(|port| port.to_string())
                .unwrap_or_else(|| NONE.into()),
        ),
    ]
}

pub fn publication_technical(status: &IngressStatus) -> (&'static str, String) {
    (
        CLAIM_GENERATION,
        status
            .claim_generation
            .map_or_else(|| NONE.into(), |generation| generation.to_string()),
    )
}
