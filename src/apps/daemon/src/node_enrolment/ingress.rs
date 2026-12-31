use super::*;
use canaverald::ingress::{Clock, Horizon, Platform, Refusal, Report};
use std::collections::{BTreeMap, BTreeSet};

mod certificates;
mod tunnel_node;
use certificates::{Announcement, Fetcher};

/// The controller closed the connection without an answer.
const UNANSWERED: &str = "could not read ingress reply length";

// Up to 512 TCP publications plus bounded HTTP-01 grants with explicit addresses.
pub(super) const REPLY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Snapshot {
        nonce: Uuid,
        observations: IngressObservations,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        challenge_ack: Option<Version>,
        /// This node serves HTTPS. A controller from before schema 66
        /// refuses a request that says so.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        serves_https: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connector_ready: Option<bool>,
    },
    TunnelCapability {
        nonce: Uuid,
        controller: NodeActor,
    },
    Certificate {
        nonce: Uuid,
        listener: IngressRetirement,
    },
    Withdrawn {
        nonce: Uuid,
        withdrawal: IngressRetirement,
    },
}

impl Request {
    pub(super) fn nonce(&self) -> Uuid {
        match self {
            Self::Snapshot { nonce, .. }
            | Self::TunnelCapability { nonce, .. }
            | Self::Certificate { nonce, .. }
            | Self::Withdrawn { nonce, .. } => *nonce,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Reply {
    pub nonce: Uuid,
    pub recipient: SubjectId,
    pub controller: NodeActor,
    pub projection: Option<Box<IngressProjection>>,
    /// The exact Raft index at which the ingress projection committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<CertificateDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_token: Option<TunnelToken>,
}

/// Authenticated and encrypted node transport carries this one secret only
/// while the exact connector assignment can still be activated.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct TunnelToken(#[serde(with = "tunnel_text")] pub(super) zeroize::Zeroizing<String>);

mod tunnel_text {
    use serde::{Deserialize, Deserializer, Serializer};
    use zeroize::Zeroizing;

    pub(super) fn serialize<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(value)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Zeroizing<String>, D::Error> {
        String::deserialize(deserializer).map(Zeroizing::new)
    }
}

/// The only serializable plaintext key is carried in this mutually
/// authenticated node reply. Never include it in diagnostic formatting.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CertificateDelivery {
    pub listener: IngressRetirement,
    pub hostname: String,
    pub certificate: HostnameCertificate,
    pub chain_pem: String,
    #[serde(with = "private_der")]
    pub private_key: zeroize::Zeroizing<Vec<u8>>,
}

mod private_der {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use zeroize::Zeroizing;

    pub(super) fn serialize<S: Serializer>(
        bytes: &Zeroizing<Vec<u8>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        bytes.as_slice().serialize(s)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Zeroizing<Vec<u8>>, D::Error> {
        let bytes = Zeroizing::new(Vec::<u8>::deserialize(d)?);
        if bytes.is_empty() || bytes.len() > canaveral_domain::MAX_HOSTNAME_PRIVATE_KEY_BYTES {
            return Err(serde::de::Error::custom("invalid certificate key length"));
        }
        Ok(bytes)
    }
}

impl Reply {
    pub(super) fn matches_certificate(
        &self,
        nonce: Uuid,
        recipient: SubjectId,
        controller: NodeActor,
        listener: IngressRetirement,
    ) -> bool {
        self.nonce == nonce
            && self.recipient == recipient
            && self.controller == controller
            && self.projection.is_none()
            && self.tunnel_token.is_none()
            && self.mesh_revision.is_none()
            && self
                .certificate
                .as_ref()
                .is_some_and(|certificate| certificate.listener == listener)
    }

    pub(super) fn matches(
        &self,
        nonce: Uuid,
        recipient: SubjectId,
        controller: NodeActor,
        snapshot: bool,
    ) -> bool {
        self.nonce == nonce
            && self.recipient == recipient
            && self.controller == controller
            && self.certificate.is_none()
            && (self.tunnel_token.is_none()
                || self
                    .projection
                    .as_ref()
                    .and_then(|projection| projection.tunnel.as_ref())
                    .is_some_and(|grant| grant.connect))
            && self.projection.is_some() == snapshot
            && self.mesh_revision.is_some() == snapshot
            && self.projection.as_ref().is_none_or(|projection| {
                projection.version == INGRESS_PROJECTION_VERSION
                    && projection.node == recipient.actor()
            })
    }
}

fn lease_horizon(
    clock: &dyn Clock,
    boot: Uuid,
    sent: u64,
    mesh_revision: Option<u64>,
    grant: mesh::Grant,
) -> Option<Horizon> {
    let (observed_boot, now) = clock.sample()?;
    let deadline: u64 = grant.deadline.as_nanos().try_into().ok()?;
    let remaining = deadline.checked_sub(now)?;
    if boot != grant.boot
        || boot != observed_boot
        || now < sent
        || mesh_revision? < grant.revision?
        || remaining < INGRESS_ACTIVATION_MARGIN_SECONDS * 1_000_000_000
    {
        return None;
    }
    Some(Horizon {
        boot,
        sent_nanos: sent,
        lease_deadline_nanos: deadline,
    })
}

pub(super) async fn exchange(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    request: Request,
) -> Result<super::Reply, Failure> {
    write_frame(
        stream,
        &super::Request::IngressV1 { request },
        REQUEST_LIMIT,
    )
    .await
    .map_err(|error| match error {
        Failure::Network => local("could not write ingress request"),
        error => error,
    })?;
    read_frame_detailed(stream, REPLY_BYTES)
        .await
        .map_err(|error| {
            local(match error {
                FrameReadError::Length => UNANSWERED,
                FrameReadError::Size => "invalid ingress reply size",
                FrameReadError::Payload => "could not read ingress reply payload",
                FrameReadError::Decode => "could not decode ingress reply",
            })
        })
}

const WITHDRAWAL_JOURNAL_VERSION: u8 = 1;
/// Certificates are fetched between refreshes, so some time always remains.
const SHORTEST_PAUSE: Duration = Duration::from_millis(100);
/// The pace of a machine that publishes nothing.
const IDLE_REFRESH: Duration = Duration::from_millis(2_500);
const WITHDRAWAL_ACK_BUDGET: Duration = Duration::from_millis(INGRESS_ACK_BUDGET_MILLIS);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Withdrawals {
    #[serde(default)]
    version: u8,
    recipient: SubjectId,
    pending: Vec<IngressRetirement>,
}

fn journal_error() -> Failure {
    local("ingress_withdrawal_journal_unavailable")
}

fn load_withdrawals(file: &Path, recipient: SubjectId) -> Result<(Withdrawals, bool), Failure> {
    let empty = Withdrawals {
        version: WITHDRAWAL_JOURNAL_VERSION,
        recipient,
        pending: Vec::new(),
    };
    let Some(mut journal) = load::<Withdrawals>(file).map_err(|_| journal_error())? else {
        return Ok((empty, false));
    };
    if journal.version > WITHDRAWAL_JOURNAL_VERSION
        || journal.pending.len() > usize::from(MAX_INGRESS_LISTENERS_PER_NODE)
        || journal.recipient.installation_id != recipient.installation_id
        || journal.recipient.node_id != recipient.node_id
        || journal.recipient.incarnation > recipient.incarnation
    {
        return Err(journal_error());
    }
    if journal.recipient.incarnation < recipient.incarnation {
        journal = empty;
        save(file, &journal, true).map_err(|_| journal_error())?;
    } else if journal.version == 0 {
        journal.version = WITHDRAWAL_JOURNAL_VERSION;
        save(file, &journal, true).map_err(|_| journal_error())?;
    }
    Ok((journal, true))
}

pub(super) async fn drive<F, Fut, P, Probe>(
    directory: &Path,
    recipient: SubjectId,
    platform: Option<Arc<dyn Platform>>,
    probe: P,
    contact: F,
) where
    F: FnMut(Request) -> Fut,
    Fut: std::future::Future<Output = Result<Reply, Failure>>,
    P: FnMut(Uuid) -> Probe,
    Probe: std::future::Future<Output = Option<mesh::Grant>>,
{
    let Some(platform) = platform else {
        return std::future::pending::<()>().await;
    };
    drive_platform(
        directory,
        recipient,
        platform,
        || canaveral_supervisor::BootClock::open().map(|clock| Arc::new(clock) as Arc<dyn Clock>),
        descriptor_limit,
        probe,
        contact,
    )
    .await;
}

/// Room for the largest ingress limits, with two sockets for each connection.
const DESCRIPTORS: u64 = 262_144;

/// The usual limit of a Linux service is 1,024 open files, too few for the
/// default ingress limits. A process may raise its own up to a hard maximum.
fn descriptor_limit() -> Option<u64> {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let limit = getrlimit(Resource::Nofile);
    if let Some(raised) = raised(limit.current, limit.maximum) {
        let wanted = Rlimit {
            current: Some(raised),
            maximum: limit.maximum,
        };
        if let Err(error) = setrlimit(Resource::Nofile, wanted) {
            tracing::warn!(%error, "could not raise the limit for open files");
        }
    }
    getrlimit(Resource::Nofile).current
}

/// The limit to ask for, if the current one is lower than it could be.
fn raised(current: Option<u64>, maximum: Option<u64>) -> Option<u64> {
    let wanted = maximum.map_or(DESCRIPTORS, |maximum| maximum.min(DESCRIPTORS));
    current
        .is_some_and(|current| current < wanted)
        .then_some(wanted)
}

async fn drive_platform<F, Fut, P, Probe>(
    directory: &Path,
    recipient: SubjectId,
    platform: Arc<dyn Platform>,
    open_clock: impl Fn() -> Option<Arc<dyn Clock>>,
    read_descriptor_limit: impl Fn() -> Option<u64>,
    mut probe: P,
    mut contact: F,
) where
    F: FnMut(Request) -> Fut,
    Fut: std::future::Future<Output = Result<Reply, Failure>>,
    P: FnMut(Uuid) -> Probe,
    Probe: std::future::Future<Output = Option<mesh::Grant>>,
{
    let mut retry = Duration::from_millis(700);
    loop {
        let result = if let Some(clock) = open_clock() {
            run(
                directory,
                recipient,
                platform.clone(),
                clock,
                read_descriptor_limit(),
                &mut probe,
                &mut contact,
            )
            .await
        } else {
            Err(crypto_error())
        };
        if let Err(error) = result {
            tracing::warn!(condition = %error, "ingress reconciliation will retry after closing forwarding");
        }
        tokio::time::sleep(retry).await;
        retry = (retry * 2).min(Duration::from_secs(5));
    }
}

/// How long to wait for the next answer. Every answer is a write to the
/// replicated log, so a machine that publishes nothing asks less often. That
/// still has to renew control's five-second note that this machine can serve.
fn pace(projection: &IngressProjection) -> Duration {
    // Every list by name, so that a new one has to be placed here too.
    let IngressProjection {
        limits,
        publications,
        preparations,
        withdrawals,
        hostname_challenges,
        hostname_http,
        hostname_https,
        hostname_upstreams,
        tunnel,
        version: _,
        node: _,
        revision: _,
        clock: _,
        certificate_clock: _,
        grant_deadline: _,
    } = projection;
    let refresh = Duration::from_millis(limits.refresh_interval_millis());
    let idle = publications.is_empty()
        && preparations.is_empty()
        && withdrawals.is_empty()
        && hostname_challenges.is_empty()
        && hostname_http.is_empty()
        && hostname_https.is_empty()
        && hostname_upstreams.is_empty()
        && tunnel.is_none();
    if idle {
        refresh.max(IDLE_REFRESH)
    } else {
        refresh
    }
}

async fn flush_withdrawal_acks<F, Fut>(
    file: &Path,
    journal: &mut Withdrawals,
    contact: &mut F,
) -> Result<(), Failure>
where
    F: FnMut(Request) -> Fut,
    Fut: std::future::Future<Output = Result<Reply, Failure>>,
{
    let ack_until = tokio::time::Instant::now() + WITHDRAWAL_ACK_BUDGET;
    for _ in 0..8 {
        let Some(&withdrawal) = journal.pending.first() else {
            break;
        };
        let Ok(result) = tokio::time::timeout_at(
            ack_until,
            contact(Request::Withdrawn {
                nonce: Uuid::new_v4(),
                withdrawal,
            }),
        )
        .await
        else {
            break;
        };
        if !matches!(
            result,
            Ok(_) | Err(Failure::Api(ErrorCode::IngressClaimStale))
        ) {
            break;
        }
        journal.pending.remove(0);
        save(file, journal, true).map_err(|_| journal_error())?;
    }
    Ok(())
}

async fn run<F, Fut, P, Probe>(
    directory: &Path,
    recipient: SubjectId,
    platform: Arc<dyn Platform>,
    clock: Arc<dyn Clock>,
    descriptor_limit: Option<u64>,
    mut probe: P,
    contact: &mut F,
) -> Result<(), Failure>
where
    F: FnMut(Request) -> Fut,
    Fut: std::future::Future<Output = Result<Reply, Failure>>,
    P: FnMut(Uuid) -> Probe,
    Probe: std::future::Future<Output = Option<mesh::Grant>>,
{
    use canaverald::ingress::{Certificates, Engine, HttpWorker};
    // Certificates stay in memory. A restart fetches them again.
    let certificates = Arc::new(Certificates::default());
    let tunnel_directory = tunnel_node::directory();
    let mut tunnels_enabled = tunnel_directory.is_some();
    let worker = Box::new(HttpWorker::new(certificates.clone()));
    let engine = match tunnel_directory {
        Some(directory) => Engine::spawn_with_tunnel(
            recipient.actor(),
            clock.clone(),
            platform.connector(),
            worker,
            directory,
        ),
        None => Engine::spawn_with_https(
            recipient.actor(),
            clock.clone(),
            platform.connector(),
            worker,
        ),
    }
    .map_err(|_| local("could not start ingress forwarding reactor"))?;
    let mut fetcher = Fetcher::new(certificates);
    let mut announcement = Announcement::default();
    let file = directory.join("ingress-withdrawals.json");
    let (mut journal, mut created) = load_withdrawals(&file, recipient)?;
    let mut capacity_refused = false;
    let mut connector_health = tunnel_node::ConnectorHealth::default();
    let mut tunnel_support = tunnel_node::ProtocolSupport::new();
    let mut cadence = Duration::from_millis(INGRESS_FASTEST_REFRESH_MILLIS);
    let mut answered = tokio::time::Instant::now();
    let mut observations = IngressObservations::default();
    let mut observation_horizon: Option<Horizon> = None;
    loop {
        // Counted from the last answer: a slow gate preparation must not also
        // postpone the refresh that has to replace its short admission window.
        let next = (answered + cadence).max(tokio::time::Instant::now() + SHORTEST_PAUSE);
        if tunnels_enabled {
            tunnel_support.begin(tokio::time::Instant::now(), contact);
        }
        tunnel_support.during(fetcher.run(next, contact)).await;
        flush_withdrawal_acks(&file, &mut journal, contact).await?;
        if !tunnels_enabled {
            if let Some(directory) = tunnel_node::directory() {
                engine
                    .enable_tunnel(directory)
                    .await
                    .map_err(|_| local("ingress forwarding reactor stopped"))?;
                tunnels_enabled = true;
            }
        }
        let Some((boot, sent)) = clock.sample() else {
            continue;
        };
        let serves_https = announcement.made();
        let connector_ready = if tunnels_enabled && tunnel_support.supported() {
            let answer = tunnel_node::ready().await;
            connector_health.observe(tokio::time::Instant::now(), answer)
        } else {
            None
        };
        // A missed refresh does not change the listeners installed under
        // the previous grant. Only its expiry or a new report does.
        let mut reported = if observation_horizon
            .is_none_or(|horizon| boot == horizon.boot && sent < horizon.lease_deadline_nanos)
        {
            observations.clone()
        } else {
            IngressObservations::default()
        };
        if connector_ready.is_none() {
            reported.0.remove(&IngressRuntimeState::NoReadyReplica);
        }
        let request = Request::Snapshot {
            nonce: Uuid::new_v4(),
            observations: reported,
            challenge_ack: engine
                .challenge_acknowledgement()
                .await
                .map_err(|_| local("ingress forwarding reactor stopped"))?,
            serves_https,
            connector_ready,
        };
        let mut extended = connector_ready.is_some();
        let mut reply = contact(request.clone()).await;
        if connector_ready.is_some() && matches!(reply, Err(Failure::Local(UNANSWERED))) {
            // An older control closes the stream on a request containing an
            // extension. A plain reply from the same capable control says
            // nothing about its tunnel grants, so keep the previous horizon.
            if let Request::Snapshot {
                mut observations,
                challenge_ack,
                serves_https,
                ..
            } = request
            {
                observations.0.remove(&IngressRuntimeState::NoReadyReplica);
                let plain = contact(Request::Snapshot {
                    nonce: Uuid::new_v4(),
                    observations,
                    challenge_ack,
                    serves_https,
                    connector_ready: None,
                })
                .await;
                if plain
                    .as_ref()
                    .is_ok_and(|reply| !tunnel_support.supported_by(reply.controller))
                {
                    reply = plain;
                    extended = false;
                }
            }
        }
        answered = tokio::time::Instant::now();
        announcement.answered(serves_https, &reply);
        let reply = match reply {
            Ok(reply) => reply,
            Err(Failure::Api(
                ErrorCode::IngressNodeUnavailable
                | ErrorCode::InvalidCredentials
                | ErrorCode::StaleIncarnation,
            )) => {
                if tunnels_enabled {
                    tunnel_node::stop().await;
                }
                engine
                    .suspend()
                    .await
                    .map_err(|_| local("ingress forwarding reactor stopped"))?;
                observations = IngressObservations::default();
                observation_horizon = None;
                cadence = IDLE_REFRESH;
                continue;
            }
            Err(_) => {
                // Ask again soon, before control stops counting on this machine.
                cadence = Duration::from_millis(INGRESS_FASTEST_REFRESH_MILLIS);
                continue;
            }
        };
        tunnel_support.observed(reply.controller, answered, extended);
        let Some(mut projection) = reply.projection.map(|projection| *projection) else {
            continue;
        };
        cadence = pace(&projection);
        if !serves_https {
            // This controller cannot give a hostname access to its replicas.
            projection.hostname_https.clear();
        }
        fetcher.want(&projection.hostname_https);
        let allows = if tunnels_enabled {
            canaverald::ingress::tunnel_descriptor_budget_allows
        } else {
            canaverald::ingress::descriptor_budget_allows
        };
        let permits_capacity = allows(
            descriptor_limit,
            projection.limits.node_listeners,
            projection.limits.node_connections,
        );
        if !permits_capacity && !capacity_refused {
            tracing::warn!(
                condition = "ingress_descriptor_limit_insufficient",
                "ingress listener capacity refused"
            );
        }
        capacity_refused = !permits_capacity;
        if capacity_refused {
            projection.limits.node_connections = 0;
        }
        let Ok(report) = engine
            .restrict_with_tunnels(
                boot,
                sent,
                projection.clone(),
                tunnel_node::origins(&projection),
            )
            .await
        else {
            continue;
        };
        let bound = report.bound;
        for withdrawal in report.closed {
            if journal.pending.contains(&withdrawal) {
                continue;
            }
            if journal.pending.len() >= usize::from(MAX_INGRESS_LISTENERS_PER_NODE) {
                break;
            }
            if platform.withdrawn(withdrawal).await.is_ok() {
                journal.pending.push(withdrawal);
                save(&file, &journal, created).map_err(|_| journal_error())?;
                created = true;
            }
        }
        if tunnels_enabled && (projection.tunnel.is_none() || capacity_refused) {
            tunnel_node::stop().await;
        }
        if capacity_refused {
            let tcp = projection.publications.iter().map(|row| row.generation);
            let hostnames = projection.hostname_https.iter();
            observations =
                complete_observations(tcp.chain(hostnames.map(|row| row.listener.generation)).map(
                    |generation| (generation, IngressRuntimeState::DescriptorLimitInsufficient),
                ));
            observation_horizon = None;
            continue;
        }
        let Some(grant) = probe(reply.controller.node_id).await else {
            continue;
        };
        // Restriction above may close old streams even when the new grant
        // cannot be used. No packet gate is prepared until catch-up succeeds.
        let Some(horizon) = lease_horizon(clock.as_ref(), boot, sent, reply.mesh_revision, grant)
        else {
            continue;
        };
        let held = |publication: &IngressPublication| {
            !journal.pending.contains(&IngressRetirement {
                route: publication.route,
                generation: publication.generation,
            })
        };
        projection.publications.retain(held);
        projection.hostname_upstreams.retain(held);
        if let Some(tunnel) = &mut projection.tunnel {
            tunnel.origins.retain(|origin| held(&origin.upstream));
        }
        // Platform preparation can block without extending the old engine horizon.
        let Ok(mut prepared) = platform.prepare(&projection, horizon, &bound).await else {
            continue;
        };
        let address_in_use = std::mem::take(&mut prepared.address_in_use);
        let origins = tunnel_node::origins(&projection);
        let token = reply.tunnel_token;
        let connector = projection
            .tunnel
            .as_ref()
            .filter(|grant| grant.connect)
            .map(|grant| {
                let expected = grant
                    .origins
                    .iter()
                    .map(|origin| IngressRetirement {
                        route: origin.upstream.route,
                        generation: origin.upstream.generation,
                    })
                    .collect::<Vec<_>>();
                (
                    (
                        grant.intent,
                        grant.token_revision,
                        grant.until,
                        projection.clock,
                    ),
                    expected,
                )
            });
        let Ok(report) = engine
            .reconcile_with_tunnels(horizon, projection, prepared, origins)
            .await
        else {
            continue;
        };
        if let (Some((scope, expected)), Some(token)) = (connector, token) {
            if tunnel_node::any_origin_listening(&report, &expected) {
                tunnel_node::renew(horizon, Some(scope), Some(token)).await;
            } else {
                tunnel_node::stop().await;
            }
        } else if tunnels_enabled {
            tunnel_node::stop().await;
        }
        observations = listener_observations(report, address_in_use);
        observation_horizon = Some(horizon);
    }
}

fn listener_observations(
    report: Report,
    address_in_use: BTreeSet<(Object, Version)>,
) -> IngressObservations {
    let mut states: BTreeMap<_, _> = report
        .listening
        .into_iter()
        .map(|listener| (listener.generation, IngressRuntimeState::Listening))
        .chain(
            report
                .hostnames
                .into_iter()
                .map(|(listener, state)| (listener.generation, state)),
        )
        .collect();
    for (listener, reason) in report.refused {
        let state = match reason {
            Refusal::ProjectConnectionShareExhausted => {
                IngressRuntimeState::ProjectConnectionShareExhausted
            }
            Refusal::NodeConnectionLimitExhausted => {
                IngressRuntimeState::NodeConnectionLimitExhausted
            }
        };
        states.insert(listener.generation, state);
    }
    for (_, generation) in address_in_use {
        states.insert(generation, IngressRuntimeState::ListenerAddressInUse);
    }
    complete_observations(states)
}

fn complete_observations(
    states: impl IntoIterator<Item = (Version, IngressRuntimeState)>,
) -> IngressObservations {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (generation, state) in states {
        groups.entry(state).or_default().push(generation);
    }
    IngressObservations(groups)
}

#[cfg(test)]
mod catch_up_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::Future, pin::Pin};

    #[test]
    fn ingress_raises_a_low_descriptor_limit_as_far_as_it_may() {
        let largest = |limit| canaverald::ingress::descriptor_budget_allows(limit, 512, u16::MAX);
        assert_eq!(raised(Some(1024), Some(524_288)), Some(DESCRIPTORS));
        assert!(largest(Some(DESCRIPTORS)));
        assert_eq!(raised(Some(1024), None), Some(DESCRIPTORS));
        assert_eq!(raised(Some(1024), Some(4096)), Some(4096));
        // Never lower than it is.
        assert_eq!(raised(Some(4096), Some(4096)), None);
        assert_eq!(raised(Some(524_288), Some(524_288)), None);
        assert_eq!(raised(None, None), None);
    }

    #[test]
    fn ingress_renews_only_after_the_snapshot_covers_the_mesh_grant() {
        let boot = Uuid::from_u128(1);
        let sent = Duration::from_secs(20).as_nanos() as u64;
        let grant = |revision, deadline| mesh::Grant {
            boot,
            deadline: Duration::from_secs(deadline),
            revision,
            sampled: Duration::ZERO,
            replicated: false,
            remaining_ms: 20_000,
        };
        let clock = |now| (boot, Duration::from_secs(now).as_nanos() as u64);

        assert!(
            lease_horizon(
                &FixedClock(clock(20)),
                boot,
                sent,
                Some(11),
                grant(Some(11), 20)
            )
            .is_none()
        );
        // A newly available mesh grant cannot extend the snapshot held back
        // before revision 12 revoked a backend.
        let renewed = grant(Some(12), 40);
        assert!(lease_horizon(&FixedClock(clock(21)), boot, sent, Some(11), renewed).is_none());
        assert!(lease_horizon(&FixedClock(clock(21)), boot, sent, None, renewed).is_none());
        assert!(
            lease_horizon(
                &FixedClock(clock(21)),
                boot,
                sent,
                Some(12),
                grant(None, 40)
            )
            .is_none()
        );
        let horizon = lease_horizon(&FixedClock(clock(21)), boot, sent, Some(12), renewed).unwrap();
        assert_eq!(horizon.lease_deadline_nanos, clock(40).1);
        assert!(lease_horizon(&FixedClock(clock(19)), boot, sent, Some(12), renewed).is_none());
        let rebooted = FixedClock((Uuid::from_u128(2), clock(21).1));
        assert!(lease_horizon(&rebooted, boot, sent, Some(12), renewed).is_none());
    }

    struct FixedClock((Uuid, u64));

    impl Clock for FixedClock {
        fn sample(&self) -> Option<(Uuid, u64)> {
            Some(self.0)
        }
    }

    #[test]
    fn ingress_reports_every_listener_in_one_bounded_request() {
        let count = u64::from(MAX_INGRESS_LISTENERS_PER_NODE);
        let route = Object {
            id: Uuid::from_u128(4),
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(5),
                    project_id: Uuid::from_u128(6),
                },
                resource_kind: PermanentKind::Route,
            },
        };
        let generations: Vec<_> = (u64::MAX - count + 1..=u64::MAX).collect();
        let report = Report {
            closed: Vec::new(),
            listening: generations
                .iter()
                .map(|&generation| IngressRetirement {
                    route: Object {
                        id: Uuid::from_u128(u128::from(generation)),
                        ..route
                    },
                    generation,
                })
                .collect(),
            bound: Vec::new(),
            refused: Vec::new(),
            hostnames: Vec::new(),
        };
        let request = super::super::Request::IngressV1 {
            request: Request::Snapshot {
                nonce: Uuid::from_u128(1),
                observations: listener_observations(report, BTreeSet::new()),
                challenge_ack: Some(u64::MAX),
                serves_https: false,
                connector_ready: None,
            },
        };
        let frame = serde_json::to_vec(&request).unwrap();
        assert!(
            frame.len() <= REQUEST_LIMIT,
            "report has {} bytes",
            frame.len()
        );
        let super::super::Request::IngressV1 {
            request:
                Request::Snapshot {
                    observations: IngressObservations(states),
                    challenge_ack: Some(u64::MAX),
                    serves_https: false,
                    connector_ready: None,
                    ..
                },
        } = serde_json::from_slice(&frame).unwrap()
        else {
            panic!("expected a complete ingress report");
        };
        assert_eq!(
            states,
            BTreeMap::from([(IngressRuntimeState::Listening, generations)])
        );
    }

    #[test]
    fn ingress_withdrawal_journal_recovers_and_discards_an_older_incarnation() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("withdrawals.json");
        let recipient = SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 2,
        };
        let old = SubjectId {
            incarnation: 1,
            ..recipient
        };
        let withdrawal = IngressRetirement {
            route: Object {
                id: Uuid::from_u128(4),
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(5),
                        project_id: Uuid::from_u128(6),
                    },
                    resource_kind: PermanentKind::Route,
                },
            },
            generation: 1,
        };
        let previous = Withdrawals {
            version: 0,
            recipient: old,
            pending: vec![withdrawal],
        };
        private_file::write_durable(&file, b"broken", false).unwrap();
        assert!(matches!(
            load_withdrawals(&file, recipient),
            Err(Failure::Local("ingress_withdrawal_journal_unavailable"))
        ));
        save(&file, &previous, true).unwrap();
        let (recovered, present) = load_withdrawals(&file, old).unwrap();
        assert!(present);
        assert_eq!(recovered.pending, [withdrawal]);
        assert_eq!(recovered.version, WITHDRAWAL_JOURNAL_VERSION);
        let (replaced, present) = load_withdrawals(&file, recipient).unwrap();
        assert!(present && replaced.pending.is_empty());
        assert_eq!(replaced.recipient, recipient);
        assert!(load_withdrawals(&file, old).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn ingress_withdrawal_acks_share_one_refresh_budget() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("withdrawals.json");
        let recipient = SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        };
        let route = Object {
            id: Uuid::from_u128(4),
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(5),
                    project_id: Uuid::from_u128(6),
                },
                resource_kind: PermanentKind::Route,
            },
        };
        let pending: Vec<_> = (1..=8)
            .map(|generation| IngressRetirement { route, generation })
            .collect();
        let mut journal = Withdrawals {
            version: WITHDRAWAL_JOURNAL_VERSION,
            recipient,
            pending: pending.clone(),
        };
        save(&file, &journal, false).unwrap();
        let start = tokio::time::Instant::now();
        flush_withdrawal_acks(&file, &mut journal, &mut |_| async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Err(Failure::Api(ErrorCode::IngressClaimStale))
        })
        .await
        .unwrap();
        assert_eq!(start.elapsed(), WITHDRAWAL_ACK_BUDGET);
        assert_eq!(journal.pending, pending[2..]);
        assert_eq!(
            load_withdrawals(&file, recipient).unwrap().0.pending,
            pending[2..]
        );
    }

    struct TestClock;

    impl Clock for TestClock {
        fn sample(&self) -> Option<(Uuid, u64)> {
            Some((Uuid::from_u128(1), 1))
        }
    }

    #[derive(Default)]
    struct TestPlatform(Option<tokio::sync::mpsc::UnboundedSender<IngressProjection>>);

    impl canaverald::ingress::Connector for TestPlatform {
        fn connect<'a>(
            &'a self,
            _: &'a IngressPublication,
            _: IngressBackend,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<tokio::net::TcpStream>> + Send + 'a>>
        {
            unreachable!("no ingress routes to dial in this test")
        }
    }

    impl canaverald::ingress::Platform for TestPlatform {
        fn connector(&self) -> Arc<dyn canaverald::ingress::Connector> {
            Arc::new(Self::default())
        }

        fn prepare<'a>(
            &'a self,
            projection: &'a IngressProjection,
            _: canaverald::ingress::Horizon,
            _: &'a [canaverald::ingress::BoundAddress],
        ) -> Pin<
            Box<
                dyn Future<Output = std::io::Result<canaverald::ingress::PreparedPorts>>
                    + Send
                    + 'a,
            >,
        > {
            self.0
                .as_ref()
                .expect("the fixture stops at the snapshot request")
                .send(projection.clone())
                .unwrap();
            Box::pin(std::future::ready(Ok(canaverald::ingress::PreparedPorts {
                ports: Vec::new(),
                gates: BTreeMap::new(),
                address_in_use: BTreeSet::new(),
            })))
        }

        fn withdrawn(
            &self,
            _: IngressRetirement,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<()>> + Send + '_>> {
            assert!(
                self.0.is_some(),
                "no ingress routes to withdraw in this test"
            );
            Box::pin(std::future::ready(Ok(())))
        }
    }

    // Snapshot requests await a challenge acknowledgement from a separate
    // reactor thread. A paused runtime can skip to the timeout before it replies.
    #[tokio::test]
    async fn ingress_driver_retries_after_a_withdrawal_journal_io_error() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("ingress-withdrawals.json");
        std::fs::create_dir(&file).unwrap();
        let recipient = SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        };
        let (observed, mut contacted) = tokio::sync::mpsc::unbounded_channel();
        let driving = drive_platform(
            directory.path(),
            recipient,
            Arc::new(TestPlatform::default()),
            || Some(Arc::new(TestClock)),
            || None,
            |_| std::future::ready(None),
            |request| {
                assert!(matches!(request, Request::Snapshot { .. }));
                observed.send(()).unwrap();
                std::future::ready(Err(Failure::Network))
            },
        );
        let verify = async {
            assert!(
                tokio::time::timeout(Duration::from_secs(2), contacted.recv())
                    .await
                    .is_err()
            );
            std::fs::remove_dir(&file).unwrap();
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(6), contacted.recv())
                    .await
                    .unwrap(),
                Some(())
            );
        };
        tokio::select! {
            () = driving => panic!("ingress driver exited"),
            () = verify => {}
        }
    }

    async fn driver_step<T>(events: &mut tokio::sync::mpsc::UnboundedReceiver<T>, step: &str) -> T {
        tokio::time::timeout(Duration::from_secs(30), events.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {step}"))
            .unwrap_or_else(|| panic!("driver closed the channel before {step}"))
    }

    #[tokio::test]
    async fn ingress_driver_prepares_no_gate_while_revocation_is_held_back() {
        let directory = tempfile::tempdir().unwrap();
        let recipient = SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        };
        let controller = NodeActor {
            node_id: Uuid::from_u128(3),
            incarnation: 1,
        };
        let route = Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(4),
                    project_id: Uuid::from_u128(5),
                },
                resource_kind: PermanentKind::Route,
            },
            id: Uuid::from_u128(6),
        };
        let revoked = IngressRetirement {
            route,
            generation: 1,
        };
        let boot = Uuid::from_u128(8);
        let now = 10_000_000_000;
        let grant = mesh::Grant {
            boot,
            deadline: Duration::from_nanos(now) + Duration::from_secs(30),
            revision: Some(12),
            sampled: Duration::ZERO,
            replicated: false,
            remaining_ms: 30_000,
        };
        let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (probed, mut probes) = tokio::sync::mpsc::unbounded_channel();
        let (prepared, mut preparations) = tokio::sync::mpsc::unbounded_channel();
        let driving = drive_platform(
            directory.path(),
            recipient,
            Arc::new(TestPlatform(Some(prepared))),
            || Some(Arc::new(FixedClock((boot, now)))),
            // The fake platform opens no listeners. Simulate enough capacity
            // for the projection even on runners with a low soft limit.
            || Some(20_000),
            |node| {
                let (respond, reply) = tokio::sync::oneshot::channel();
                assert!(probed.send((node, respond)).is_ok());
                async { reply.await.unwrap() }
            },
            |request| {
                let sent = &sent;
                async move {
                    let (respond, reply) = tokio::sync::oneshot::channel();
                    assert!(sent.send((request, respond)).is_ok());
                    Ok(reply.await.unwrap())
                }
            },
        );
        let verify = async {
            let (request, respond) = driver_step(&mut requests, "the first snapshot request").await;
            assert!(matches!(request, Request::Snapshot { .. }));
            let mut projection = IngressProjection {
                version: INGRESS_PROJECTION_VERSION,
                node: recipient.actor(),
                revision: 1,
                clock: 10,
                certificate_clock: None,
                grant_deadline: 45,
                limits: IngressLimits::default(),
                preparations: Vec::new(),
                publications: vec![IngressPublication {
                    route,
                    generation: 1,
                    port: 9000,
                    addresses: vec!["192.0.2.1".parse().unwrap()],
                    assignment_id: Uuid::from_u128(7),
                    source: "10.128.0.2".parse().unwrap(),
                    source_slice_generation: 1,
                    project_connections: 1,
                    backends: Vec::new(),
                }],
                withdrawals: Vec::new(),
                hostname_challenges: Vec::new(),
                hostname_http: Vec::new(),
                hostname_https: Vec::new(),
                hostname_upstreams: Vec::new(),
                tunnel: None,
            };
            let reply = |nonce, position, projection| Reply {
                nonce,
                recipient,
                controller,
                projection: Some(Box::new(projection)),
                mesh_revision: Some(position),
                certificate: None,
                tunnel_token: None,
            };
            assert!(
                respond
                    .send(reply(request.nonce(), 11, projection.clone()))
                    .is_ok()
            );
            let (node, respond) =
                driver_step(&mut probes, "the probe for the stale snapshot").await;
            assert_eq!(node, controller.node_id);
            assert!(respond.send(Some(grant)).is_ok());

            // The next request is the barrier proving the stale snapshot
            // completed its driver turn. Keep the withdrawal pending until
            // we verify that the newer grant did not prepare a packet gate.
            let (request, respond) =
                driver_step(&mut requests, "the catch-up snapshot request").await;
            assert!(matches!(request, Request::Snapshot { .. }));
            assert!(matches!(
                preparations.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ));
            projection.revision = 2;
            projection.publications.clear();
            projection.withdrawals.push(revoked);
            assert!(respond.send(reply(request.nonce(), 12, projection)).is_ok());
            let (node, respond) = driver_step(&mut probes, "the probe after catch-up").await;
            assert_eq!(node, controller.node_id);
            assert!(respond.send(Some(grant)).is_ok());
            let prepared = driver_step(&mut preparations, "gate preparation after catch-up").await;
            assert_eq!(prepared.revision, 2);
            assert_eq!(prepared.withdrawals, [revoked]);
            let (request, _respond) =
                driver_step(&mut requests, "the withdrawal acknowledgement").await;
            assert!(
                matches!(request, Request::Withdrawn { withdrawal, .. } if withdrawal == revoked)
            );
        };
        tokio::select! {
            () = driving => panic!("ingress driver exited"),
            () = verify => {},
        }
    }

    /// The times between the refreshes that a driver sends in five seconds.
    async fn refresh_gaps(
        work: Duration,
        answer: impl Fn(Request) -> Result<IngressProjection, Failure>,
    ) -> Vec<Duration> {
        let directory = tempfile::tempdir().unwrap();
        let recipient = refreshing();
        let asked = std::sync::Mutex::new(Vec::new());
        let driving = drive_platform(
            directory.path(),
            recipient,
            Arc::new(TestPlatform::default()),
            || Some(Arc::new(FixedClock((Uuid::from_u128(8), 10_000_000_000)))),
            || Some(20_000),
            |_| async move {
                tokio::time::sleep(work).await;
                None
            },
            |request: Request| {
                let mut asked = asked.lock().unwrap();
                asked.push(std::time::Instant::now());
                let revision = asked.len() as u64;
                let nonce = request.nonce();
                std::future::ready(answer(request).map(|projection| Reply {
                    nonce,
                    recipient,
                    controller: recipient.actor(),
                    certificate: None,
                    tunnel_token: None,
                    mesh_revision: Some(12),
                    projection: Some(Box::new(IngressProjection {
                        revision,
                        ..projection
                    })),
                }))
            },
        );
        let _ = tokio::time::timeout(Duration::from_secs(5), driving).await;
        let asked = asked.into_inner().unwrap();
        asked.windows(2).map(|pair| pair[1] - pair[0]).collect()
    }

    fn refreshing() -> SubjectId {
        SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        }
    }

    fn publishes_nothing() -> IngressProjection {
        IngressProjection {
            version: INGRESS_PROJECTION_VERSION,
            node: refreshing().actor(),
            revision: 1,
            clock: 10,
            certificate_clock: None,
            grant_deadline: 45,
            limits: IngressLimits::default(),
            preparations: Vec::new(),
            publications: Vec::new(),
            withdrawals: Vec::new(),
            hostname_challenges: Vec::new(),
            hostname_http: Vec::new(),
            hostname_https: Vec::new(),
            hostname_upstreams: Vec::new(),
            tunnel: None,
        }
    }

    fn prepares_one() -> IngressProjection {
        IngressProjection {
            preparations: vec![IngressPreparation {
                listener: IngressRetirement {
                    route: Object {
                        id: Uuid::from_u128(4),
                        collection: Collection::Permanent {
                            project: ProjectScope {
                                organisation_id: Uuid::from_u128(5),
                                project_id: Uuid::from_u128(6),
                            },
                            resource_kind: PermanentKind::Route,
                        },
                    },
                    generation: 1,
                },
                assignment_id: Uuid::from_u128(7),
                source: "10.128.0.2".parse().unwrap(),
                source_slice_generation: 1,
            }],
            ..publishes_nothing()
        }
    }

    #[test]
    fn an_assigned_tunnel_keeps_the_normal_ingress_refresh_cadence() {
        let projection = IngressProjection {
            tunnel: Some(canaveral_domain::tunnel::TunnelNodeGrant {
                token_revision: 1,
                intent: Uuid::from_u128(1),
                until: 30,
                origins: Vec::new(),
                connect: false,
            }),
            ..publishes_nothing()
        };
        assert_eq!(
            pace(&projection),
            Duration::from_millis(projection.limits.refresh_interval_millis())
        );
    }

    #[tokio::test]
    async fn ingress_refreshes_in_time_after_slow_work() {
        const WORK: Duration = Duration::from_millis(1_500);
        let gaps = refresh_gaps(WORK, |_| Ok(prepares_one())).await;
        assert!(gaps.len() >= 2, "{gaps:?}");
        for gap in gaps {
            assert!(gap >= WORK, "{gap:?}");
            assert!(gap < WORK + Duration::from_millis(600), "{gap:?}");
        }
    }

    // Every answer to a refresh is a write to the replicated log.
    #[tokio::test]
    async fn ingress_asks_less_often_while_a_machine_publishes_nothing() {
        let answers = std::sync::atomic::AtomicUsize::new(0);
        let (idle, refused, busy, failed_once) = tokio::join!(
            refresh_gaps(Duration::ZERO, |_| Ok(publishes_nothing())),
            refresh_gaps(Duration::ZERO, |_| Err(Failure::Api(
                ErrorCode::IngressNodeUnavailable
            ))),
            refresh_gaps(Duration::ZERO, |_| Ok(prepares_one())),
            refresh_gaps(Duration::ZERO, |_| {
                match answers.fetch_add(1, std::sync::atomic::Ordering::Relaxed) {
                    1 => Err(local("no answer")),
                    _ => Ok(publishes_nothing()),
                }
            }),
        );
        for gaps in [idle, refused] {
            assert_eq!(gaps.len(), 1, "{gaps:?}");
            assert!(gaps[0] >= IDLE_REFRESH, "{gaps:?}");
        }
        assert!(busy.len() >= 4, "{busy:?}");
        // One request without an answer is made up for at once.
        assert_eq!(failed_once.len(), 2, "{failed_once:?}");
        assert!(failed_once[0] >= IDLE_REFRESH, "{failed_once:?}");
        assert!(failed_once[1] < IDLE_REFRESH / 2, "{failed_once:?}");
        // The next answer has to come before control stops counting on this
        // machine, five seconds after the last one.
        assert!(IDLE_REFRESH * 2 <= Duration::from_secs(5));
    }

    #[tokio::test]
    async fn ingress_wire_reports_the_failed_reply_stage() {
        let request = Request::Snapshot {
            nonce: Uuid::from_u128(1),
            observations: IngressObservations::default(),
            challenge_ack: None,
            serves_https: false,
            connector_ready: None,
        };
        let invalid_frames: &[(&[u8], &str)] = &[
            (b"", "could not read ingress reply length"),
            (b"\x00\x00\x00\x00", "invalid ingress reply size"),
            (b"\x00\x00\x00\x02{", "could not read ingress reply payload"),
            (b"\x00\x00\x00\x02{}", "could not decode ingress reply"),
        ];
        for &(frame, expected) in invalid_frames {
            let mut connection = tokio::io::join(frame, tokio::io::sink());
            assert!(matches!(
                exchange(&mut connection, request.clone()).await,
                Err(Failure::Local(message)) if message == expected
            ));
        }
    }

    #[test]
    fn ingress_wire_binds_version_nonce_controller_and_exact_recipient() {
        let subject = SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 3,
        };
        let nonce = Uuid::from_u128(4);
        let controller = NodeActor {
            node_id: Uuid::from_u128(5),
            incarnation: 6,
        };
        let mut reply = Reply {
            nonce,
            recipient: subject,
            controller,
            certificate: None,
            tunnel_token: None,
            mesh_revision: Some(12),
            projection: Some(Box::new(IngressProjection {
                version: INGRESS_PROJECTION_VERSION,
                node: subject.actor(),
                revision: 1,
                clock: 10,
                certificate_clock: None,
                grant_deadline: 45,
                limits: IngressLimits::default(),
                preparations: Vec::new(),
                publications: Vec::new(),
                withdrawals: Vec::new(),
                hostname_challenges: Vec::new(),
                hostname_http: Vec::new(),
                hostname_https: Vec::new(),
                hostname_upstreams: Vec::new(),
                tunnel: None,
            })),
        };
        assert!(reply.matches(nonce, subject, controller, true));
        reply.mesh_revision = None;
        assert!(!reply.matches(nonce, subject, controller, true));
        reply.mesh_revision = Some(12);
        assert!(!reply.matches(Uuid::from_u128(7), subject, controller, true));
        assert!(!reply.matches(
            nonce,
            SubjectId {
                incarnation: 4,
                ..subject
            },
            controller,
            true
        ));
        assert!(!reply.matches(
            nonce,
            subject,
            NodeActor {
                incarnation: 7,
                ..controller
            },
            true
        ));
        assert!(!reply.matches(nonce, subject, controller, false));
        reply.projection.as_mut().unwrap().node.incarnation += 1;
        assert!(!reply.matches(nonce, subject, controller, true));
        reply.projection.as_mut().unwrap().node = subject.actor();
        reply.projection.as_mut().unwrap().version = 1;
        assert!(!reply.matches(nonce, subject, controller, true));
        let body = serde_json::to_value(super::super::Request::IngressV1 {
            request: Request::Snapshot {
                nonce,
                observations: IngressObservations::default(),
                challenge_ack: None,
                serves_https: false,
                connector_ready: None,
            },
        })
        .unwrap();
        assert_eq!(body["type"], "ingress_v1");
        let mut unknown = body;
        unknown["type"] = serde_json::json!("ingress_v2");
        assert!(serde_json::from_value::<super::super::Request>(unknown).is_err());
    }
}
