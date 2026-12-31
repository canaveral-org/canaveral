use super::*;
use canaveral_domain::network::MAX_HOST_PROJECT_NETWORKS;
#[cfg(any(target_os = "linux", test))]
use canaveral_supervisor::renewal::ConfigurationInput;
use canaveral_supervisor::{
    BootClock, Outcome as SupervisorOutcome,
    renewal::{HEARTBEAT_INTERVAL, Heartbeat, Message, VerifiedEnvelope},
};
#[cfg(any(target_os = "linux", test))]
use canaverald::control_renewal::HostRenewalTrust;
#[cfg(test)]
use canaverald::control_renewal::roster_from_verified_checkpoint;
use canaverald::control_renewal::{
    AuthorityEpoch, HostHeartbeats, RosterHandoff, renewal_roster_from_verified_checkpoint,
};
use clap::Args;
use rustls::pki_types::ServerName;
use std::{collections::BTreeMap, os::unix::fs::MetadataExt, path::PathBuf};
use tokio::net::TcpStream;

const CONTROL_ENDPOINT_UNREACHABLE: &str =
    "control_endpoint_unreachable: no control endpoint reachable";
const CONTROL_TLS_INCOMPLETE: &str =
    "control_tls_incomplete: could not complete TLS with a control endpoint";
const CONTROL_AUTHENTICATION_FAILED: &str = "control_authentication_failed: could not authenticate a control node with the configured trust bundle";
const CONTROL_CERTIFICATE_TIME: &str = "control_authentication_failed: node TLS certificate is outside its validity interval; check clock synchronisation";

pub(super) fn control_contact_condition(error: &Failure) -> Option<&'static str> {
    match error {
        Failure::Local(CONTROL_ENDPOINT_UNREACHABLE) => Some("control_endpoint_unreachable"),
        Failure::Local(CONTROL_TLS_INCOMPLETE) => Some("control_tls_incomplete"),
        Failure::Local(CONTROL_AUTHENTICATION_FAILED | CONTROL_CERTIFICATE_TIME) => {
            Some("control_authentication_failed")
        }
        _ => None,
    }
}

#[derive(Args)]
pub(crate) struct Join {
    #[arg(
        long,
        help = "Read the join string from a private file; otherwise read standard input"
    )]
    offer_file: Option<PathBuf>,
    #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    system: bool,
    #[arg(long)]
    name: Option<String>,
    #[arg(long, help = "Re-enrol a previously removed node ID")]
    node_id: Option<Uuid>,
    #[arg(long, requires = "node_id")]
    previous_incarnation: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberState {
    installation_id: Uuid,
    // Pin the epoch before contacting any voter. D122 assigns legacy
    // enrolments to the initial epoch, whose file stays byte-identical.
    #[serde(default = "initial_epoch", skip_serializing_if = "is_initial_epoch")]
    epoch: u64,
    node_id: Uuid,
    endpoints: Vec<SocketAddr>,
    authorities: Vec<PublicControlCa>,
    #[serde(default, rename = "bundle_revision", skip_serializing)]
    _bundle_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint: Option<Checkpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renewal_handoff: Option<RosterHandoff>,
    private_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_mesh_key: Option<mesh::LocalKey>,
    phase: Phase,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Pending {
        operation_id: Uuid,
        previous_incarnation: Option<u64>,
        name: String,
        inventory: NodeInventory,
        mesh_public_key: String,
    },
    Active {
        certificate: Issued,
    },
}

fn initial_epoch() -> u64 {
    AuthorityEpoch::BOOTSTRAP.get()
}

fn is_initial_epoch(epoch: &u64) -> bool {
    *epoch == initial_epoch()
}

impl MemberState {
    fn accepts_epoch(&self, epoch: Option<u64>) -> bool {
        AuthorityEpoch::new(self.epoch).is_some_and(|pin| pin.admits_offer(epoch))
    }

    fn accepts_checkpoint(&self, checkpoint: &Checkpoint) -> bool {
        self.accepts_epoch(Some(checkpoint.epoch))
    }

    /// The epoch this member's lanes run in, from its saved pin. Recovery by
    /// approval is disabled, so only the bootstrap epoch runs: a pin of a
    /// later epoch, authentic or edited, starts no lane.
    pub(super) fn operating_epoch(&self) -> Result<AuthorityEpoch, Failure> {
        AuthorityEpoch::new(self.epoch)
            .filter(|pin| *pin == AuthorityEpoch::BOOTSTRAP)
            .ok_or_else(|| local("member operations run only in the bootstrap epoch"))
    }

    #[cfg(test)]
    pub(super) fn placement_fixture(
        endpoint: SocketAddr,
        ca: PublicControlCa,
        certificate: Issued,
    ) -> Self {
        Self {
            installation_id: certificate.subject.installation_id,
            node_id: certificate.subject.node_id,
            endpoints: vec![endpoint],
            authorities: vec![ca],
            epoch: initial_epoch(),
            _bundle_revision: 0,
            checkpoint: None,
            renewal_handoff: None,
            private_key: String::new(),
            pending_mesh_key: None,
            phase: Phase::Active { certificate },
        }
    }

    #[cfg(test)]
    pub(super) fn with_placement_checkpoint(mut self, checkpoint: Checkpoint) -> Self {
        assert!(checkpoint.validates_pins(self.installation_id, &self.authorities));
        self.checkpoint = Some(checkpoint);
        self
    }

    #[cfg(test)]
    pub(super) fn vm_lab(
        endpoint: SocketAddr,
        certificate: Issued,
        checkpoint: &Checkpoint,
    ) -> Self {
        let (endpoints, pins) = checkpoint.enrolment_material();
        assert!(endpoints.contains(&endpoint));
        assert_eq!(pins.len(), 4);
        let mut state = Self::placement_fixture(endpoint, pins[0].clone(), certificate);
        state.authorities = pins;
        state.with_placement_checkpoint(checkpoint.clone())
    }

    #[cfg(test)]
    pub(super) fn vm_pair_fixture(
        certificate: Issued,
        checkpoint: &Checkpoint,
        endpoints: Vec<SocketAddr>,
    ) -> Self {
        let (advertised, pins) = checkpoint.enrolment_material();
        let mut state = Self::placement_fixture(advertised[0], pins[0].clone(), certificate);
        state.authorities = pins;
        state.endpoints = endpoints;
        state.with_placement_checkpoint(checkpoint.clone())
    }

    /// An enrolled member pinned to `checkpoint`, contacting `endpoints` in
    /// that order, saved in `directory` as `join` leaves it.
    #[cfg(test)]
    pub(super) fn enrolled_fixture(
        directory: &Path,
        key: &KeyPair,
        certificate: Issued,
        checkpoint: &Checkpoint,
        endpoints: Vec<SocketAddr>,
    ) -> Self {
        let mut state = Self::vm_pair_fixture(certificate, checkpoint, endpoints);
        state.private_key = STANDARD.encode(key.serialize_der());
        state.write(directory, false).unwrap();
        state
    }

    /// This member while it knows one voter only.
    #[cfg(test)]
    pub(super) fn only_at(&self, endpoint: SocketAddr) -> Self {
        Self {
            endpoints: vec![endpoint],
            ..self.clone()
        }
    }

    /// This member once for each voter, with only that voter's addresses, in
    /// the order it contacts them.
    pub(super) fn for_each_voter(&self) -> Vec<Self> {
        let voter = |address: &SocketAddr| {
            let known = &self.checkpoint.as_ref()?.endpoints;
            known
                .iter()
                .find_map(|(voter, addresses)| addresses.contains(address).then_some(*voter))
        };
        let mut voters: Vec<(Option<Uuid>, Self)> = Vec::new();
        for address in &self.endpoints {
            let id = voter(address);
            if let Some((_, target)) = voters.iter_mut().find(|(known, _)| *known == id) {
                target.endpoints.push(*address);
            } else {
                let endpoints = vec![*address];
                let target = Self {
                    endpoints,
                    ..self.clone()
                };
                voters.push((id, target));
            }
        }
        voters.into_iter().map(|(_, target)| target).collect()
    }

    /// Moves a running execution to the control voters this member verified
    /// last, see [`HostRenewalTrust::follow`]. `None` when it already has
    /// them.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn follow_voters(
        &self,
        trust: &mut HostRenewalTrust,
        activate: impl FnMut(
            ConfigurationInput<'_>,
            ConfigurationInput<'_>,
        ) -> Result<(), SupervisorOutcome>,
    ) -> Option<Result<(), SupervisorOutcome>> {
        let current = self.checkpoint.as_ref()?.position.index;
        if current <= trust.configuration().roster.id.index {
            return None;
        }
        Some(match &self.renewal_handoff {
            Some(handoff) => trust.follow(handoff, activate),
            None => Err(SupervisorOutcome::WrongRenewalPolicy),
        })
    }

    /// The persisted checkpoint and certificate.
    #[cfg(test)]
    pub(super) fn pins(&self) -> (Option<&Checkpoint>, Option<&Issued>) {
        let certificate = match &self.phase {
            Phase::Active { certificate } => Some(certificate),
            Phase::Pending { .. } => None,
        };
        (self.checkpoint.as_ref(), certificate)
    }

    pub fn read(directory: &Path) -> Result<Option<Self>, Failure> {
        Self::read_from(directory, rustix::process::geteuid().as_raw())
    }

    /// Read the state that `account` keeps in `directory`.
    pub(super) fn read_from(directory: &Path, account: u32) -> Result<Option<Self>, Failure> {
        let state: Option<Self> = load_from(&directory.join(MEMBER_FILE), account)?;
        if state.as_ref().is_some_and(|state| {
            state.epoch == 0
                || state
                    .checkpoint
                    .as_ref()
                    .is_some_and(|pin| !state.accepts_checkpoint(pin))
        }) {
            return Err(local(
                "member checkpoint does not match the enrolment epoch",
            ));
        }
        Ok(state)
    }

    pub(super) fn endpoints(&self) -> &[SocketAddr] {
        &self.endpoints
    }

    /// The node enrolled in `directory`, as the files of `account` say it.
    #[cfg(target_os = "linux")]
    pub(super) fn subject_of(directory: &Path, account: u32) -> Result<Option<SubjectId>, Failure> {
        Self::read_from(directory, account)?
            .map(|state| Ok(state.local_identity()?.0))
            .transpose()
    }

    pub(crate) fn vm_placement(directory: &Path) -> Result<serde_json::Value, Failure> {
        let state = Self::read(directory)?.ok_or_else(|| local("node is not enrolled"))?;
        let (subject, _) = state.local_identity()?;
        let checkpoint = state
            .checkpoint
            .as_ref()
            .filter(|pin| pin.validates_pins(state.installation_id, &state.authorities))
            .ok_or_else(|| local("node has no verified control checkpoint"))?;
        Ok(serde_json::json!({
            "host": subject.actor(),
            "checkpoint": checkpoint,
            "images": [],
        }))
    }

    fn write(&self, directory: &Path, replace: bool) -> Result<(), Failure> {
        save(&directory.join(MEMBER_FILE), self, replace)
    }

    fn finish_enrolment(
        &mut self,
        directory: &Path,
        subject: SubjectId,
        certificate: Issued,
        trust: Trust,
        replace: bool,
    ) -> Result<(), Failure> {
        if trust
            .checkpoint
            .as_ref()
            .is_some_and(|pin| !self.accepts_checkpoint(pin))
        {
            return Err(local("initial checkpoint differs from the enrolment epoch"));
        }
        self.update_trust(trust, Some(&certificate))?;
        mesh::IdentityFile::open_or_create(directory, subject, self.pending_mesh_key.take())?;
        self.phase = Phase::Active { certificate };
        self.write(directory, replace)
    }

    /// The saved host enrolment beside a control replica of this node. It
    /// does not depend on which nodes vote now: the member follows them with
    /// its own pins, as on a host without a replica.
    pub(super) fn beside_replica(
        directory: &Path,
        subject: SubjectId,
        key: &KeyPair,
        epoch: u64,
    ) -> Result<Option<Self>, Failure> {
        let Some(state) = Self::read(directory)? else {
            return Ok(None);
        };
        let (enrolled, saved_key) = state.local_identity()?;
        if enrolled != subject
            || public_key(&saved_key) != public_key(key)
            || !state.accepts_epoch(Some(epoch))
        {
            return Err(local("member enrolment does not match this control node"));
        }
        Ok(Some(state))
    }

    /// Enrols the first voter as a host of its own control.
    pub(super) async fn bootstrap(
        directory: &Path,
        subject: SubjectId,
        private_key: &str,
        checkpoint: Checkpoint,
    ) -> Result<Self, HostEnrolmentFailure> {
        let key = key_from_base64(private_key)?;
        if let Some(state) = Self::beside_replica(directory, subject, &key, checkpoint.epoch)? {
            return Ok(state);
        }

        let (endpoints, authorities) = checkpoint.enrolment_material();
        if endpoints.is_empty() {
            return Err(local("first voter has no committed enrolment endpoint").into());
        }
        let (certificate, trust) = reanchor(&endpoints, &authorities, &key, subject)
            .await
            .map_err(|error| match error {
                Failure::Network
                | Failure::Local(CONTROL_ENDPOINT_UNREACHABLE | CONTROL_TLS_INCOMPLETE)
                | Failure::Api(
                    ErrorCode::RateLimited
                    | ErrorCode::Unavailable
                    | ErrorCode::EnrolmentUnavailable,
                ) => HostEnrolmentFailure::Retry(error),
                _ => HostEnrolmentFailure::Stop(error),
            })?;
        let certificate = certificate.ok_or_else(crypto_error)?;
        if trust.checkpoint.as_ref() != Some(&checkpoint) {
            return Err(HostEnrolmentFailure::Retry(local(
                "first voter enrolment checkpoint changed",
            )));
        }
        let mut state = Self {
            installation_id: subject.installation_id,
            node_id: subject.node_id,
            endpoints,
            authorities,
            epoch: checkpoint.epoch,
            _bundle_revision: 0,
            checkpoint: None,
            renewal_handoff: None,
            private_key: private_key.to_owned(),
            pending_mesh_key: None,
            phase: Phase::Active {
                certificate: certificate.clone(),
            },
        };
        check_issued(&state, &key, &certificate, Some(subject.incarnation))?;
        state.finish_enrolment(directory, subject, certificate, trust, false)?;
        Ok(state)
    }

    pub(super) fn local_identity(&self) -> Result<(SubjectId, KeyPair), Failure> {
        let Phase::Active { certificate } = &self.phase else {
            return Err(local("node enrolment must finish before control admission"));
        };
        let key = key_from_base64(&self.private_key)?;
        let subject = check_issued(self, &key, certificate, None)?.0;
        Ok((subject, key))
    }

    pub(crate) fn require_active(&self) -> Result<(), Failure> {
        self.local_identity().map(|_| ())
    }

    pub(crate) fn replication_identity(&self) -> Result<PeerIdentity, Failure> {
        self.local_identity()
            .map(|(subject, _)| subject.replication_identity())
    }

    pub(super) async fn control_admission(
        &mut self,
        directory: &Path,
    ) -> Result<Checkpoint, Failure> {
        let (subject, key) = self.local_identity()?;
        if !self.checkpoint.as_ref().is_some_and(|checkpoint| {
            checkpoint
                .peers
                .get(&subject.node_id)
                .is_some_and(|peer| peer.identity == subject.replication_identity())
        }) {
            contact(self, directory, &key, RENEW_BEFORE_SECONDS).await?;
        }
        self.checkpoint
            .clone()
            .ok_or_else(|| local("no verified control admission"))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn verified_checkpoint(&self) -> Result<&Checkpoint, Failure> {
        self.checkpoint.as_ref().ok_or_else(crypto_error)
    }
}

pub(crate) fn lock_state(directory: &Path) -> Result<std::fs::File, Failure> {
    let lock = lock_directory(directory)?;
    crate::state_backup::refuse_unfinished(directory)?;
    superseded::refuse(directory)?;
    Ok(lock)
}

/// Lock a state directory that a restore may still have to complete.
pub(crate) fn lock_directory(directory: &Path) -> Result<std::fs::File, Failure> {
    private_file::private_state_dir(directory).map_err(|_| {
        local("state directory must be private and use trusted, non-symlink parents")
    })?;
    let lock = private_file::open_private(&directory.join("daemon-state.lock"), true)
        .map_err(|_| local("could not open daemon state lock"))?;
    if lock
        .metadata()
        .map_err(|_| local("could not inspect daemon state lock"))?
        .uid()
        != rustix::process::geteuid().as_raw()
    {
        return Err(local("daemon state lock must belong to this user"));
    }
    lock.try_lock()
        .map_err(|_| local("the daemon state directory is already in use"))?;
    Ok(lock)
}

pub(crate) async fn join(args: Join) -> Result<serde_json::Value, Failure> {
    let source: Box<dyn Read> = match args.offer_file {
        Some(file) => Box::new(
            private_file::open_private(&file, false)
                .map_err(|_| local("could not open private join string file"))?,
        ),
        None => Box::new(std::io::stdin()),
    };
    let mut text = String::new();
    source
        .take((REPLY_LIMIT * 2 + 1) as u64)
        .read_to_string(&mut text)
        .map_err(|_| local("could not read join string"))?;
    let offer = Offer::decode(&text)?;
    let directory = crate::config::state_path(args.system, args.state_dir)?;
    let _lock = lock_state(&directory)?;
    for reserved in [
        "identity.json",
        "operator-setup.token",
        "control-ca.json",
        super::control::replica::BOOTSTRAP_FILE,
        "store",
        "state.sqlite3",
    ] {
        match directory.join(reserved).symlink_metadata() {
            Ok(_) => return Err(local("state directory already belongs to an installation")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(local("could not inspect daemon state directory")),
        }
    }

    let mut state = match MemberState::read(&directory)? {
        Some(state) => {
            if state.installation_id != offer.installation_id
                || !state.accepts_epoch(offer.epoch)
                || args.node_id.is_some_and(|node_id| state.node_id != node_id)
                || matches!(state.phase, Phase::Active { .. })
            {
                return Err(local("state directory already belongs to an installation"));
            }
            state
        }
        None => {
            let mesh = mesh::LocalKey::generate()?;
            let mesh_public_key = mesh.public_string();
            let state = MemberState {
                installation_id: offer.installation_id,
                node_id: args.node_id.unwrap_or_else(Uuid::new_v4),
                endpoints: offer.endpoints.clone(),
                authorities: offer.authorities.clone(),
                epoch: offer.epoch.unwrap_or_else(initial_epoch),
                _bundle_revision: 0,
                checkpoint: None,
                renewal_handoff: None,
                private_key: STANDARD.encode(key()?.serialize_der()),
                pending_mesh_key: Some(mesh),
                phase: Phase::Pending {
                    operation_id: Uuid::new_v4(),
                    previous_incarnation: args.previous_incarnation,
                    name: args.name.unwrap_or_else(|| "Joined node".into()),
                    inventory: canaverald::inventory(&directory, true)
                        .await
                        .map_err(Failure::Api)?,
                    mesh_public_key,
                },
            };
            state.write(&directory, false)?;
            #[cfg(test)]
            crash_boundary("pending");
            state
        }
    };
    let Phase::Pending {
        operation_id,
        previous_incarnation,
        name,
        inventory,
        mesh_public_key,
    } = &state.phase
    else {
        return Err(local("state directory already belongs to an installation"));
    };
    let key = key_from_base64(&state.private_key)?;
    let request = csr(&key, state.node_id)?;
    let mut stream = connect(&offer.endpoints, &offer.authorities, None).await?;
    let exporter = stream
        .get_ref()
        .1
        .export_keying_material([0; 32], EXPORTER, None)
        .map_err(|_| crypto_error())?;
    let mut request = Request::Enrol {
        epoch: offer.epoch,
        installation_id: state.installation_id,
        operation_id: *operation_id,
        previous_incarnation: *previous_incarnation,
        node_id: state.node_id,
        name: name.clone(),
        inventory: inventory.clone(),
        mesh_public_key: mesh_public_key.clone(),
        token: offer.token,
        csr: STANDARD.encode(request),
        proof: String::new(),
    };
    request.sign(&exporter, &key)?;
    let (issued, trust) = exchange(&mut stream, &request).await?;
    let certificate = issued.ok_or_else(crypto_error)?;
    let subject = check_issued(&state, &key, &certificate, None)?.0;
    state.endpoints = offer.endpoints;
    state.authorities = offer.authorities;
    state.finish_enrolment(&directory, subject, certificate, trust, true)?;
    #[cfg(test)]
    crash_boundary("certificate");
    Ok(
        serde_json::json!({"installationId": subject.installation_id, "nodeId": subject.node_id, "incarnation": subject.incarnation}),
    )
}

fn check_issued(
    state: &MemberState,
    key: &KeyPair,
    certificate: &Issued,
    previous_incarnation: Option<u64>,
) -> Result<(SubjectId, u64), Failure> {
    let (subject, enrolled, expires) = decode_claim(&leaf_der(&certificate.certificate)?)?;
    if subject.installation_id != state.installation_id
        || subject.node_id != state.node_id
        || certificate.subject.uri() != subject.uri()
        || enrolled != public_key(key)
        || previous_incarnation.is_some_and(|prior| subject.incarnation != prior)
    {
        return Err(crypto_error());
    }
    Ok((subject, expires))
}

const REFUSED_TRUST: &str = "control node offered a trust bundle or endpoints that differ from \
     this node's pins; keeping the pinned trust until the update carries verifiable commit proof";

/// How a member treats the trust view a control node returns.
#[derive(Debug, PartialEq, Eq)]
enum TrustView {
    /// The view matches the pinned authorities and endpoints.
    Pinned,
    /// The view differs, and the member kept its pins and endpoints.
    Refused,
}

fn same_members<T: PartialEq>(left: &[T], right: &[T]) -> bool {
    left.iter().all(|item| right.contains(item)) && right.iter().all(|item| left.contains(item))
}

impl MemberState {
    fn check_trust(&self, trust: &Trust, issued: Option<&Issued>) -> Result<TrustView, Failure> {
        if let Some(issued) = issued {
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots(&self.authorities)?),
                provider(),
            )
            .build()
            .map_err(|_| crypto_error())?;
            verifier
                .verify_client_cert(
                    &leaf_der(&issued.certificate)?,
                    &[],
                    rustls::pki_types::UnixTime::now(),
                )
                .map_err(|error| certificate_diagnostic(&error).unwrap_or_else(crypto_error))?;
        }
        Ok(
            if same_members(&trust.authorities, &self.authorities)
                && (trust.endpoints.is_empty() || same_members(&trust.endpoints, &self.endpoints))
                && trust.checkpoint.as_ref().is_none_or(|checkpoint| {
                    // The initial anchor has no signed predecessor. It may only
                    // describe the pinned epoch, stable voters and addresses.
                    self.accepts_checkpoint(checkpoint)
                        && checkpoint.voter_sets.len() == 1
                        && checkpoint.validates_pins(self.installation_id, &self.authorities)
                        && same_members(&checkpoint.enrolment_material().0, &self.endpoints)
                        && checkpoint
                            .voter_endpoints()
                            .iter()
                            .flatten()
                            .all(|address| self.endpoints.contains(address))
                })
            {
                TrustView::Pinned
            } else {
                TrustView::Refused
            },
        )
    }

    fn update_trust(&mut self, trust: Trust, issued: Option<&Issued>) -> Result<bool, Failure> {
        if self.checkpoint.is_some() {
            return Err(local(
                "control trust update requires a verified checkpoint chain",
            ));
        }
        if self.check_trust(&trust, issued)? == TrustView::Refused {
            return Ok(false);
        }
        if let Some(checkpoint) = trust.checkpoint {
            return self.adopt_checkpoint(checkpoint, issued);
        }
        Ok(false)
    }

    fn adopt_checkpoint(
        &mut self,
        checkpoint: Checkpoint,
        issued: Option<&Issued>,
    ) -> Result<bool, Failure> {
        if !self.accepts_checkpoint(&checkpoint) {
            return Err(local("control checkpoint differs from the enrolment epoch"));
        }
        let (endpoints, authorities) = checkpoint.enrolment_material();
        if endpoints.is_empty() {
            return Err(Failure::Api(ErrorCode::EnrolmentUnavailable));
        }
        check_issuer(&authorities, issued)?;
        let changed = self.checkpoint.as_ref() != Some(&checkpoint);
        self.authorities = authorities;
        self.endpoints = endpoints;
        self.checkpoint = Some(checkpoint);
        Ok(changed)
    }

    /// The control node that answered is behind the one this machine follows.
    /// Show it why, so that it stops if a restored one took its place.
    async fn show_newer(&self) {
        let newest = self
            .renewal_handoff
            .as_ref()
            .and_then(|path| path.steps.last())
            .filter(|step| self.checkpoint.as_ref() == Some(&step.checkpoint));
        if let Some(proof) = newest.cloned() {
            let _ = superseded::show(&self.endpoints, &self.authorities, proof).await;
        }
    }

    fn remember_renewal_path(
        &mut self,
        anchor: &Checkpoint,
        steps: Vec<Proof>,
    ) -> Result<(), Failure> {
        if steps.is_empty() {
            return Ok(());
        }
        let mut path = self
            .renewal_handoff
            .take()
            .filter(|path| {
                path.steps
                    .last()
                    .is_some_and(|step| step.checkpoint == *anchor)
            })
            .unwrap_or_else(|| RosterHandoff {
                anchor: anchor.clone(),
                steps: Vec::new(),
            });
        path.steps.extend(steps);
        while path.steps.len() > canaverald::control_proof::RETAINED_STEPS {
            path.anchor = path.steps.remove(0).checkpoint;
        }
        self.renewal_handoff = Some(path);
        // Fit the replayable suffix into the existing private state limit.
        // A supervisor behind the retained anchor runs out its old deadline.
        while serde_json::to_vec(self).map_err(|_| crypto_error())?.len() > REPLY_LIMIT * 2 {
            let Some(path) = self.renewal_handoff.as_mut() else {
                break;
            };
            path.anchor = path.steps.remove(0).checkpoint;
            if path.steps.is_empty() {
                self.renewal_handoff = None;
            }
        }
        Ok(())
    }
}

fn check_issuer(authorities: &[PublicControlCa], issued: Option<&Issued>) -> Result<(), Failure> {
    if let Some(issued) = issued {
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots(authorities)?),
            provider(),
        )
        .build()
        .map_err(|_| crypto_error())?;
        verifier
            .verify_client_cert(
                &leaf_der(&issued.certificate)?,
                &[],
                rustls::pki_types::UnixTime::now(),
            )
            .map_err(|error| certificate_diagnostic(&error).unwrap_or_else(crypto_error))?;
    }
    Ok(())
}

/// How long the other voters may still answer once a step has enough
/// signatures. They can only add one, or reveal a conflicting step.
const LATE_SIGNERS: Duration = Duration::from_millis(250);

async fn verify_update(
    anchor: &Checkpoint,
    latest: &Checkpoint,
    key: &KeyPair,
    certificate: &Issued,
) -> Result<Vec<Proof>, Failure> {
    let fork = || local("conflicting control checkpoint chain");
    let unavailable = || local("control checkpoint quorum evidence is unavailable");
    anchor.validate().map_err(|_| fork())?;
    latest.validate().map_err(|_| fork())?;
    let mut verified = anchor.clone();
    let mut steps = Vec::new();
    let key = Arc::new(key.serialize_der());
    let certificate = Arc::new(certificate.clone());
    for _ in 0..=canaverald::control_proof::RETAINED_STEPS {
        if verified == *latest {
            return Ok(steps);
        }
        if verified.position.index >= latest.position.index
            || verified.installation_id != latest.installation_id
            || verified.epoch != latest.epoch
        {
            return Err(fork());
        }
        let (_, authorities) = verified.enrolment_material();
        let mut queries = tokio::task::JoinSet::new();
        let authorities = Arc::new(authorities);
        // Only a verified step can supply new addresses for the next request.
        let mut endpoints = verified.voter_endpoints();
        endpoints.sort_unstable();
        endpoints.dedup();
        for endpoints in endpoints {
            let key = Arc::clone(&key);
            let certificate = Arc::clone(&certificate);
            let authorities = Arc::clone(&authorities);
            let anchor = verified.position;
            queries.spawn(async move {
                let key = KeyPair::try_from(key.as_slice()).map_err(|_| crypto_error())?;
                let mut stream =
                    connect(&endpoints, &authorities, Some((&key, &certificate))).await?;
                write_frame(&mut stream, &Request::Checkpoint { anchor }, REQUEST_LIMIT).await?;
                match read_frame(&mut stream, REPLY_LIMIT).await? {
                    Reply::Checkpoint { proof } => Ok(proof),
                    _ => Err(crypto_error()),
                }
            });
        }
        let mut candidates: Vec<Proof> = Vec::new();
        let mut settled = None;
        loop {
            // A voter that hangs must not use up the time for the next steps.
            let reply = match settled {
                Some(until) => tokio::time::timeout_at(until, queries.join_next())
                    .await
                    .ok()
                    .flatten(),
                None => queries.join_next().await,
            };
            let Some(reply) = reply else {
                break;
            };
            if let Ok(Ok(Some(proof))) = reply {
                if proof.signatures.is_empty()
                    || proof.signatures.len() > 32
                    || !proof
                        .signatures
                        .keys()
                        .all(|id| proof.has_valid_signature(&verified, *id))
                {
                    continue;
                }
                if let Some(candidate) = candidates
                    .iter_mut()
                    .find(|candidate| candidate.checkpoint == proof.checkpoint)
                {
                    for (id, signature) in proof.signatures {
                        candidate.signatures.entry(id).or_insert(signature);
                    }
                } else {
                    candidates.push(proof);
                }
                if settled.is_none()
                    && candidates
                        .iter()
                        .any(|candidate| candidate.verify(&verified).is_ok())
                {
                    settled = Some(tokio::time::Instant::now() + LATE_SIGNERS);
                }
            }
        }
        let mut passed = candidates
            .into_iter()
            .filter(|proof| proof.verify(&verified).is_ok());
        let next = passed.next().ok_or_else(unavailable)?;
        if passed.next().is_some() || next.checkpoint.position.index <= verified.position.index {
            return Err(fork());
        }
        verified = next.checkpoint.clone();
        steps.push(next);
    }
    Err(unavailable())
}

/// How much a failed voter tells about why no voter answered. A missing quorum
/// is the answer only when all of them say so: another failure can mean that
/// this member needs a new certificate.
fn tells(failure: &Failure) -> u8 {
    match failure {
        Failure::Api(_) => 0,
        Failure::Local(canaverald::CONTAINER_RENEWAL_DISABLED) => 1,
        Failure::Local(CONTROL_ENDPOINT_UNREACHABLE) => 2,
        Failure::Local(CONTROL_TLS_INCOMPLETE) | Failure::Network => 3,
        _ => 4,
    }
}

/// Asks each voter until one can answer. A voter that lost its quorum, or that
/// a change removed, still completes TLS and then answers `unavailable`. Any
/// other refusal is final.
async fn any_voter<T, F>(
    endpoints: &[SocketAddr],
    mut ask: impl FnMut(SocketAddr) -> F,
) -> Result<T, Failure>
where
    F: std::future::Future<Output = Result<T, Failure>>,
{
    first_voter(endpoints, Duration::MAX, |endpoint| ask(*endpoint)).await
}

/// How long a voter may take to answer a read before the next one is asked as
/// well. A name in a container waits for that read.
pub(super) const NEXT_VOTER: Duration = Duration::from_millis(300);
/// An early report waits this long after the last one. Control refuses two
/// within five seconds, by the clock of whichever voter receives them.
const REPORT_SPACING: Duration = Duration::from_secs(6);

/// Like [`any_voter`], but also asks the next voter once one takes longer than
/// `patience`, and takes the first answer.
pub(super) async fn first_voter<'a, V, T, F>(
    voters: &'a [V],
    patience: Duration,
    mut ask: impl FnMut(&'a V) -> F,
) -> Result<T, Failure>
where
    F: std::future::Future<Output = Result<T, Failure>>,
{
    use futures_util::{StreamExt, stream::FuturesUnordered};

    let mut waiting = voters.iter();
    let mut asked = FuturesUnordered::new();
    let mut failure = None;
    loop {
        asked.extend(waiting.next().map(&mut ask));
        let patience = if waiting.len() == 0 {
            Duration::MAX
        } else {
            patience
        };
        match tokio::time::timeout(patience, asked.next()).await {
            Err(_) => {}
            Ok(None) => {
                return Err(failure.unwrap_or_else(|| local(CONTROL_ENDPOINT_UNREACHABLE)));
            }
            Ok(Some(Err(error))) if !matches!(error, Failure::Api(code) if code != ErrorCode::Unavailable) => {
                if failure
                    .as_ref()
                    .is_none_or(|kept| tells(&error) >= tells(kept))
                {
                    failure = Some(error);
                }
            }
            Ok(Some(answer)) => return answer,
        }
    }
}

async fn reanchor(
    endpoints: &[SocketAddr],
    authorities: &[PublicControlCa],
    key: &KeyPair,
    subject: SubjectId,
) -> Result<(Option<Issued>, Trust), Failure> {
    let mut stream = connect(endpoints, authorities, None).await?;
    let exporter = stream
        .get_ref()
        .1
        .export_keying_material([0; 32], EXPORTER, None)
        .map_err(|_| crypto_error())?;
    let mut request = Request::Reanchor {
        subject,
        csr: STANDARD.encode(csr(key, subject.node_id)?),
        proof: String::new(),
    };
    request.sign(&exporter, key)?;
    let (certificate, trust) = exchange(&mut stream, &request).await?;
    Ok((Some(certificate.ok_or_else(crypto_error)?), trust))
}

/// One member report, which also reads the control voters again.
#[cfg(test)]
pub(super) async fn report_once(
    state: &mut MemberState,
    directory: &Path,
    key: &KeyPair,
    inventory: NodeInventory,
) -> Result<(), Failure> {
    let inventory = std::future::ready(Ok(inventory));
    contact_with(state, directory, key, 0, inventory)
        .await
        .map(drop)
}

async fn contact(
    state: &mut MemberState,
    directory: &Path,
    key: &KeyPair,
    renew_before: u64,
) -> Result<TrustView, Failure> {
    contact_with(
        state,
        directory,
        key,
        renew_before,
        canaverald::host_inventory(directory, false),
    )
    .await
}

async fn contact_with(
    state: &mut MemberState,
    directory: &Path,
    key: &KeyPair,
    renew_before: u64,
    inventory: impl std::future::Future<Output = Result<NodeInventory, ErrorCode>>,
) -> Result<TrustView, Failure> {
    let Phase::Active { certificate } = &state.phase else {
        return Err(crypto_error());
    };
    let (subject, expiry) = check_issued(state, key, certificate, None)?;
    let now = now();
    let authorities = &state.authorities;
    let reanchor = || {
        any_voter(&state.endpoints, |endpoint| async move {
            reanchor(&[endpoint], authorities, key, subject).await
        })
    };
    let result = if expiry <= now {
        reanchor().await
    } else {
        let inventory = inventory.await.map_err(Failure::Api)?;
        let request = &Request::Report {
            inventory,
            renew: expiry.saturating_sub(now) <= renew_before,
            confirmed: state.checkpoint.as_ref().map(|anchor| anchor.position),
        };
        let report = any_voter(&state.endpoints, |endpoint| async move {
            let mut stream = connect(&[endpoint], authorities, Some((key, certificate))).await?;
            exchange(&mut stream, request).await
        });
        match report.await {
            Err(Failure::Api(code)) if code != ErrorCode::InvalidCredentials => {
                Err(Failure::Api(code))
            }
            Err(_) => reanchor().await,
            ok => ok,
        }
    };
    let (renewed, trust) = result?;
    if let Some(certificate) = &renewed {
        check_issued(state, key, certificate, Some(subject.incarnation))?;
    }
    let mut updated = state.clone();
    // A member enrols without a checkpoint and adopts its first one here.
    let unanchored_view = if state.checkpoint.is_none() {
        state.check_trust(&trust, renewed.as_ref())?
    } else {
        TrustView::Pinned
    };
    let changed = if let Some(anchor) = &state.checkpoint {
        let latest = trust
            .checkpoint
            .ok_or_else(|| local("control checkpoint is missing"))?;
        if latest.position.term < anchor.position.term {
            state.show_newer().await;
        }
        let steps = tokio::time::timeout(
            DEADLINE,
            verify_update(
                anchor,
                &latest,
                key,
                renewed.as_ref().unwrap_or(certificate),
            ),
        )
        .await
        .map_err(|_| Failure::Network)??;
        let changed = updated.adopt_checkpoint(latest, renewed.as_ref())?;
        updated.remember_renewal_path(anchor, steps)?;
        changed
    } else {
        updated.update_trust(trust, renewed.as_ref())?
    };
    let rotated = renewed.is_some();
    if let Some(certificate) = renewed {
        updated.phase = Phase::Active { certificate };
    }
    if changed || rotated {
        updated.write(directory, true)?;
        *state = updated;
    }
    Ok(unanchored_view)
}

#[derive(Default)]
pub(crate) struct MemberServices {
    /// This control node leaves its volumes to its host executor. A host
    /// without a control role always does.
    pub executor_volumes: bool,
    pub protected_execution: Option<HostHeartbeats>,
    pub ingress: Option<Arc<dyn canaverald::ingress::Platform>>,
}

/// The D106 return trial's pin of the surviving control node: the server's
/// leaf must chain to the one control CA that the returning node's own last
/// admitted checkpoint recorded for that node, and name a voter of it.
#[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
pub(super) fn lab_pinned_voter(
    stream: &Connection,
    installation: Uuid,
    checkpoint: &Checkpoint,
) -> Result<NodeActor, Failure> {
    let (_, authorities) = checkpoint.enrolment_material();
    pinned_voter(stream, installation, &authorities, Some(checkpoint))
}

#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) mod host_trust;
#[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
mod lab_proof10;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) mod vm_sessions;

/// The latest watched member state, only while it keeps the lane's startup
/// pin. A state naming another epoch is refused, never adopted.
pub(super) fn pinned_state(
    latest: &tokio::sync::watch::Receiver<MemberState>,
    epoch: AuthorityEpoch,
) -> Result<MemberState, Failure> {
    let state = latest.borrow().clone();
    if epoch.admits(state.epoch) {
        Ok(state)
    } else {
        Err(local("member state changed epoch while running"))
    }
}

pub(crate) async fn run_member(
    mut state: MemberState,
    directory: &Path,
    runtime: &Path,
    renew_before: u64,
    mesh: mesh::MemberMesh,
    services: MemberServices,
    shutdown: impl std::future::Future<Output = ()>,
) -> Result<(), Failure> {
    if matches!(state.phase, Phase::Pending { .. }) {
        return Err(local(
            "node enrolment is pending; repeat join with the original join string",
        ));
    }
    let epoch = state.operating_epoch()?;
    let key = key_from_base64(&state.private_key)?;
    let subject = state.local_identity()?.0;
    let (observed, latest) = tokio::sync::watch::channel(state.clone());
    let (cut_off, report_soon) = tokio::sync::watch::channel(());
    let cut_off = &cut_off;
    let mesh_latest = latest.clone();
    let backup_latest = latest.clone();
    let vm_latest = latest.clone();
    let vm_probe = mesh.probe.clone();
    let placement_latest = latest.clone();
    let ingress_probe = mesh.probe.clone();
    let ingress_latest = latest.clone();
    #[cfg(target_os = "linux")]
    let executor = super::executor::configured(subject);
    #[cfg(target_os = "linux")]
    let executor = executor.as_deref();
    #[cfg(not(target_os = "linux"))]
    let executor = None;
    let key = &key;
    let executor_volumes = services.executor_volumes;
    let ended = tokio::select! {
        _ = shutdown => Ok(()),
        _ = report_inventory(&mut state, directory, key, renew_before, executor_volumes, observed, report_soon) => Ok(()),
        _ = mesh::drive_pinned(mesh.config, directory, runtime, subject, epoch, Some(mesh.requests), || mesh_latest.borrow().endpoints.clone(), |request| {
            let state = pinned_state(&mesh_latest, epoch);
            async move { noticed(cut_off, contact_mesh(&state?, key, request).await) }
        }) => Ok(()),
        _ = copies::follow(directory, subject.installation_id, async |request| {
            contact_backup(&pinned_state(&backup_latest, epoch)?, key, request).await
        }) => Ok(()),
        _ = super::placement::run_member(directory, subject, epoch, mesh.probe, executor, |request, probe| {
            let state = pinned_state(&placement_latest, epoch);
            async move { contact_placement(&state?, key, request, probe).await }
        }) => Ok(()),
        _ = super::simulators::drive(directory, subject) => Ok(()),
        _ = async {
            #[cfg(target_os = "linux")]
            vm_sessions::drive(vm_latest, key, subject, vm_probe).await;
            #[cfg(not(target_os = "linux"))]
            let _ = (vm_latest, vm_probe);
            std::future::pending::<()>().await;
        } => Ok(()),
        _ = super::ingress::drive(
            directory, subject, services.ingress,
            |controller| mesh::probe_live_grant(&ingress_probe, controller),
            |request| {
                let state = pinned_state(&ingress_latest, epoch);
                async move { contact_ingress(&state?, key, request).await }
            },
        ) => Ok(()),
        _ = async {
            if let Some(execution) = services.protected_execution {
                drive_heartbeats(execution, latest, key, epoch).await;
            } else {
                std::future::pending::<()>().await;
            }
        } => Ok(()),
    };
    super::simulators::recordings_ended().await;
    ended
}

pub(super) async fn contact_mesh(
    state: &MemberState,
    key: &KeyPair,
    request: mesh::Request,
) -> Result<mesh::Plan, Failure> {
    let Phase::Active { certificate } = &state.phase else {
        return Err(crypto_error());
    };
    let voters = state.for_each_voter();
    let exchange = async |message| {
        let message = &message;
        first_voter(&voters, NEXT_VOTER, |voter| async move {
            let identity = Some((key, certificate));
            let mut stream = connect(&voter.endpoints, &voter.authorities, identity).await?;
            write_frame(&mut stream, message, REQUEST_LIMIT).await?;
            match read_frame(&mut stream, mesh::REPLY_BYTES).await? {
                Reply::MeshV1 { plan } => Ok(plan),
                Reply::Rejected { code } => Err(Failure::Api(code)),
                _ => Err(crypto_error()),
            }
        })
        .await
    };
    match exchange(Request::MeshV2 {
        request: request.clone(),
    })
    .await
    {
        Err(Failure::Network) => exchange(Request::MeshV1 { request }).await,
        result => result,
    }
}

async fn contact_backup(
    state: &MemberState,
    key: &KeyPair,
    request: copies::Request,
) -> Result<Option<(copies::Part, Vec<u8>)>, Failure> {
    let Phase::Active { certificate } = &state.phase else {
        return Err(crypto_error());
    };
    let mut stream = connect(
        &state.endpoints,
        &state.authorities,
        Some((key, certificate)),
    )
    .await?;
    placement_voter(
        &stream,
        state.installation_id,
        &state.authorities,
        state.checkpoint.as_ref(),
    )?;
    tokio::time::timeout(DEADLINE, async {
        write_frame(&mut stream, &Request::BackupV1 { request }, REQUEST_LIMIT).await?;
        let part = match read_frame(&mut stream, REPLY_LIMIT).await? {
            Reply::BackupV1 { part } => part,
            Reply::Rejected { code } => return Err(Failure::Api(code)),
            _ => return Err(crypto_error()),
        };
        let Some(part) = part else { return Ok(None) };
        if part.length > copies::PART_BYTES {
            return Err(crypto_error());
        }
        let mut bytes = vec![0; part.length as usize];
        stream
            .read_exact(&mut bytes)
            .await
            .map_err(|_| Failure::Network)?;
        Ok(Some((part, bytes)))
    })
    .await
    .map_err(|_| Failure::Network)?
}

/// Asks for an early report when no voter would answer this host. Its request
/// for the network plan shows that, because any voter can answer it. Requests
/// for work fail all the time beside several voters, and would use the early
/// report up.
fn noticed(
    cut_off: &tokio::sync::watch::Sender<()>,
    plan: Result<mesh::Plan, Failure>,
) -> Result<mesh::Plan, Failure> {
    let cut = matches!(
        plan,
        Err(Failure::Network
            | Failure::Local(CONTROL_ENDPOINT_UNREACHABLE | CONTROL_TLS_INCOMPLETE)
            | Failure::Api(ErrorCode::Unavailable | ErrorCode::InvalidCredentials))
    );
    if cut {
        cut_off.send_replace(());
    }
    plan
}

/// When a host reports: every interval, and early when it is cut off.
///
/// The report tells it who controls the cluster now, and gives it a new
/// certificate when the voter that issued the last one left. One early report
/// for each interval is enough for that, also in a long outage. The next
/// ordinary one then waits a whole interval.
struct ReportTurns {
    interval: tokio::time::Interval,
    soon: tokio::sync::watch::Receiver<()>,
    early_from: tokio::time::Instant,
}

impl ReportTurns {
    fn new(soon: tokio::sync::watch::Receiver<()>) -> Self {
        let mut interval = tokio::time::interval(REPORT_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self {
            interval,
            soon,
            early_from: tokio::time::Instant::now(),
        }
    }

    async fn next(&mut self) {
        let Self {
            interval,
            soon,
            early_from,
        } = self;
        // The caller comes back when the last report has ended.
        let from = (*early_from).max(tokio::time::Instant::now() + REPORT_SPACING);
        let early = async {
            tokio::time::sleep_until(from).await;
            if soon.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            () = early => {
                interval.reset();
                *early_from = tokio::time::Instant::now() + REPORT_INTERVAL;
            }
            _ = interval.tick() => {}
        }
        self.soon.mark_unchanged();
    }
}

pub(super) async fn report_inventory(
    state: &mut MemberState,
    directory: &Path,
    key: &KeyPair,
    renew_before: u64,
    executor_volumes: bool,
    observed: tokio::sync::watch::Sender<MemberState>,
    soon: tokio::sync::watch::Receiver<()>,
) {
    let mut turns = ReportTurns::new(soon);
    let mut failed = false;
    let mut connected = false;
    let mut refused = false;
    loop {
        turns.next().await;
        let inventory = canaverald::host_inventory(directory, executor_volumes);
        let result = contact_with(state, directory, key, renew_before, inventory).await;
        let success = result.is_ok();
        match result {
            Err(error) if !failed => {
                let condition =
                    control_contact_condition(&error).unwrap_or("node_inventory_contact_failed");
                tracing::warn!(condition, %error, "node inventory contact failed");
            }
            Ok(TrustView::Refused) if !refused => {
                tracing::warn!("{REFUSED_TRUST}");
                refused = true;
            }
            Ok(TrustView::Pinned) => refused = false,
            _ => {}
        }
        if success && !connected {
            tracing::info!("node inventory contact established");
            connected = true;
        } else if success && failed {
            tracing::info!("node inventory contact restored");
        }
        if success {
            observed.send_replace(state.clone());
        }
        failed = !success;
    }
}

async fn drive_heartbeats(
    execution: HostHeartbeats,
    latest: tokio::sync::watch::Receiver<MemberState>,
    key: &KeyPair,
    epoch: AuthorityEpoch,
) {
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut worker = HeartbeatWorker::default();
    let clock = BootClock::open();
    loop {
        heartbeat.tick().await;
        let Ok(state) = pinned_state(&latest, epoch) else {
            continue;
        };
        if tokio::time::timeout(
            HEARTBEAT_INTERVAL,
            renewal_tick(&execution, &state, key, clock.as_ref(), &mut worker),
        )
        .await
        .is_err()
        {
            worker.condition(ContactFailure::Timeout);
        }
    }
}

#[derive(Default)]
struct PendingHeartbeat {
    challenge: Option<u64>,
    submitted_term: Option<u64>,
}

#[derive(Default)]
pub(super) struct HeartbeatWorker {
    pending: PendingHeartbeat,
    activated: Option<Position>,
    next_endpoint: usize,
    preferred: Option<SocketAddr>,
    failures: BTreeMap<ContactFailure, u64>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum ContactFailure {
    NoVerifiedControl,
    NoControlEndpoints,
    SupervisorUnavailable,
    ClockUnavailable,
    Timeout,
    Tls,
    Transport,
    Malformed,
    RejectedHint,
    StaleTerm,
    Refused(renewal::Refused),
    SignedRefusal,
    RateLimited,
    Rejected,
}

impl ContactFailure {
    fn blocks_future_continuation(self) -> bool {
        matches!(
            self,
            Self::Refused(
                renewal::Refused::NotAdmitted | renewal::Refused::RenewalMembershipChanged
            )
        )
    }

    fn prefer(self, later: Self) -> Self {
        // Keep the first refusal that also bars future promise rounds.
        // Otherwise, prefer failures that prevent continuation this round
        // over transient failures, and use the latest failure within each class.
        if self.blocks_future_continuation()
            || (!self.allows_continuation() && later.allows_continuation())
        {
            self
        } else {
            later
        }
    }

    fn allows_continuation(self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::Transport
                | Self::Refused(renewal::Refused::Unavailable | renewal::Refused::NotLeader)
        )
    }
}

impl HeartbeatWorker {
    #[cfg(test)]
    pub(super) fn check_transient_renewal_failure(&self) {
        assert!(
            !self.failures.is_empty()
                && self.failures.keys().all(|failure| {
                    matches!(
                        failure,
                        ContactFailure::Refused(renewal::Refused::Unavailable)
                            | ContactFailure::Timeout
                    )
                }),
            "unexpected renewal contact failures: {:?}",
            self.failures
        );
    }

    fn condition(&mut self, condition: ContactFailure) {
        let count = self.failures.entry(condition).or_default();
        *count = count.saturating_add(1);
        if count.is_power_of_two() {
            tracing::warn!(?condition, count = *count, "lease renewal contact failed");
        }
    }
}

async fn renewal_tick(
    execution: &HostHeartbeats,
    state: &MemberState,
    key: &KeyPair,
    clock: Option<&BootClock>,
    worker: &mut HeartbeatWorker,
) {
    if let Some((checkpoint, handoff)) = state
        .checkpoint
        .as_ref()
        .zip(state.renewal_handoff.as_ref())
    {
        if worker.activated != Some(checkpoint.position) {
            // The member's own verified chain fixes the epoch it activates in.
            let epoch = AuthorityEpoch::of_verified_checkpoint(checkpoint);
            let activated = match epoch {
                Some(epoch)
                    if handoff
                        .steps
                        .last()
                        .is_some_and(|step| step.checkpoint == *checkpoint) =>
                {
                    matches!(
                        execution.activate_roster(handoff, epoch).await,
                        Some(Ok(()))
                    )
                }
                _ => false,
            };
            if !activated {
                worker.condition(ContactFailure::SupervisorUnavailable);
                return;
            }
            worker.activated = Some(checkpoint.position);
            worker.pending = PendingHeartbeat::default();
        }
    }
    let request = match execution.record_request(worker.pending.challenge).await {
        Some(Ok(request)) => request,
        Some(Err(SupervisorOutcome::NoOutstandingRequest))
            if worker.pending.challenge.is_some() =>
        {
            worker.pending = PendingHeartbeat::default();
            let Some(Ok(request)) = execution.record_request(None).await else {
                worker.condition(ContactFailure::SupervisorUnavailable);
                return;
            };
            request
        }
        _ => {
            worker.condition(ContactFailure::SupervisorUnavailable);
            return;
        }
    };
    worker.pending.challenge = Some(request.request.challenge);
    if let Some(reply) = submit_heartbeat(state, key, request, clock, worker).await {
        execution.deliver(reply).await;
        worker.pending = PendingHeartbeat::default();
    }
}

struct HeartbeatContact<'a> {
    identity: (&'a KeyPair, &'a Issued),
    checkpoint: &'a Checkpoint,
    roster: canaveral_supervisor::renewal::Roster,
    roots: Vec<PublicControlCa>,
    heartbeat: Heartbeat,
    envelope: String,
}

pub(super) async fn submit_heartbeat(
    state: &MemberState,
    key: &KeyPair,
    heartbeat: Heartbeat,
    clock: Option<&BootClock>,
    worker: &mut HeartbeatWorker,
) -> Option<VerifiedEnvelope> {
    Some(
        submit_heartbeat_wire(state, key, heartbeat, clock, worker)
            .await
            .ok()?
            .verified,
    )
}

/// The member's renewal roster. Its locally verified chain fixes the epoch:
/// every step of that chain stays in the epoch of its anchor.
fn verified_renewal_roster(
    checkpoint: &Checkpoint,
) -> Option<canaveral_supervisor::renewal::Roster> {
    renewal_roster_from_verified_checkpoint(
        checkpoint,
        AuthorityEpoch::of_verified_checkpoint(checkpoint)?,
    )
}

struct HeartbeatReply {
    verified: VerifiedEnvelope,
    #[cfg(any(target_os = "linux", test))]
    signed: super::supervisor::SignedRenewal,
}

async fn submit_heartbeat_wire(
    state: &MemberState,
    key: &KeyPair,
    heartbeat: Heartbeat,
    clock: Option<&BootClock>,
    worker: &mut HeartbeatWorker,
) -> Result<HeartbeatReply, ContactFailure> {
    let setup = || {
        let Phase::Active { certificate } = &state.phase else {
            return None;
        };
        let checkpoint = state.checkpoint.as_ref()?;
        let roster = verified_renewal_roster(checkpoint)?;
        let roots = roster
            .keys
            .keys()
            .map(|id| checkpoint.authorities.get(id).cloned())
            .collect::<Option<Vec<_>>>()?;
        Some(HeartbeatContact {
            identity: (key, certificate),
            checkpoint,
            roster,
            roots,
            heartbeat,
            envelope: STANDARD.encode(Message::Request(heartbeat).encode().ok()?),
        })
    };
    let Some(contact) = setup() else {
        worker.condition(ContactFailure::NoVerifiedControl);
        return Err(ContactFailure::NoVerifiedControl);
    };
    let mut endpoints = state.endpoints.clone();
    if endpoints.is_empty() {
        worker.condition(ContactFailure::NoControlEndpoints);
        return Err(ContactFailure::NoControlEndpoints);
    }
    let count = endpoints.len();
    endpoints.rotate_left(worker.next_endpoint % count);
    worker.next_endpoint = (worker.next_endpoint + 1) % count;
    if let Some(index) = endpoints
        .iter()
        .position(|address| Some(*address) == worker.preferred)
    {
        endpoints[..=index].rotate_right(1);
    }
    let budget = renewal::contact_budget();
    let schedule = ContactSchedule::new(tokio::time::Instant::now(), budget, count);
    let mut last_failure = ContactFailure::Timeout;
    // This scheduling hint includes a leader even if its second connection
    // never completed. Only pending.submitted_term records submissions.
    let mut highest_ready = None;
    for (tried, endpoint) in endpoints.into_iter().enumerate() {
        let Some((origin, now)) = clock.and_then(BootClock::sample_non_decreasing) else {
            worker.condition(ContactFailure::ClockUnavailable);
            return Err(last_failure.prefer(ContactFailure::ClockUnavailable));
        };
        let remaining = now
            .0
            .checked_sub(heartbeat.request.sent.0)
            .filter(|_| origin == heartbeat.request.origin.boot)
            .and_then(|age| heartbeat.policy.duration.0.checked_sub(age));
        let Some(remaining) = remaining else {
            worker.condition(ContactFailure::ClockUnavailable);
            return Err(last_failure.prefer(ContactFailure::ClockUnavailable));
        };
        let Some(window) = schedule.window(
            tokio::time::Instant::now(),
            tried,
            Duration::from_nanos(remaining),
        ) else {
            // The overall contact budget is spent. Untried endpoints wait
            // for the next round rather than extend this one.
            break;
        };
        // The attempt bounds its own discovery and submission; this only
        // backs up the round's deadline.
        let result = tokio::time::timeout_at(
            window.end,
            contact.attempt(
                endpoint,
                window,
                &mut worker.pending,
                &mut worker.preferred,
                &mut highest_ready,
            ),
        )
        .await;
        let failure = match result {
            Ok(Ok(reply)) => {
                if matches!(reply.verified.message(), Message::Refusal(_)) {
                    worker.condition(ContactFailure::SignedRefusal);
                }
                if matches!(
                    reply.verified.message(),
                    Message::Refusal(refusal)
                        if refusal.reason == canaveral_supervisor::renewal::RefusalReason::NotLeader
                ) && !last_failure.allows_continuation()
                {
                    return Err(last_failure);
                }
                return Ok(reply);
            }
            Ok(Err(failure)) => failure,
            Err(_) => ContactFailure::Timeout,
        };
        worker.condition(failure);
        if matches!(
            failure,
            ContactFailure::Refused(
                renewal::Refused::RequestExpired
                    | renewal::Refused::AlreadyRecorded
                    | renewal::Refused::RequestConflict
            )
        ) {
            worker.pending = PendingHeartbeat::default();
            return Err(last_failure.prefer(failure));
        }
        last_failure = last_failure.prefer(failure);
    }
    Err(last_failure)
}

/// How one heartbeat round spends its single contact budget.
///
/// The round ends at one deadline. Each endpoint first gets a fair share of
/// what is left for discovery: the probe, and one hinted probe of the leader
/// it names. A probe that returns `RenewalReady` for an acceptable term is
/// a contact authenticated over TLS as the leader of that term. Its
/// submission may then run until the round's deadline, less one equal share
/// that stays for the endpoints not yet tried, so a dead or deposed leader
/// still leaves time to find its successor. That fallback share belongs to
/// the successor: a leader that answers `RenewalReady` for a term above every
/// acceptable Ready term seen this round may use the rest of the round
/// once keeping the share back would leave it less than a share of its own.
/// Discovery at each endpoint stays bounded by its equal part of what is
/// left, so a stalled probe never takes the other endpoints' time. Nothing
/// here extends the lease, the round or any control-side check: every window
/// ends at the earlier of the round's deadline and the heartbeat's own lease
/// deadline.
#[derive(Clone, Copy, Debug)]
struct ContactSchedule {
    end: tokio::time::Instant,
    share: Duration,
    count: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ContactWindow {
    discovery: tokio::time::Instant,
    submission: tokio::time::Instant,
    /// The round's deadline, capped by the heartbeat's lease deadline.
    end: tokio::time::Instant,
    share: Duration,
}

impl ContactWindow {
    /// When the submission to a leader that answered `RenewalReady` for
    /// `term` at `ready` must end. `superseded` is the highest acceptable
    /// Ready term seen so far in this round. Only a higher term is a newly
    /// confirmed successor; the same leader reached again keeps the ordinary
    /// window.
    fn submission_deadline(
        &self,
        ready: tokio::time::Instant,
        term: u64,
        superseded: Option<u64>,
    ) -> tokio::time::Instant {
        let successor = superseded.is_some_and(|previous| term > previous);
        if successor && self.end.saturating_duration_since(ready) <= self.share.saturating_mul(2) {
            self.end
        } else {
            self.submission
        }
    }
}

impl ContactSchedule {
    fn new(start: tokio::time::Instant, budget: Duration, count: usize) -> Self {
        let count = count.max(1);
        Self {
            end: start + budget,
            share: budget / u32::try_from(count).unwrap_or(u32::MAX),
            count,
        }
    }

    /// The window for the endpoint at position `tried`, or `None` once the
    /// round's budget or the lease is spent.
    fn window(
        &self,
        now: tokio::time::Instant,
        tried: usize,
        lease_remaining: Duration,
    ) -> Option<ContactWindow> {
        let end = self.end.min(now + lease_remaining);
        let left = end
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())?;
        let untried = self.count.saturating_sub(tried).max(1);
        let discovery = now + left / u32::try_from(untried).unwrap_or(u32::MAX);
        let reserve = if untried > 1 {
            self.share
        } else {
            Duration::ZERO
        };
        let submission = end
            .checked_sub(reserve)
            .map_or(discovery, |latest| latest.max(discovery))
            .min(end);
        Some(ContactWindow {
            discovery,
            submission,
            end,
            share: self.share,
        })
    }
}

fn renewal_connect_failure(failure: Failure) -> ContactFailure {
    match failure {
        Failure::Local(CONTROL_ENDPOINT_UNREACHABLE | CONTROL_TLS_INCOMPLETE) => {
            ContactFailure::Transport
        }
        _ => ContactFailure::Tls,
    }
}

impl HeartbeatContact<'_> {
    async fn attempt(
        &self,
        mut endpoint: SocketAddr,
        window: ContactWindow,
        pending: &mut PendingHeartbeat,
        preferred: &mut Option<SocketAddr>,
        highest_ready: &mut Option<u64>,
    ) -> Result<HeartbeatReply, ContactFailure> {
        let probe = Request::Heartbeat {
            envelope: self.envelope.clone(),
            attempt: None,
        };
        let mut roots = self.roots.as_slice();
        // What was preferred before the leader answered, restored if the
        // leader's submission times out.
        let mut prior = *preferred;
        let discovery = async {
            let mut reply = self.exchange(endpoint, roots, &probe).await?;
            *preferred = Some(endpoint);
            if let Reply::RenewalRefused {
                reason: renewal::Refused::NotLeader,
                leader: Some(leader),
                ..
            } = reply
            {
                let authority = self.hint(&leader)?;
                roots = std::slice::from_ref(authority);
                endpoint = leader.address;
                reply = self.exchange(endpoint, roots, &probe).await?;
                prior = *preferred;
                *preferred = Some(endpoint);
            }
            Ok(reply)
        };
        let reply = tokio::time::timeout_at(window.discovery, discovery)
            .await
            .map_err(|_| ContactFailure::Timeout)??;
        let Reply::RenewalReady { term } = reply else {
            return Err(reply_failure(reply));
        };
        if term < self.heartbeat.term_floor
            || pending
                .submitted_term
                .is_some_and(|previous| term < previous)
        {
            return Err(ContactFailure::StaleTerm);
        }
        let deadline =
            window.submission_deadline(tokio::time::Instant::now(), term, *highest_ready);
        *highest_ready = (*highest_ready).max(Some(term));
        // A leader whose submission times out may have died after
        // `RenewalReady`, so the next round must not start with it again.
        let timed_out = |preferred: &mut Option<SocketAddr>| {
            if *preferred == Some(endpoint) {
                *preferred = prior.filter(|address| *address != endpoint);
            }
            ContactFailure::Timeout
        };
        let connected =
            tokio::time::timeout_at(deadline, connect(&[endpoint], roots, Some(self.identity)))
                .await;
        let mut stream = match connected {
            Ok(connected) => connected.map_err(renewal_connect_failure)?,
            Err(_) => return Err(timed_out(preferred)),
        };
        let previous = pending.submitted_term;
        // Reserve time for the response and carry only a relative work budget.
        // The sender's boot clock is not comparable across nodes.
        let budget = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .saturating_sub(Duration::from_millis(50));
        if budget.as_millis() == 0 {
            return Err(ContactFailure::Timeout);
        }
        let attempt = renewal::Attempt::with_budget(term, previous == Some(term), budget);
        // A cancelled or failed write can still reach the leader.
        pending.submitted_term = Some(term);
        let request = Request::Heartbeat {
            envelope: self.envelope.clone(),
            attempt: Some(attempt),
        };
        let exchange = exchange_heartbeat(&mut stream, &request);
        let reply = match tokio::time::timeout_at(deadline, exchange).await {
            Ok(reply) => reply.map_err(exchange_failure)?,
            Err(_) => return Err(timed_out(preferred)),
        };
        if matches!(
            reply,
            Reply::RenewalRefused {
                reason: renewal::Refused::Busy,
                ..
            } | Reply::RenewalRefused {
                reason: renewal::Refused::Unavailable,
                not_submitted: true,
                ..
            }
        ) {
            // This reply proves the attempt never entered the store's queue.
            pending.submitted_term = previous;
        }
        self.verify(reply, term)
    }

    fn hint(&self, leader: &renewal::LeaderContact) -> Result<&PublicControlCa, ContactFailure> {
        if !self.roster.can_sign(leader.id)
            || !self
                .checkpoint
                .endpoints
                .get(&leader.id)
                .is_some_and(|addresses| addresses.contains(&leader.address))
        {
            return Err(ContactFailure::RejectedHint);
        }
        self.checkpoint
            .authorities
            .get(&leader.id)
            .ok_or(ContactFailure::RejectedHint)
    }

    async fn exchange(
        &self,
        endpoint: SocketAddr,
        roots: &[PublicControlCa],
        request: &Request,
    ) -> Result<Reply, ContactFailure> {
        let mut stream = connect(&[endpoint], roots, Some(self.identity))
            .await
            .map_err(renewal_connect_failure)?;
        exchange_heartbeat(&mut stream, request)
            .await
            .map_err(exchange_failure)
    }

    fn verify(&self, reply: Reply, term: u64) -> Result<HeartbeatReply, ContactFailure> {
        let Reply::Renewal {
            envelope,
            signature,
        } = reply
        else {
            return Err(reply_failure(reply));
        };
        let decode = |bytes| {
            STANDARD
                .decode(bytes)
                .map_err(|_| ContactFailure::Malformed)
        };
        let envelope = decode(envelope)?;
        let signature = decode(signature)?;
        let verified = VerifiedEnvelope::verify(&envelope, &signature, &self.roster)
            .map_err(|_| ContactFailure::Malformed)?;
        let reply = HeartbeatReply {
            verified,
            #[cfg(any(target_os = "linux", test))]
            signed: super::supervisor::SignedRenewal {
                envelope,
                signature,
            },
        };
        match verified.message() {
            Message::Grant(grant)
                if grant.heartbeat == self.heartbeat && grant.renewal.term == term =>
            {
                Ok(reply)
            }
            Message::Refusal(refusal) if refusal.heartbeat == self.heartbeat => Ok(reply),
            _ => Err(ContactFailure::Malformed),
        }
    }
}

fn reply_failure(reply: Reply) -> ContactFailure {
    match reply {
        Reply::RenewalRefused { reason, .. } => ContactFailure::Refused(reason),
        Reply::Rejected {
            code: ErrorCode::Unavailable,
        } => ContactFailure::Refused(renewal::Refused::Unavailable),
        Reply::Rejected {
            code: ErrorCode::RateLimited,
        } => ContactFailure::RateLimited,
        Reply::Rejected { .. } => ContactFailure::Rejected,
        _ => ContactFailure::Malformed,
    }
}

fn exchange_failure(failure: Failure) -> ContactFailure {
    match failure {
        Failure::Network => ContactFailure::Transport,
        _ => ContactFailure::Malformed,
    }
}

async fn exchange_heartbeat(stream: &mut Connection, request: &Request) -> Result<Reply, Failure> {
    write_frame(stream, request, REQUEST_LIMIT).await?;
    read_frame(stream, 8192).await
}

pub(super) fn certificate_diagnostic(error: &rustls::Error) -> Option<Failure> {
    use rustls::CertificateError::*;
    match error {
        rustls::Error::InvalidCertificate(
            NotValidYet | NotValidYetContext { .. } | Expired | ExpiredContext { .. },
        ) => Some(local(CONTROL_CERTIFICATE_TIME)),
        _ => None,
    }
}

fn handshake_error(error: &std::io::Error) -> Option<Failure> {
    use rustls::{AlertDescription as Alert, Error};
    let error = error.get_ref()?.downcast_ref::<Error>()?;
    let authentication_failed = match error {
        Error::InvalidCertificate(..) | Error::NoCertificatesPresented => true,
        Error::AlertReceived(alert) => matches!(
            alert,
            Alert::BadCertificate
                | Alert::UnsupportedCertificate
                | Alert::CertificateRevoked
                | Alert::CertificateExpired
                | Alert::CertificateUnknown
                | Alert::UnknownCA
                | Alert::AccessDenied
                | Alert::CertificateRequired
        ),
        _ => false,
    };
    authentication_failed.then(|| {
        certificate_diagnostic(error).unwrap_or_else(|| local(CONTROL_AUTHENTICATION_FAILED))
    })
}

pub(super) type Connection = tokio_rustls::client::TlsStream<TcpStream>;

pub(super) async fn connect(
    endpoints: &[SocketAddr],
    roots_list: &[PublicControlCa],
    identity: Option<(&KeyPair, &Issued)>,
) -> Result<Connection, Failure> {
    let client = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| crypto_error())?
        .with_root_certificates(roots(roots_list)?);
    let mut config = match identity {
        None => client.with_no_client_auth(),
        Some((key, certificate)) => client
            .with_client_auth_cert(vec![leaf_der(&certificate.certificate)?], pkcs8(key))
            .map_err(|_| crypto_error())?,
    };
    config.resumption = rustls::client::Resumption::disabled();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let server = ServerName::try_from(SERVER_NAME).map_err(|_| crypto_error())?;
    let mut transport = CONTROL_ENDPOINT_UNREACHABLE;
    let mut diagnostic = None;
    let connected = tokio::time::timeout(DEADLINE, async {
        for endpoint in endpoints {
            let result = tokio::time::timeout(Duration::from_secs(4), async {
                let stream = TcpStream::connect(endpoint).await.ok()?;
                transport = CONTROL_TLS_INCOMPLETE;
                match connector.connect(server.clone(), stream).await {
                    Ok(stream) => Some(stream),
                    Err(error) => {
                        if let Some(error) = handshake_error(&error) {
                            diagnostic = Some(error);
                        }
                        None
                    }
                }
            })
            .await;
            if let Ok(Some(stream)) = result {
                return Some(stream);
            }
        }
        None
    })
    .await;
    connected
        .ok()
        .flatten()
        .ok_or_else(|| diagnostic.unwrap_or_else(|| local(transport)))
}

pub(super) async fn exchange(
    stream: &mut Connection,
    request: &Request,
) -> Result<(Option<Issued>, Trust), Failure> {
    tokio::time::timeout(DEADLINE, async {
        write_frame(stream, request, REQUEST_LIMIT).await?;
        match read_frame(stream, REPLY_LIMIT).await? {
            Reply::Rejected { code } => Err(Failure::Api(code)),
            Reply::OldEpochV1 => Err(local("older recovery epoch refused; rejoin is required")),
            Reply::Accepted { certificate, trust } => {
                roots(&trust.authorities)?;
                if trust.endpoints.len() > 16
                    || trust
                        .endpoints
                        .iter()
                        .any(|address| address.port() == 0 || address.ip().is_unspecified())
                {
                    return Err(local("invalid committed enrolment endpoints"));
                }
                Ok((certificate, trust))
            }
            Reply::Checkpoint { .. }
            | Reply::Renewal { .. }
            | Reply::RenewalReady { .. }
            | Reply::PromiseV1 { .. }
            | Reply::RenewalRefused { .. }
            | Reply::MeshV1 { .. }
            | Reply::IngressV1 { .. }
            | Reply::PlacementV1 { .. }
            | Reply::MicroVmV1 { .. }
            | Reply::MicroVmAgentV1 {}
            | Reply::SimulatorsV1 { .. }
            | Reply::SimulatorLineV1
            | Reply::OutputOfferV1 { .. }
            | Reply::BackupV1 { .. }
            | Reply::OutputOfferV2 { .. }
            | Reply::ModelsV1 { .. }
            | Reply::ClientOfferV1 { .. }
            | Reply::MetricsOfferV1 { .. }
            | Reply::SystemOfferV1 { .. } => Err(crypto_error()),
        }
    })
    .await
    .map_err(|_| Failure::Network)?
}

pub(super) async fn contact_ingress(
    state: &MemberState,
    key: &KeyPair,
    request: ingress::Request,
) -> Result<ingress::Reply, Failure> {
    let Phase::Active { certificate } = &state.phase else {
        return Err(crypto_error());
    };
    let nonce = request.nonce();
    let snapshot = matches!(request, ingress::Request::Snapshot { .. });
    let certificate_listener = match request {
        ingress::Request::Certificate { listener, .. } => Some(listener),
        _ => None,
    };
    let capability_controller = match request {
        ingress::Request::TunnelCapability { controller, .. } => Some(controller),
        _ => None,
    };

    let anchor = state.checkpoint.as_ref().ok_or_else(crypto_error)?;
    let voters = state.for_each_voter();
    let exchange = first_voter(&voters, NEXT_VOTER, |voter| {
        let request = request.clone();
        async move {
            let mut stream = connect(
                &voter.endpoints,
                &voter.authorities,
                Some((key, certificate)),
            )
            .await?;
            let serving = pinned_voter(
                &stream,
                voter.installation_id,
                &voter.authorities,
                Some(anchor),
            )?;
            if capability_controller.is_some_and(|controller| controller != serving) {
                return Err(Failure::Api(ErrorCode::Unavailable));
            }
            match ingress::exchange(&mut stream, request).await? {
                Reply::Rejected { code } => Err(Failure::Api(code)),
                Reply::IngressV1 { reply }
                    if certificate_listener.map_or_else(
                        || reply.matches(nonce, certificate.subject, serving, snapshot),
                        |listener| {
                            reply.matches_certificate(nonce, certificate.subject, serving, listener)
                        },
                    ) =>
                {
                    Ok(reply)
                }
                _ => Err(local("unexpected ingress reply or mismatched authority")),
            }
        }
    });
    tokio::time::timeout(canaverald::ingress::MAX_SNAPSHOT_AGE, exchange)
        .await
        .map_err(|_| local("ingress exchange timed out"))?
}

/// Requests of the protected cluster VM lane. Each control applies the same
/// checks to them at any voter count, so the host verifies the pinned voter
/// of the current roster instead of requiring a sole legacy placement server.
fn cluster_vm_request(request: &placement::Request) -> bool {
    match request {
        placement::Request::AuthorizeVm { .. }
        | placement::Request::VmSpec { .. }
        | placement::Request::VmOffers { .. }
        | placement::Request::ReportVmRunning { .. } => true,
        placement::Request::ReportVmStop { stop, .. } => {
            stop.work.permit.protection == PermanentProtection::FailoverProtected
        }
        _ => false,
    }
}

/// Fixture builds also send local VM stops and abandonment to a voter.
fn fixture_vm_request(request: &placement::Request) -> bool {
    match request {
        #[cfg(any(test, feature = "native-host-fixture"))]
        placement::Request::ReportVmStop { .. } | placement::Request::AbandonVmStart { .. } => true,
        _ => false,
    }
}

pub(super) fn placement_voter(
    stream: &Connection,
    installation: Uuid,
    authorities: &[PublicControlCa],
    checkpoint: Option<&Checkpoint>,
) -> Result<NodeActor, Failure> {
    if checkpoint.is_some_and(|checkpoint| checkpoint.voter_sets.len() != 1) {
        return Err(Failure::Api(ErrorCode::Unavailable));
    }
    pinned_voter(stream, installation, authorities, checkpoint)
}

fn pinned_voter(
    stream: &Connection,
    installation: Uuid,
    authorities: &[PublicControlCa],
    checkpoint: Option<&Checkpoint>,
) -> Result<NodeActor, Failure> {
    use rustls::client::{WebPkiServerVerifier, danger::ServerCertVerifier};
    use x509_parser::{extensions::GeneralName, parse_x509_certificate};

    let (leaf, intermediates) = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(<[_]>::split_first)
        .ok_or_else(crypto_error)?;
    let (tail, cert) = parse_x509_certificate(leaf.as_ref()).map_err(|_| crypto_error())?;
    let san = cert
        .subject_alternative_name()
        .map_err(|_| crypto_error())?
        .ok_or_else(crypto_error)?;
    let [GeneralName::DNSName(name), GeneralName::URI(uri)] = san.value.general_names.as_slice()
    else {
        return Err(crypto_error());
    };
    let subject = SubjectId::from_uri(uri)?;
    if !tail.is_empty() || *name != SERVER_NAME || subject.installation_id != installation {
        return Err(crypto_error());
    }
    let authority = if let Some(checkpoint) = checkpoint {
        if !checkpoint
            .voter_sets
            .iter()
            .any(|voters| voters.contains(&subject.node_id))
        {
            return Err(Failure::Api(ErrorCode::Unavailable));
        }
        checkpoint
            .authorities
            .get(&subject.node_id)
            .ok_or_else(crypto_error)?
    } else {
        let [authority] = authorities else {
            return Err(crypto_error());
        };
        let der = leaf_der(authority.certificate())?;
        let (_, ca) = parse_x509_certificate(der.as_ref()).map_err(|_| crypto_error())?;
        let expected = format!(
            "Canaveral {installation}/{}/{}",
            subject.node_id, subject.incarnation
        );
        if !ca
            .subject()
            .iter_common_name()
            .any(|name| name.as_str().ok() == Some(expected.as_str()))
        {
            return Err(crypto_error());
        }
        authority
    };
    WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots(std::slice::from_ref(authority))?),
        provider(),
    )
    .build()
    .map_err(|_| crypto_error())?
    .verify_server_cert(
        leaf,
        intermediates,
        &ServerName::try_from(SERVER_NAME).map_err(|_| crypto_error())?,
        &[],
        rustls::pki_types::UnixTime::now(),
    )
    .map_err(|_| crypto_error())?;
    Ok(subject.actor())
}

/// Which control node, by its advertised address, an output poll goes to and
/// how. Every control node serves the API, and each one relays reads only to
/// the nodes that poll it.
#[cfg(any(test, target_os = "linux"))]
pub(super) struct OutputPoll<'a> {
    pub(super) endpoint: usize,
    /// Serve reads until control ends the session. Without it, serve one
    /// offer, as a control node on the previous version expects.
    pub(super) session: bool,
    /// The control nodes that another address already polls.
    pub(super) polled: &'a std::sync::Mutex<std::collections::BTreeSet<Uuid>>,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, Eq, PartialEq)]
pub(super) enum OutputPolled {
    Served,
    /// Control closed the connection on the session request, as one on the
    /// previous version does. A broken connection looks the same.
    Closed,
    /// There is no such address, or its control node is already polled.
    Unused,
}

/// Asks one control node about this machine's AI models.
pub(super) async fn contact_models(
    state: &MemberState,
    request: models::Request,
) -> Result<models::Reply, Failure> {
    let key = state.local_identity()?.1;
    let Phase::Active { certificate } = &state.phase else {
        return Err(crypto_error());
    };
    tokio::time::timeout(DEADLINE, async {
        let mut stream = connect(
            &state.endpoints,
            &state.authorities,
            Some((&key, certificate)),
        )
        .await?;
        pinned_voter(
            &stream,
            state.installation_id,
            &state.authorities,
            state.checkpoint.as_ref(),
        )?;
        write_frame(&mut stream, &Request::ModelsV1 { request }, REQUEST_LIMIT).await?;
        match read_frame(&mut stream, REPLY_LIMIT).await? {
            Reply::ModelsV1 { reply } => Ok(reply),
            Reply::Rejected { code } => Err(Failure::Api(code)),
            _ => Err(crypto_error()),
        }
    })
    .await
    .map_err(|_| Failure::Network)?
}

/// Sends one part of the measurements to every control node, since the API can
/// be read on each of them. Answers how soon the most eager one wants more, or
/// `None` when none took them or this node is not enrolled.
pub(super) async fn send_metrics(
    state: &MemberState,
    local: &canaverald::metrics::Local,
    part: canaverald::metrics::Part,
) -> Option<u64> {
    let key = state.local_identity().ok()?.1;
    let Phase::Active { certificate } = &state.phase else {
        return None;
    };
    let calls = state.endpoints.iter().map(|endpoint| {
        let key = &key;
        tokio::time::timeout(DEADLINE, async move {
            let mut stream = connect(
                std::slice::from_ref(endpoint),
                &state.authorities,
                Some((key, certificate)),
            )
            .await?;
            pinned_voter(
                &stream,
                state.installation_id,
                &state.authorities,
                state.checkpoint.as_ref(),
            )?;
            super::metrics::exchange(&mut stream, local, part).await
        })
    });
    futures_util::future::join_all(calls)
        .await
        .into_iter()
        .filter_map(|call| call.ok()?.ok())
        .min()
}

/// Reports the operating system of this machine to one control node, and
/// carries out what an operator asked there. Answers whether it took the report.
pub(super) async fn report_system(
    state: &MemberState,
    endpoint: SocketAddr,
    machine: &super::system::Machine<'_>,
    system: &canaverald::node_system::System,
) -> bool {
    let Ok((_, key)) = state.local_identity() else {
        return false;
    };
    let Phase::Active { certificate } = &state.phase else {
        return false;
    };
    let call = async {
        let mut stream =
            connect(&[endpoint], &state.authorities, Some((&key, certificate))).await?;
        pinned_voter(
            &stream,
            state.installation_id,
            &state.authorities,
            state.checkpoint.as_ref(),
        )?;
        super::system::exchange(&mut stream, machine, system).await
    };
    matches!(tokio::time::timeout(DEADLINE, call).await, Ok(Ok(())))
}

/// Connect to control with this node's certificate, for work beside the
/// daemon's own that reads the enrolment from disk.
pub(super) async fn connect_as(
    state: &MemberState,
    expected: SubjectId,
    endpoints: &[SocketAddr],
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, Failure> {
    let (subject, key) = state.local_identity()?;
    if subject != expected {
        return Err(crypto_error());
    }
    let Phase::Active { certificate } = &state.phase else {
        return Err(crypto_error());
    };
    let stream = connect(endpoints, &state.authorities, Some((&key, certificate))).await?;
    pinned_voter(
        &stream,
        state.installation_id,
        &state.authorities,
        state.checkpoint.as_ref(),
    )?;
    Ok(stream)
}

#[cfg(any(test, target_os = "linux"))]
pub(super) async fn poll_output(
    state: &MemberState,
    expected: SubjectId,
    poll: OutputPoll<'_>,
    retained: Vec<canaverald::container_output::Slot>,
    read: impl Fn(canaverald::container_output::Read) -> canaverald::container_output::Tail,
    expire: impl Fn(Vec<canaverald::container_output::Slot>),
) -> Result<OutputPolled, Failure> {
    struct Polled<'a>(&'a std::sync::Mutex<std::collections::BTreeSet<Uuid>>, Uuid);
    impl Drop for Polled<'_> {
        fn drop(&mut self) {
            self.0.lock().expect("polled control").remove(&self.1);
        }
    }
    let (subject, key) = state.local_identity()?;
    if subject != expected {
        return Err(crypto_error());
    }
    let Phase::Active { certificate } = &state.phase else {
        return Err(crypto_error());
    };
    let Some(endpoint) = state.endpoints.get(poll.endpoint) else {
        return Ok(OutputPolled::Unused);
    };
    let mut stream = connect(
        std::slice::from_ref(endpoint),
        &state.authorities,
        Some((&key, certificate)),
    )
    .await?;
    let control = pinned_voter(
        &stream,
        state.installation_id,
        &state.authorities,
        state.checkpoint.as_ref(),
    )?;
    if !poll
        .polled
        .lock()
        .expect("polled control")
        .insert(control.node_id)
    {
        return Ok(OutputPolled::Unused);
    }
    let _polled = Polled(poll.polled, control.node_id);
    serve_output(&mut stream, poll.session, retained, read, expire).await
}

#[cfg(any(test, target_os = "linux"))]
pub(super) async fn serve_output(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    session: bool,
    retained: Vec<canaverald::container_output::Slot>,
    read: impl Fn(canaverald::container_output::Read) -> canaverald::container_output::Tail,
    expire: impl Fn(Vec<canaverald::container_output::Slot>),
) -> Result<OutputPolled, Failure> {
    use canaverald::container_output::{FRAME_BYTES, Tail};
    let request = if session {
        Request::OutputPollV2 {
            retained: retained.clone(),
        }
    } else {
        Request::OutputPollV1 {
            retained: retained.clone(),
        }
    };
    write_frame(stream, &request, REQUEST_LIMIT).await?;
    let mut first = true;
    loop {
        let offer = read_frame(stream, super::output::OFFER_BYTES).await;
        let (reads, expired, more) = match offer {
            Ok(Reply::OutputOfferV1 { reads, expired }) if !session => (reads, expired, false),
            Ok(Reply::OutputOfferV2 {
                reads,
                expired,
                more,
            }) if session => (reads, expired, more),
            Err(Failure::Network) if session && first => return Ok(OutputPolled::Closed),
            Err(error) => return Err(error),
            Ok(_) => return Err(crypto_error()),
        };
        first = false;
        if reads.len() > usize::from(MAX_SERVICE_REPLICAS)
            || reads.iter().any(|read| !read.valid())
            || expired.len() > retained.len()
            || expired.iter().any(|slot| !retained.contains(slot))
        {
            return Err(crypto_error());
        }
        expire(expired);
        for request in reads {
            let mut tail = read(request);
            if !tail.valid_host_reply(&request) {
                tail = Tail::TailGone;
            }
            write_frame(
                stream,
                &super::output::Answer {
                    slot: request.slot,
                    tail,
                },
                FRAME_BYTES,
            )
            .await?;
        }
        if !more {
            return Ok(OutputPolled::Served);
        }
    }
}

/// Poll every voter's local relay. A quiet or unavailable voter must not
/// keep another voter from handing an offer to this host.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn poll_clients<'a>(
    state: &MemberState,
    subject: SubjectId,
    key: &'a KeyPair,
) -> impl futures_util::Stream<
    Item = Result<Option<(canaverald::client_stream::Offer, Connection)>, Failure>,
> + 'a {
    poll_each_voter(
        state.for_each_voter(),
        move |voter: std::sync::Arc<MemberState>| async move { poll_client(&voter, subject, key).await },
        tokio::time::sleep,
    )
}

#[cfg(any(test, target_os = "linux"))]
fn poll_each_voter<'a, V: 'a, T: 'a, Poll, Wait>(
    voters: Vec<V>,
    // Each poll owns its voter: a borrowed one keeps the stream from being
    // `Send`, and the host polls in a background task.
    poll: impl Fn(std::sync::Arc<V>) -> Poll + Copy + 'a,
    wait: impl Fn(Duration) -> Wait + Copy + 'a,
) -> impl futures_util::Stream<Item = Result<Option<T>, Failure>> + 'a
where
    Poll: std::future::Future<Output = Result<Option<T>, Failure>> + 'a,
    Wait: std::future::Future<Output = ()> + 'a,
{
    use futures_util::stream::{select_all, unfold};
    let retry = Duration::from_secs(1);
    select_all(voters.into_iter().map(move |voter| {
        Box::pin(unfold(
            (std::sync::Arc::new(voter), Duration::ZERO, retry),
            move |(voter, delay, backoff)| async move {
                wait(delay).await;
                let response = tokio::time::timeout(DEADLINE, poll(voter.clone()))
                    .await
                    .unwrap_or(Err(Failure::Network));
                let (delay, backoff) = match &response {
                    Ok(Some(_)) => (Duration::ZERO, retry),
                    Ok(None) => (Duration::from_millis(50), retry),
                    Err(_) => (backoff, (backoff * 2).min(DEADLINE)),
                };
                Some((response, (voter, delay, backoff)))
            },
        ))
    }))
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ClientPollTrust {
    Current,
    Renewed,
    Changed,
}

/// Certificate renewal preserves this host's identity, but the next poll
/// must use the renewed certificate. Other trust changes invalidate offers.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn client_poll_trust(previous: &MemberState, current: &MemberState) -> ClientPollTrust {
    let (Phase::Active { certificate: old }, Phase::Active { certificate: new }) =
        (&previous.phase, &current.phase)
    else {
        return ClientPollTrust::Changed;
    };
    if old.subject != new.subject
        || previous.installation_id != current.installation_id
        || previous.epoch != current.epoch
        || previous.node_id != current.node_id
        || previous.endpoints != current.endpoints
        || previous.authorities != current.authorities
        || previous.checkpoint != current.checkpoint
        || previous.private_key != current.private_key
    {
        return ClientPollTrust::Changed;
    }
    if old.certificate == new.certificate {
        ClientPollTrust::Current
    } else {
        ClientPollTrust::Renewed
    }
}

/// Asks control for one client connection to a copy on this host. The
/// returned connection waits for the host's answer to the offer.
#[cfg(any(test, target_os = "linux"))]
pub(super) async fn poll_client(
    state: &MemberState,
    subject: SubjectId,
    key: &KeyPair,
) -> Result<Option<(canaverald::client_stream::Offer, Connection)>, Failure> {
    let Phase::Active { certificate } = &state.phase else {
        return Err(crypto_error());
    };
    let mut stream = connect(
        &state.endpoints,
        &state.authorities,
        Some((key, certificate)),
    )
    .await?;
    pinned_voter(
        &stream,
        state.installation_id,
        &state.authorities,
        state.checkpoint.as_ref(),
    )?;
    stream
        .get_ref()
        .0
        .set_nodelay(true)
        .map_err(|_| Failure::Network)?;
    write_frame(&mut stream, &Request::ClientPollV1, REQUEST_LIMIT).await?;
    let Reply::ClientOfferV1 { offer } = read_frame(&mut stream, REPLY_LIMIT).await? else {
        return Err(crypto_error());
    };
    match offer {
        None => Ok(None),
        Some(offer)
            if offer.work.node() == subject.actor() && offer.door != ClientDoor::Port(0) =>
        {
            Ok(Some((offer, stream)))
        }
        Some(_) => Err(crypto_error()),
    }
}

// Only a regular placement poll can establish a direct mesh proof. A volume
// request can use that short-lived grant but cannot issue or refresh one.
#[cfg(any(test, target_os = "linux"))]
pub(super) async fn volume_exchange(
    state: &MemberState,
    key: &KeyPair,
    organisation_id: Uuid,
    action: canaverald::member_volumes::Request,
) -> Result<canaverald::member_volumes::Reply, ErrorCode> {
    let (probe, _unused) = mesh::probe_channel();
    let request = placement::Request::Volume {
        nonce: Uuid::new_v4(),
        organisation_id,
        action: Box::new(action),
    };
    match contact_placement(state, key, request, probe).await {
        Ok(placement::Reply::Volume { result, .. }) => Ok(*result),
        Err(Failure::Api(code)) => Err(code),
        _ => Err(ErrorCode::Unavailable),
    }
}

pub(super) async fn contact_placement(
    state: &MemberState,
    key: &KeyPair,
    request: placement::Request,
    probe: mesh::Probe,
) -> Result<placement::Reply, Failure> {
    let protected = match &request {
        placement::Request::AuthorizeVm { claim }
            if claim.work.permit.protection == PermanentProtection::FailoverProtected =>
        {
            Some(**claim)
        }
        _ => None,
    };
    let Some(claim) = protected else {
        return match &request {
            placement::Request::VmOffers { .. }
            | placement::Request::VmSpec { .. }
            | placement::Request::ReportVmRunning { .. } => {
                exchange_vm_placement(state, key, request, probe).await
            }
            placement::Request::ReportVmStop { stop, .. }
                if stop.work.permit.protection == PermanentProtection::FailoverProtected =>
            {
                exchange_vm_placement(state, key, request, probe).await
            }
            // Only the leader changes what a host's containers may do, and a
            // voter asks a quorum before it answers a read. Each of the others
            // says that it is unavailable, so the host may ask any of them,
            // also while the voters change.
            _ => {
                first_voter(&state.for_each_voter(), NEXT_VOTER, |voter| {
                    exchange_placement(voter, key, request.clone(), probe.clone())
                })
                .await
            }
        };
    };
    let current = || {
        let probe = probe.clone();
        async move {
            let nonce = Uuid::new_v4();
            match exchange_vm_placement(
                state,
                key,
                placement::Request::VmSpec {
                    nonce,
                    work: claim.work,
                },
                probe,
            )
            .await?
            {
                placement::Reply::VmSpec { spec, .. } => Ok(*spec),
                _ => Err(crypto_error()),
            }
        }
    };
    let operation = || exchange_vm_placement(state, key, request, probe.clone());
    authorize_current_vm(claim.launch, current, operation).await
}

async fn authorize_current_vm<T, R, A>(
    prepared_launch: Option<Fingerprint>,
    mut current: impl FnMut() -> R,
    authorize: impl FnOnce() -> A,
) -> Result<T, Failure>
where
    R: std::future::Future<Output = Result<VmSpec, Failure>> + Send,
    A: std::future::Future<Output = Result<T, Failure>> + Send,
{
    use canaverald::compute::spec::vm_launch_digest;
    let check = |spec: &VmSpec| {
        if prepared_launch == Some(vm_launch_digest(spec)) {
            Ok(())
        } else {
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        }
    };
    check(&current().await?)?;
    let grant = authorize().await?;
    check(&current().await?)?;
    Ok(grant)
}

async fn exchange_vm_placement(
    state: &MemberState,
    key: &KeyPair,
    request: placement::Request,
    probe: mesh::Probe,
) -> Result<placement::Reply, Failure> {
    retry_vm_placement(&state.endpoints, |address| {
        let mut target = state.clone();
        target.endpoints = vec![address];
        let request = request.clone();
        let probe = probe.clone();
        async move { exchange_placement(&target, key, request, probe).await }
    })
    .await
}

async fn retry_vm_placement<T, F>(
    endpoints: &[SocketAddr],
    mut exchange: impl FnMut(SocketAddr) -> F,
) -> Result<T, Failure>
where
    F: std::future::Future<Output = Result<T, Failure>> + Send,
{
    let count = u32::try_from(endpoints.len())
        .ok()
        .filter(|count| *count != 0)
        .ok_or(Failure::Network)?;
    let per_endpoint = DEADLINE / count;
    tokio::time::timeout(DEADLINE, async {
        let mut uncertain = Failure::Network;
        let mut renewal_refused = false;
        for &endpoint in endpoints {
            match tokio::time::timeout(per_endpoint, exchange(endpoint)).await {
                Err(_) => uncertain = Failure::Network,
                Ok(Err(failure @ (Failure::Network | Failure::Api(ErrorCode::Unavailable)))) => {
                    uncertain = failure;
                }
                Ok(Err(Failure::Local(canaverald::CONTAINER_RENEWAL_DISABLED))) => {
                    renewal_refused = true
                }
                Ok(outcome) => return outcome,
            }
        }
        if renewal_refused {
            Err(local(canaverald::CONTAINER_RENEWAL_DISABLED))
        } else {
            Err(uncertain)
        }
    })
    .await
    .map_err(|_| Failure::Network)?
}

async fn exchange_placement(
    state: &MemberState,
    key: &KeyPair,
    request: placement::Request,
    probe: mesh::Probe,
) -> Result<placement::Reply, Failure> {
    let Phase::Active { certificate } = &state.phase else {
        return Err(crypto_error());
    };
    let result = tokio::time::timeout(DEADLINE, async {
        let mut stream = connect(
            &state.endpoints,
            &state.authorities,
            Some((key, certificate)),
        )
        .await
        .map_err(|error| match error {
            // A lost connection provides no new placement evidence. Only a
            // definitive refusal should withdraw a previously accepted view.
            Failure::Local(CONTROL_ENDPOINT_UNREACHABLE | CONTROL_TLS_INCOMPLETE) => {
                Failure::Network
            }
            other => other,
        })?;
        let vm_offers = match &request {
            placement::Request::VmOffers { nonce, after } => Some((*nonce, *after)),
            _ => None,
        };
        let vm_spec = match &request {
            placement::Request::VmSpec { nonce, work } => Some((*nonce, *work)),
            _ => None,
        };
        let vm = cluster_vm_request(&request) || fixture_vm_request(&request);
        let verify_voter = if vm { placement_voter } else { pinned_voter };
        let serving = verify_voter(
            &stream,
            state.installation_id,
            &state.authorities,
            state.checkpoint.as_ref(),
        )?;
        let claim = match &request {
            placement::Request::Authorize { claim } => Some(**claim),
            _ => None,
        };
        let vm = match &request {
            placement::Request::AuthorizeVm { claim } => Some(**claim),
            _ => None,
        };
        #[cfg(any(test, feature = "native-host-fixture"))]
        let abandoned = match &request {
            placement::Request::AbandonVmStart { nonce, .. } => Some(*nonce),
            _ => None,
        };
        let vm_running = match &request {
            placement::Request::ReportVmRunning {
                nonce, execution, ..
            } => Some((*nonce, *execution)),
            _ => None,
        };
        let vm_stop = match &request {
            placement::Request::ReportVmStop { nonce, stop } => {
                if state.checkpoint.is_none()
                    || nonce.is_nil()
                    || stop.work.node() != certificate.subject.actor()
                {
                    return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
                }
                Some((*nonce, stop.clone()))
            }
            _ => None,
        };
        let report = matches!(&request, placement::Request::Report { .. });
        let floor = match &request {
            placement::Request::FenceFloor { nonce, executions } => {
                Some((*nonce, executions.clone()))
            }
            _ => None,
        };
        let pinned_images = match &request {
            placement::Request::PinnedImages { nonce, images } => Some((*nonce, images.clone())),
            _ => None,
        };
        let tenancy = match &request {
            placement::Request::Tenancy { nonce } => Some(*nonce),
            _ => None,
        };
        let settled = match &request {
            placement::Request::SettledPermits { nonce } => Some(*nonce),
            _ => None,
        };
        let endpoints = match &request {
            placement::Request::ServiceEndpoints { nonce, object, .. } => Some((*nonce, *object)),
            _ => None,
        };
        let secrets = match &request {
            placement::Request::ServiceSecrets {
                nonce,
                work,
                container,
            } => Some((*nonce, *work, *container)),
            _ => None,
        };
        let project_names = matches!(&request, placement::Request::ProjectEndpointsV2 { .. });
        let project_endpoints = match &request {
            placement::Request::ProjectEndpoints { nonce, consumer }
            | placement::Request::ProjectEndpointsV2 { nonce, consumer } => Some((
                *nonce,
                consumer
                    .object
                    .collection
                    .project()
                    .ok_or_else(crypto_error)?,
            )),
            _ => None,
        };
        let public_dns = match &request {
            placement::Request::PublicDnsResolvers { nonce } => Some(*nonce),
            _ => None,
        };
        let network_sync = match &request {
            placement::Request::NetworkSync { nonce, .. } => Some(*nonce),
            _ => None,
        };
        let volume = match &request {
            placement::Request::Volume { nonce, .. } if !nonce.is_nil() => Some(*nonce),
            _ => None,
        };
        let poll = match request {
            placement::Request::Poll { nonce, .. } => Some(nonce),
            _ => None,
        };
        write_frame(
            &mut stream,
            &Request::PlacementV1 { request },
            REQUEST_LIMIT,
        )
        .await?;
        let controller = if let Some(nonce) = poll {
            let frame = read_frame(&mut stream, REPLY_LIMIT).await?;
            if let Reply::Rejected { code } = frame {
                return Err(Failure::Api(code));
            }
            let Reply::PlacementV1 {
                reply:
                    placement::Reply::Challenge {
                        nonce: echoed,
                        challenge,
                        controller,
                        recipient,
                    },
            } = frame
            else {
                return Err(crypto_error());
            };
            if nonce != echoed
                || recipient != certificate.subject
                || challenge.is_nil()
                || controller != serving
            {
                return Err(crypto_error());
            }
            let remaining_ms = mesh::probe_grant(&probe, controller.node_id)
                .await
                .filter(|remaining| *remaining >= 10_000)
                .ok_or(Failure::Local(placement::POLL_WITHHELD))?;
            write_frame(
                &mut stream,
                &placement::Proof {
                    challenge,
                    remaining_ms,
                },
                REQUEST_LIMIT,
            )
            .await?;
            Some(controller)
        } else {
            None
        };
        let reply_limit = if project_endpoints.is_some() {
            placement::PROJECT_ENDPOINT_REPLY_BYTES
        } else {
            placement::REPLY_BYTES
        };
        let frame = if project_names {
            read_frame_detailed(&mut stream, reply_limit)
                .await
                .map_err(|error| match error {
                    FrameReadError::Length => Failure::Local(placement::NAMES_UNANSWERED),
                    FrameReadError::Payload => Failure::Network,
                    FrameReadError::Size | FrameReadError::Decode => crypto_error(),
                })?
        } else {
            read_frame(&mut stream, reply_limit).await?
        };
        match frame {
            Reply::PlacementV1 {
                reply:
                    reply @ placement::Reply::Volume {
                        nonce,
                        controller,
                        recipient,
                        ..
                    },
            } if volume == Some(nonce)
                && controller == serving
                && recipient == certificate.subject =>
            {
                Ok(reply)
            }
            Reply::PlacementV1 {
                reply:
                    reply @ placement::Reply::VmRunning {
                        nonce,
                        controller,
                        recipient,
                        execution,
                    },
            } if vm_running == Some((nonce, execution))
                && controller == serving
                && recipient == certificate.subject =>
            {
                Ok(reply)
            }
            Reply::PlacementV1 {
                reply:
                    reply @ placement::Reply::VmOffers {
                        nonce,
                        controller,
                        recipient,
                        next_after,
                        ..
                    },
            } if vm_offers.is_some_and(|(sent, after)| {
                nonce == sent && next_after.is_none_or(|next| Some(next) > after)
            }) && controller == serving
                && recipient == certificate.subject =>
            {
                Ok(reply)
            }
            Reply::PlacementV1 {
                reply:
                    reply @ placement::Reply::VmSpec {
                        nonce,
                        controller,
                        recipient,
                        work,
                        ..
                    },
            } if vm_spec == Some((nonce, work))
                && controller == serving
                && recipient == certificate.subject =>
            {
                Ok(reply)
            }
            Reply::PlacementV1 {
                reply:
                    placement::Reply::VmStopped {
                        nonce,
                        controller,
                        recipient,
                        stop,
                        committed,
                    },
            } => {
                if controller != serving
                    || recipient != certificate.subject
                    || !vm_stop.is_some_and(|(expected, sent)| nonce == expected && stop == sent)
                {
                    return Err(crypto_error());
                }
                Ok(placement::Reply::VmStopped {
                    nonce,
                    controller,
                    recipient,
                    stop,
                    committed,
                })
            }
            Reply::PlacementV1 {
                reply:
                    reply @ placement::Reply::Dispatch {
                        controller: member, ..
                    },
            } if controller == Some(member) => Ok(reply),
            Reply::PlacementV1 {
                reply: placement::Reply::Authority { grant },
            } => {
                if let Some(vm) = vm {
                    grant.verified_vm(
                        vm,
                        certificate.subject,
                        serving,
                        state.checkpoint.as_ref().ok_or_else(crypto_error)?,
                    )?;
                    return Ok(placement::Reply::Authority { grant });
                }
                grant.verify(
                    claim.ok_or_else(crypto_error)?,
                    certificate.subject,
                    serving,
                    state.checkpoint.as_ref().ok_or_else(crypto_error)?,
                )?;
                Ok(placement::Reply::Authority { grant })
            }
            Reply::PlacementV1 {
                reply: placement::Reply::SharedContainerHost { nonce },
            } if claim.is_some_and(|claim| claim.nonce == nonce) => {
                Err(local("host_executor_shared_container_host"))
            }
            #[cfg(any(test, feature = "native-host-fixture"))]
            Reply::PlacementV1 {
                reply: reply @ placement::Reply::VmStartAbandoned { nonce, recipient },
            } if abandoned == Some(nonce) && recipient == certificate.subject => Ok(reply),
            #[cfg(any(test, feature = "native-host-fixture"))]
            Reply::PlacementV1 { .. } if abandoned.is_some() => Err(crypto_error()),
            Reply::PlacementV1 {
                reply:
                    placement::Reply::FenceFloor {
                        nonce,
                        controller,
                        recipient,
                        fenced,
                    },
            } if floor.as_ref().is_some_and(|(request, executions)| {
                *request == nonce
                    && controller == serving
                    && recipient == certificate.subject
                    && fenced.len() <= executions.len()
                    && fenced.iter().all(|id| executions.contains(id))
            }) =>
            {
                Ok(placement::Reply::FenceFloor {
                    nonce,
                    controller,
                    recipient,
                    fenced,
                })
            }
            Reply::PlacementV1 {
                reply:
                    placement::Reply::PinnedImages {
                        nonce,
                        controller,
                        recipient,
                        pinned,
                    },
            } if pinned_images.as_ref().is_some_and(|(request, images)| {
                *request == nonce
                    && controller == serving
                    && recipient == certificate.subject
                    && pinned.is_subset(images)
            }) =>
            {
                Ok(placement::Reply::PinnedImages {
                    nonce,
                    controller,
                    recipient,
                    pinned,
                })
            }
            Reply::PlacementV1 {
                reply:
                    reply @ placement::Reply::Tenancy {
                        nonce,
                        controller,
                        recipient,
                        ..
                    },
            } if tenancy == Some(nonce)
                && controller == serving
                && recipient == certificate.subject =>
            {
                Ok(reply)
            }
            Reply::PlacementV1 {
                reply:
                    reply @ placement::Reply::SettledPermits {
                        nonce,
                        controller,
                        recipient,
                        ..
                    },
            } if settled == Some(nonce)
                && controller == serving
                && recipient == certificate.subject
                && reply.settles(recipient.actor()) =>
            {
                Ok(reply)
            }
            Reply::PlacementV1 {
                reply:
                    placement::Reply::Endpoints {
                        nonce,
                        controller,
                        recipient,
                        object,
                        page,
                    },
            } if endpoints == Some((nonce, object))
                && controller == serving
                && recipient == certificate.subject
                && page.items.len() <= usize::from(placement::ENDPOINT_PAGE_SIZE) =>
            {
                Ok(placement::Reply::Endpoints {
                    nonce,
                    controller,
                    recipient,
                    object,
                    page,
                })
            }
            Reply::PlacementV1 {
                reply:
                    placement::Reply::PublicDnsResolvers {
                        nonce,
                        controller,
                        recipient,
                        resolvers,
                    },
            } if public_dns == Some(nonce)
                && controller == serving
                && recipient == certificate.subject
                && canaveral_domain::settings::valid_public_dns_resolvers(&resolvers) =>
            {
                Ok(placement::Reply::PublicDnsResolvers {
                    nonce,
                    controller,
                    recipient,
                    resolvers,
                })
            }
            Reply::PlacementV1 {
                reply:
                    placement::Reply::NetworkSync {
                        nonce,
                        controller,
                        recipient,
                        networks,
                        member_address,
                    },
            } if network_sync == Some(nonce)
                && controller == serving
                && recipient == certificate.subject
                && networks.len() <= MAX_HOST_PROJECT_NETWORKS
                && networks.iter().all(|network| {
                    network.retired.len() <= 61 && network.slice.node == certificate.subject.actor()
                }) =>
            {
                Ok(placement::Reply::NetworkSync {
                    nonce,
                    controller,
                    recipient,
                    networks,
                    member_address,
                })
            }
            Reply::PlacementV1 {
                reply:
                    placement::Reply::ProjectEndpoints {
                        nonce,
                        controller,
                        recipient,
                        snapshot,
                    },
            } if !project_names
                && project_endpoints == Some((nonce, snapshot.project))
                && controller == serving
                && recipient == certificate.subject
                && project_page_fits(&snapshot) =>
            {
                Ok(placement::Reply::ProjectEndpoints {
                    nonce,
                    controller,
                    recipient,
                    snapshot,
                })
            }
            Reply::PlacementV1 {
                reply:
                    placement::Reply::ProjectEndpointsV2 {
                        nonce,
                        controller,
                        recipient,
                        snapshot,
                        aliases,
                        project_label,
                    },
            } if project_names
                && project_endpoints == Some((nonce, snapshot.project))
                && controller == serving
                && recipient == certificate.subject
                && project_page_fits(&snapshot)
                && aliases.len() <= snapshot.endpoints.len() =>
            {
                Ok(placement::Reply::ProjectEndpointsV2 {
                    nonce,
                    controller,
                    recipient,
                    snapshot,
                    aliases,
                    project_label,
                })
            }
            Reply::PlacementV1 {
                reply:
                    placement::Reply::ServiceSecrets {
                        nonce,
                        controller,
                        recipient,
                        work,
                        container,
                        revisions,
                        files,
                    },
            } if secrets == Some((nonce, work, container))
                && controller == serving
                && recipient == certificate.subject =>
            {
                Ok(placement::Reply::ServiceSecrets {
                    nonce,
                    controller,
                    recipient,
                    work,
                    container,
                    revisions,
                    files,
                })
            }
            Reply::PlacementV1 {
                reply: reply @ placement::Reply::Reported { .. },
            } if report => Ok(reply),
            Reply::RenewalRefused {
                reason: renewal::Refused::Disabled,
                ..
            } if claim.is_some() || vm.is_some() => {
                Err(local(canaverald::CONTAINER_RENEWAL_DISABLED))
            }
            Reply::Rejected { code } => Err(Failure::Api(code)),
            _ => Err(crypto_error()),
        }
    })
    .await;
    result.map_err(|_| Failure::Network)?
}

fn project_page_fits(snapshot: &canaveral_domain::network::ProjectEndpointSnapshot) -> bool {
    snapshot.version == 1 && snapshot.slices.len() <= 64 && snapshot.endpoints.len() <= 3_904
}

#[cfg(test)]
pub(super) async fn recover_fixture(
    directory: &Path,
    endpoint: SocketAddr,
    authorities: Vec<PublicControlCa>,
    key: &KeyPair,
    certificate: Issued,
) -> (Vec<PublicControlCa>, bool) {
    let subject = certificate.subject;
    let mut state = MemberState {
        installation_id: subject.installation_id,
        node_id: subject.node_id,
        endpoints: vec![endpoint],
        authorities,
        epoch: initial_epoch(),
        _bundle_revision: 0,
        checkpoint: None,
        renewal_handoff: None,
        private_key: STANDARD.encode(key.serialize_der()),
        pending_mesh_key: None,
        phase: Phase::Active { certificate },
    };
    state.write(directory, false).unwrap();
    let view = contact(&mut state, directory, key, RENEW_BEFORE_SECONDS)
        .await
        .unwrap();
    let saved = MemberState::read(directory).unwrap().unwrap();
    assert_eq!(saved.endpoints, vec![endpoint]);
    let Phase::Active { certificate } = &saved.phase else {
        panic!("member lost its active identity");
    };
    assert!(
        check_issued(&state, key, certificate, Some(subject.incarnation))
            .unwrap()
            .1
            > now()
    );
    (saved.authorities, view == TrustView::Refused)
}

#[cfg(test)]
mod renewal_schedule_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use canaverald::control_renewal::SupervisorHeartbeat;

    // Linux hosts poll in a background task, so the stream has to be `Send`.
    // This lets every other platform refuse a poll that is not.
    fn _polls_run_in_the_background(
        state: MemberState,
        subject: SubjectId,
        key: std::sync::Arc<KeyPair>,
    ) -> impl std::future::Future<Output = ()> + Send {
        use futures_util::StreamExt;
        async move {
            let mut polls = std::pin::pin!(poll_clients(&state, subject, &key));
            polls.next().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn relay_poll_drains_offers_before_empty_delay_and_isolates_failed_voters() {
        use futures_util::StreamExt;
        use std::{cell::Cell, future::pending};
        use tokio::time::Instant;

        enum Voter {
            Busy,
            Failed,
            Quiet,
        }

        let attempts = &Cell::new(0);
        let poll = |voter: std::sync::Arc<Voter>| async move {
            match *voter {
                Voter::Busy => {
                    let attempt = attempts.get();
                    attempts.set(attempt + 1);
                    if attempt >= 65 {
                        pending().await
                    } else {
                        Ok((attempt < 64).then_some(attempt))
                    }
                }
                Voter::Failed => Err(Failure::Network),
                Voter::Quiet => pending().await,
            }
        };
        // A zero requested delay needs no virtual timer tick.
        let wait = |delay: Duration| async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        };
        let started = Instant::now();
        let mut polls = std::pin::pin!(poll_each_voter(
            vec![Voter::Busy, Voter::Failed, Voter::Quiet],
            poll,
            wait,
        ));
        let mut failed = Vec::new();
        for expected in 0..64 {
            loop {
                match polls.next().await.unwrap() {
                    Ok(Some(offer)) => {
                        assert_eq!(offer, expected);
                        assert_eq!(started.elapsed(), Duration::ZERO);
                        break;
                    }
                    Err(Failure::Network) => failed.push(started.elapsed()),
                    _ => panic!("unexpected response in the offer burst"),
                }
            }
        }

        loop {
            match polls.next().await.unwrap() {
                Ok(None) => {
                    assert_eq!(started.elapsed(), Duration::ZERO);
                    break;
                }
                Err(Failure::Network) => failed.push(started.elapsed()),
                _ => panic!("expected the busy voter to run out of offers"),
            }
        }
        // Confirm the same voter remains idle until the empty response delay.
        assert!(futures_util::poll!(polls.next()).is_pending());
        assert_eq!(attempts.get(), 65);
        tokio::time::advance(Duration::from_millis(49)).await;
        assert!(futures_util::poll!(polls.next()).is_pending());
        assert_eq!(attempts.get(), 65);
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(futures_util::poll!(polls.next()).is_pending());
        assert_eq!(attempts.get(), 66);

        while failed.len() < 3 {
            assert!(matches!(polls.next().await, Some(Err(Failure::Network))));
            failed.push(started.elapsed());
        }
        assert_eq!(
            failed,
            [
                Duration::ZERO,
                Duration::from_secs(1),
                Duration::from_secs(3)
            ]
        );
    }

    /// Release builds have no fixture arm. Protected running and stop
    /// reports must still reach a voter of a multi-voter roster, where the
    /// legacy placement server check refuses before anything is sent.
    #[test]
    fn protected_vm_reports_verify_a_roster_voter_in_every_build() {
        use crate::node_enrolment::supervisor::sessions::{State, tests::fixture};

        let exact = fixture(1, Uuid::new_v4(), State::Running).exact;
        let work = exact.key.work;
        let running = placement::Request::ReportVmRunning {
            nonce: Uuid::new_v4(),
            work,
            execution: exact.execution,
        };
        let stop = |protection| placement::Request::ReportVmStop {
            nonce: Uuid::new_v4(),
            stop: Box::new(placement::VmStop {
                work: PermanentWork {
                    permit: ReportPermit {
                        protection,
                        ..work.permit
                    },
                    ..work
                },
                execution: exact.execution,
                report: ReplicaReport {
                    permit_id: work.permit.id,
                    replica: work.replica,
                    generation: work.generation(),
                    sequence: 2,
                    state: ReplicaState::Stopped,
                    exits: 0,
                    restarts: 0,
                    stop_evidence: Some(StopEvidence::ExitConfirmed),
                },
            }),
        };
        assert!(cluster_vm_request(&running));
        assert!(cluster_vm_request(&stop(
            PermanentProtection::FailoverProtected
        )));
        // A local VM stop and container progress keep the sole-server check.
        assert!(!cluster_vm_request(&stop(PermanentProtection::Local)));
        assert!(!cluster_vm_request(&placement::Request::Poll {
            nonce: Uuid::new_v4(),
            after: None,
        }));
    }

    #[tokio::test]
    async fn a_member_asks_the_next_voter_when_one_cannot_answer() {
        let endpoints = [1, 2, 3].map(|port| SocketAddr::from(([127, 0, 0, 1], port)));
        let ask = async |answers: [Result<u8, Failure>; 3]| {
            let mut answers = answers.into_iter();
            let mut asked = Vec::new();
            let answer = any_voter(&endpoints, |endpoint| {
                asked.push(endpoint.port());
                std::future::ready(answers.next().unwrap())
            })
            .await;
            (answer, asked)
        };
        let unavailable = || Failure::Api(ErrorCode::Unavailable);

        let (answer, asked) = ask([Err(Failure::Network), Err(unavailable()), Ok(3)]).await;
        assert_eq!((answer.unwrap(), asked), (3, vec![1, 2, 3]));
        let (answer, asked) = ask([Ok(1), Ok(2), Ok(3)]).await;
        assert_eq!((answer.unwrap(), asked), (1, vec![1]));
        let refused = Failure::Api(ErrorCode::InvalidCredentials);
        let (answer, asked) = ask([Err(unavailable()), Err(refused), Ok(3)]).await;
        assert!(matches!(
            answer,
            Err(Failure::Api(ErrorCode::InvalidCredentials))
        ));
        assert_eq!(asked, [1, 2]);
        // A voter that rejects this member's certificate only drops the
        // connection. That is not hidden by one without a quorum.
        for answers in [[true, false, true], [false, true, true]] {
            let answers = answers.map(|quorumless| {
                Err(if quorumless {
                    unavailable()
                } else {
                    Failure::Network
                })
            });
            assert!(matches!(ask(answers).await.0, Err(Failure::Network)));
        }
        let (answer, _) = ask([1, 2, 3].map(|_| Err(unavailable()))).await;
        assert!(matches!(answer, Err(Failure::Api(ErrorCode::Unavailable))));
        // The operator reads the most useful reason, whichever voter gave it.
        for reasons in [
            [CONTROL_AUTHENTICATION_FAILED, CONTROL_ENDPOINT_UNREACHABLE],
            [CONTROL_CERTIFICATE_TIME, CONTROL_TLS_INCOMPLETE],
            [CONTROL_TLS_INCOMPLETE, CONTROL_ENDPOINT_UNREACHABLE],
        ] {
            for turned in [false, true] {
                let mut order = reasons;
                if turned {
                    order.reverse();
                }
                let [first, second] = order.map(|reason| Err(local(reason)));
                let (answer, _) = ask([first, second, Err(unavailable())]).await;
                match answer {
                    Err(Failure::Local(reason)) => assert_eq!(reason, reasons[0]),
                    answer => panic!("{answer:?}"),
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_is_cut_off_reports_early_once_in_each_interval() {
        let (cut_off, soon) = tokio::sync::watch::channel(());
        let refused = |code| noticed(&cut_off, Err(Failure::Api(code))).err().unwrap();
        let start = tokio::time::Instant::now();
        let mut turns = ReportTurns::new(soon);
        // Control would refuse a second report right after the first one.
        refused(ErrorCode::Unavailable);
        turns.next().await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        refused(ErrorCode::NotFound);
        turns.next().await;
        assert_eq!(start.elapsed(), REPORT_INTERVAL);
        refused(ErrorCode::Unavailable);
        turns.next().await;
        // Control refuses two reports within five seconds.
        let early = REPORT_INTERVAL + Duration::from_secs(6);
        assert_eq!(start.elapsed(), early);

        // Still cut off: the next one waits a whole interval.
        for reports in 1..=2 {
            refused(ErrorCode::InvalidCredentials);
            turns.next().await;
            assert_eq!(start.elapsed(), early + REPORT_INTERVAL * reports);
        }
    }

    #[test]
    fn a_host_is_cut_off_when_no_voter_would_answer() {
        let (cut_off, mut soon) = tokio::sync::watch::channel(());
        let mut counts = |failure| {
            noticed(&cut_off, Err(failure)).err().unwrap();
            let counts = soon.has_changed().unwrap();
            soon.mark_unchanged();
            counts
        };
        assert!(counts(Failure::Network));
        assert!(counts(Failure::Api(ErrorCode::Unavailable)));
        assert!(counts(Failure::Api(ErrorCode::InvalidCredentials)));
        // A read of the mesh names the connection.
        assert!(counts(local(CONTROL_ENDPOINT_UNREACHABLE)));
        assert!(counts(local(CONTROL_TLS_INCOMPLETE)));
        assert!(!counts(Failure::Api(ErrorCode::NotFound)));
        assert!(!counts(local("unexpected mesh reply")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_takes_the_first_voter_that_can_answer() {
        let start = tokio::time::Instant::now();
        let asked = std::cell::RefCell::new(Vec::new());
        // The first never answers and the second has no quorum.
        let answer = first_voter(&[1, 2, 3], NEXT_VOTER, |&voter| {
            asked.borrow_mut().push(voter);
            async move {
                match voter {
                    1 => std::future::pending().await,
                    2 => Err(Failure::Api(ErrorCode::Unavailable)),
                    _ => Ok(voter),
                }
            }
        })
        .await;
        assert_eq!((answer.unwrap(), asked.take()), (3, vec![1, 2, 3]));
        assert_eq!(start.elapsed(), NEXT_VOTER);

        // A slow voter still counts when it answers first.
        let answer = first_voter(&[1, 2, 3], NEXT_VOTER, |&voter| async move {
            tokio::time::sleep(NEXT_VOTER * voter + NEXT_VOTER / 2).await;
            Ok(voter)
        })
        .await;
        assert_eq!(answer.unwrap(), 1);

        // A refusal is an answer, and a healthy voter is the only one asked.
        let answer = first_voter(&[1, 2, 3], NEXT_VOTER, |&voter| {
            asked.borrow_mut().push(voter);
            std::future::ready(Err::<(), _>(Failure::Api(ErrorCode::NotFound)))
        })
        .await;
        assert!(matches!(answer, Err(Failure::Api(ErrorCode::NotFound))));
        assert_eq!(asked.take(), [1]);
    }

    #[tokio::test]
    async fn a_member_knows_which_addresses_belong_to_one_voter() {
        let fixture = crate::node_enrolment::control::renewal_tests::heartbeat_tls().await;
        let addresses = [1, 2, 3, 4].map(|port| SocketAddr::from(([192, 0, 2, 1], port)));
        let contacted = addresses[..3].to_vec();
        let mut state =
            MemberState::vm_pair_fixture(fixture.issued, &fixture.checkpoint, contacted.clone());
        state.checkpoint.as_mut().unwrap().endpoints = [
            (Uuid::from_u128(1), vec![addresses[0], addresses[2]]),
            (Uuid::from_u128(2), vec![addresses[1], addresses[3]]),
        ]
        .into();
        let voters = |state: &MemberState| {
            let voters = state.for_each_voter();
            voters
                .into_iter()
                .map(|voter| voter.endpoints)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            voters(&state),
            [vec![addresses[0], addresses[2]], vec![addresses[1]]]
        );
        // Without a checkpoint they all belong to the only voter it knows.
        state.checkpoint = None;
        assert_eq!(voters(&state), [contacted]);
    }

    #[tokio::test(start_paused = true)]
    async fn vm_placement_retries_a_follower_or_lost_reply_but_preserves_a_refusal() {
        let endpoints = [1001, 1002, 1003].map(|port| SocketAddr::from(([127, 0, 0, 1], port)));
        let attempted = std::cell::RefCell::new(Vec::new());
        let start = tokio::time::Instant::now();
        let result = retry_vm_placement(&endpoints, |address| {
            attempted.borrow_mut().push(address);
            async move {
                match address.port() {
                    1001 => Err(local(canaverald::CONTAINER_RENEWAL_DISABLED)),
                    1002 => std::future::pending().await,
                    _ => Ok(address),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(result, endpoints[2]);
        assert_eq!(*attempted.borrow(), endpoints);
        assert!(start.elapsed() < DEADLINE);

        attempted.borrow_mut().clear();
        let result = retry_vm_placement(&endpoints, |address| {
            attempted.borrow_mut().push(address);
            std::future::ready(Err::<(), _>(Failure::Api(
                ErrorCode::PermanentReportAuthority,
            )))
        })
        .await;
        assert!(matches!(
            result,
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        ));
        assert_eq!(*attempted.borrow(), endpoints[..1]);
    }

    #[tokio::test]
    async fn vm_placement_exports_only_a_verified_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            MemberState::vm_placement(dir.path()),
            Err(Failure::Local("node is not enrolled"))
        ));

        let fixture = super::super::control::renewal_tests::heartbeat_tls().await;
        let checkpoint = fixture.checkpoint;
        let (endpoints, pins) = checkpoint.enrolment_material();
        let host = fixture.issued.subject.actor();
        let mut state =
            MemberState::placement_fixture(endpoints[0], pins[0].clone(), fixture.issued);
        state.authorities = pins;
        state.private_key = STANDARD.encode(fixture.key.serialize_der());
        state.write(dir.path(), false).unwrap();
        assert!(matches!(
            MemberState::vm_placement(dir.path()),
            Err(Failure::Local("node has no verified control checkpoint"))
        ));

        state = state.with_placement_checkpoint(checkpoint.clone());
        state.write(dir.path(), true).unwrap();
        let export = MemberState::vm_placement(dir.path()).unwrap();
        assert_eq!(
            export,
            serde_json::json!({
                "host": host,
                "checkpoint": checkpoint,
                "images": [],
            })
        );
        #[cfg(target_os = "linux")]
        serde_json::from_value::<super::super::supervisor::sessions::live::Manifest>(export)
            .unwrap();

        state.authorities = vec![authority()];
        state.write(dir.path(), true).unwrap();
        assert!(matches!(
            MemberState::vm_placement(dir.path()),
            Err(Failure::Local("node has no verified control checkpoint"))
        ));
    }

    #[tokio::test]
    async fn vm_launch_is_checked_before_admission_and_before_returning_start() {
        use canaveral_domain::testing::compute::vm_spec;
        use canaverald::compute::spec::vm_launch_digest;
        use std::{cell::RefCell, collections::VecDeque};

        let spec = |arch| match vm_spec(arch).workload {
            PermanentConfig::Vm(vm) => vm,
            _ => unreachable!(),
        };
        let prepared = spec("aarch64");
        let changed = spec("x86_64");
        let launch = Some(vm_launch_digest(&prepared));
        let run = async |first, second: Option<Result<VmSpec, Failure>>| {
            let events = RefCell::new(Vec::new());
            let mut replies: VecDeque<_> = std::iter::once(first).chain(second).collect();
            let reply = authorize_current_vm(
                launch,
                || {
                    events.borrow_mut().push("read");
                    std::future::ready(replies.pop_front().unwrap())
                },
                || {
                    events.borrow_mut().push("admit");
                    std::future::ready(Ok(42))
                },
            )
            .await;
            (reply, events.into_inner())
        };
        assert!(matches!(
            run(Ok(changed.clone()), None).await,
            (Err(Failure::Api(ErrorCode::PermanentReportAuthority)), events) if events == ["read"]
        ));
        assert!(matches!(
            run(Ok(prepared.clone()), Some(Ok(changed))).await,
            (Err(Failure::Api(ErrorCode::PermanentReportAuthority)), events) if events == ["read", "admit", "read"]
        ));
        assert!(matches!(
            run(Ok(prepared.clone()), Some(Err(Failure::Network))).await,
            (Err(Failure::Network), events) if events == ["read", "admit", "read"]
        ));
        assert!(matches!(
            run(Ok(prepared.clone()), Some(Ok(prepared))).await,
            (Ok(42), events) if events == ["read", "admit", "read"]
        ));
    }

    #[tokio::test]
    async fn control_contact_distinguishes_unreachable_transport_and_authentication() {
        let mut params = CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let certificate = params.self_signed(&key().unwrap()).unwrap();
        let root = PublicControlCa::from_base64(&STANDARD.encode(certificate.der())).unwrap();
        let Err(unreachable) = connect(&[], &[root], None).await else {
            panic!("there were no endpoints to connect to");
        };
        assert_eq!(
            control_contact_condition(&unreachable),
            Some("control_endpoint_unreachable")
        );
        let eof = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
        assert!(handshake_error(&eof).is_none());
        assert_eq!(
            control_contact_condition(&local(CONTROL_TLS_INCOMPLETE)),
            Some("control_tls_incomplete")
        );
        let rejected = std::io::Error::other(rustls::Error::AlertReceived(
            rustls::AlertDescription::UnknownCA,
        ));
        assert_eq!(
            control_contact_condition(&handshake_error(&rejected).unwrap()),
            Some("control_authentication_failed")
        );
    }

    #[tokio::test]
    async fn bootstrap_refuses_a_saved_member_from_a_different_incarnation() {
        let dir = tempfile::tempdir().unwrap();
        let key = key().unwrap();
        let private_key = STANDARD.encode(key.serialize_der());
        let subject = SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 2,
        };
        let old = SubjectId {
            incarnation: 1,
            ..subject
        };
        let mut params = CertificateParams::default();
        let replication = old.replication_identity();
        params.subject_alt_names = vec![
            rcgen::SanType::URI(old.uri().try_into().unwrap()),
            rcgen::SanType::URI(replication.certificate_uri().try_into().unwrap()),
            rcgen::SanType::DnsName(replication.certificate_dns_name().try_into().unwrap()),
        ];
        let leaf = params.self_signed(&key).unwrap();
        let checkpoint = Checkpoint {
            installation_id: subject.installation_id,
            epoch: EPOCH,
            position: Position {
                term: 1,
                index: 1,
                leader: subject.node_id,
            },
            predecessor: None,
            voter_sets: vec![[subject.node_id].into()],
            authorities: Default::default(),
            api_endpoints: Default::default(),
            endpoints: Default::default(),
            peers: Default::default(),
            leaf_pins: Default::default(),
            final_disposition: None,
            alternate_leaf_pins: Default::default(),
        };
        MemberState {
            installation_id: old.installation_id,
            node_id: old.node_id,
            endpoints: vec![],
            authorities: vec![],
            epoch: initial_epoch(),
            _bundle_revision: 0,
            checkpoint: Some(checkpoint.clone()),
            renewal_handoff: None,
            private_key: private_key.clone(),
            pending_mesh_key: None,
            phase: Phase::Active {
                certificate: Issued {
                    subject: old,
                    certificate: STANDARD.encode(leaf.der()),
                },
            },
        }
        .write(dir.path(), false)
        .unwrap();
        assert!(
            MemberState::bootstrap(dir.path(), old, &private_key, checkpoint.clone())
                .await
                .is_ok()
        );
        assert!(matches!(
            MemberState::bootstrap(dir.path(), subject, &private_key, checkpoint).await,
            Err(HostEnrolmentFailure::Stop(Failure::Local(
                "member enrolment does not match this control node"
            )))
        ));
    }

    #[tokio::test]
    async fn a_control_node_says_when_its_executor_serves_its_volumes() {
        let directory = tempfile::tempdir().unwrap();
        for executor in [true, false] {
            let inventory = canaverald::host_inventory(directory.path(), executor)
                .await
                .unwrap();
            assert_eq!(
                inventory.features.contains(EXECUTOR_VOLUMES_FEATURE),
                executor
            );
        }
    }

    #[tokio::test]
    async fn heartbeat_reports_missing_control_endpoints() {
        let fixture = super::super::control::renewal_tests::heartbeat_tls().await;
        let mut state = MemberState::placement_fixture(
            fixture.listener.local_addr().unwrap(),
            fixture
                .checkpoint
                .authorities
                .values()
                .next()
                .unwrap()
                .clone(),
            fixture.issued,
        )
        .with_placement_checkpoint(fixture.checkpoint);
        state.endpoints.clear();
        let mut worker = HeartbeatWorker::default();
        let result =
            submit_heartbeat_wire(&state, &fixture.key, fixture.heartbeat, None, &mut worker).await;
        assert!(matches!(result, Err(ContactFailure::NoControlEndpoints)));
    }

    #[tokio::test]
    async fn heartbeat_preserves_not_admitted_after_busy() {
        let fixture = super::super::control::renewal_tests::heartbeat_tls().await;
        let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = fixture.listener.local_addr().unwrap();
        let mut state = MemberState::placement_fixture(
            endpoint,
            fixture
                .checkpoint
                .authorities
                .values()
                .next()
                .unwrap()
                .clone(),
            fixture.issued,
        )
        .with_placement_checkpoint(fixture.checkpoint);
        state.endpoints = vec![endpoint, busy.local_addr().unwrap()];
        let clock = BootClock::open().unwrap();
        let (boot, sent) = clock.sample().unwrap();
        let mut heartbeat = fixture.heartbeat;
        heartbeat.request.origin.boot = boot;
        heartbeat.request.sent = sent;
        let serve = |listener: tokio::net::TcpListener, reason| {
            let acceptor = fixture.acceptor.clone();
            async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = acceptor.accept(stream).await.unwrap();
                assert!(matches!(
                    read_frame(&mut stream, REQUEST_LIMIT).await.unwrap(),
                    Request::Heartbeat { attempt: None, .. }
                ));
                write_frame(
                    &mut stream,
                    &Reply::RenewalRefused {
                        reason,
                        leader: None,
                        not_submitted: true,
                    },
                    REPLY_LIMIT,
                )
                .await
                .unwrap();
            }
        };
        let mut worker = HeartbeatWorker::default();
        let (_, _, result) = tokio::join!(
            serve(fixture.listener, renewal::Refused::NotAdmitted),
            serve(busy, renewal::Refused::Busy),
            submit_heartbeat_wire(&state, &fixture.key, heartbeat, Some(&clock), &mut worker),
        );
        assert!(matches!(
            result,
            Err(ContactFailure::Refused(renewal::Refused::NotAdmitted))
        ));
    }

    #[tokio::test]
    async fn heartbeat_worker_retries_at_five_seconds_with_the_original_request() {
        use super::super::control::renewal_tests::{HeartbeatTls, heartbeat_tls};
        use canaveral_supervisor::renewal::{LogId, RenewalGrant};
        let HeartbeatTls {
            listener,
            acceptor,
            checkpoint,
            key,
            issued,
            mut heartbeat,
            signer,
        } = heartbeat_tls().await;
        let (origin, now) = BootClock::open().unwrap().sample().unwrap();
        heartbeat.request.origin.boot = origin;
        heartbeat.request.sent = now;
        let endpoint = listener.local_addr().unwrap();
        let stalled_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stalled_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let state = MemberState {
            installation_id: issued.subject.installation_id,
            node_id: issued.subject.node_id,
            endpoints: vec![
                stalled_a.local_addr().unwrap(),
                stalled_b.local_addr().unwrap(),
                endpoint,
            ],
            authorities: checkpoint.authorities.values().cloned().collect(),
            epoch: initial_epoch(),
            _bundle_revision: 0,
            checkpoint: Some(checkpoint),
            renewal_handoff: None,
            private_key: String::new(),
            pending_mesh_key: None,
            phase: Phase::Active {
                certificate: issued,
            },
        };
        let term = heartbeat.term_floor.max(1) + 1;
        let issuer = state.node_id;
        let (_observed, latest) = tokio::sync::watch::channel(state);
        let (host, mut supervisor) = HostHeartbeats::channel();
        let start = tokio::time::Instant::now();
        let worker = tokio::spawn(async move {
            drive_heartbeats(host, latest, &key, AuthorityEpoch::BOOTSTRAP).await
        });
        let server = async {
            for round in 0..4 {
                for submitted in [false, true] {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut stream = acceptor.accept(stream).await.unwrap();
                    let Request::Heartbeat { envelope, attempt } =
                        read_frame(&mut stream, REQUEST_LIMIT).await.unwrap()
                    else {
                        panic!("expected heartbeat");
                    };
                    assert_eq!(
                        Message::decode(&STANDARD.decode(envelope).unwrap()).unwrap(),
                        Message::Request(heartbeat)
                    );
                    if !submitted {
                        assert!(attempt.is_none());
                        write_frame(&mut stream, &Reply::RenewalReady { term }, REPLY_LIMIT)
                            .await
                            .unwrap();
                        continue;
                    }
                    let attempt = attempt.unwrap();
                    assert_eq!(attempt.term, term);
                    assert_eq!(attempt.retry, round > 1);
                    assert!(!attempt.budget().is_zero());
                    // The first round reaches this control last, within the
                    // third of the budget the stalled ones left. Later rounds
                    // start with it and, after its `RenewalReady`, may
                    // submit until a third before the round's end.
                    let share = renewal::contact_budget() / 3;
                    if round == 0 {
                        assert!(attempt.budget() < share);
                    } else {
                        assert!(attempt.budget() > share);
                        assert!(attempt.budget() < renewal::contact_budget() - share);
                    }
                    if round == 0 {
                        write_frame(
                            &mut stream,
                            &Reply::RenewalRefused {
                                reason: renewal::Refused::Unavailable,
                                not_submitted: true,
                                leader: None,
                            },
                            REPLY_LIMIT,
                        )
                        .await
                        .unwrap();
                        continue;
                    }
                    if round == 1 {
                        continue; // Lose the first reply after admission.
                    }
                    let signed_term = if round == 2 { term - 1 } else { term };
                    let grant = Message::Grant(RenewalGrant {
                        heartbeat,
                        issuer,
                        renewal: LogId {
                            term: signed_term,
                            index: heartbeat.policy.roster.index + 1,
                            leader: issuer,
                        },
                        required_revocation: 0,
                    });
                    let bytes = grant.encode().unwrap();
                    let signature = signer.sign(&Message::signing_bytes(&bytes)).unwrap();
                    write_frame(
                        &mut stream,
                        &Reply::Renewal {
                            envelope: STANDARD.encode(bytes),
                            signature: STANDARD.encode(signature),
                        },
                        REPLY_LIMIT,
                    )
                    .await
                    .unwrap();
                }
            }
        };
        let driver = async {
            for round in 0..4 {
                let SupervisorHeartbeat::Record { retry, reply } = supervisor.recv().await.unwrap()
                else {
                    panic!("delivered a stale-term grant");
                };
                assert_eq!(retry, (round > 0).then_some(heartbeat.request.challenge));
                assert!((tokio::time::Instant::now() - start) >= HEARTBEAT_INTERVAL * round);
                reply.send(Ok(heartbeat)).unwrap();
            }
            let SupervisorHeartbeat::Deliver(reply) = supervisor.recv().await.unwrap() else {
                panic!("worker did not deliver the valid grant");
            };
            assert!(matches!(reply.message(), Message::Grant(grant) if grant.renewal.term == term));
        };
        let stalled = async move {
            let _a = stalled_a.accept().await.unwrap();
            let _b = stalled_b.accept().await.unwrap();
            std::future::pending::<()>().await;
        };
        let stalls = tokio::spawn(stalled);
        tokio::time::timeout(HEARTBEAT_INTERVAL * 4, async {
            tokio::join!(server, driver);
        })
        .await
        .unwrap();
        stalls.abort();
        worker.abort();
        assert!(stalls.await.unwrap_err().is_cancelled());
        assert!(worker.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn endpoint_reply_for_another_recipient_is_rejected() {
        use super::super::control::renewal_tests::{HeartbeatTls, heartbeat_tls};
        let HeartbeatTls {
            listener,
            acceptor,
            checkpoint,
            key,
            issued,
            ..
        } = heartbeat_tls().await;
        let subject = issued.subject;
        let state = MemberState {
            installation_id: subject.installation_id,
            node_id: subject.node_id,
            endpoints: vec![listener.local_addr().unwrap()],
            authorities: checkpoint.authorities.values().cloned().collect(),
            epoch: initial_epoch(),
            _bundle_revision: 0,
            checkpoint: Some(checkpoint),
            renewal_handoff: None,
            private_key: String::new(),
            pending_mesh_key: None,
            phase: Phase::Active {
                certificate: issued,
            },
        };
        let work = super::super::executor::tests::fixture().1.work;
        let other = SubjectId {
            incarnation: subject.incarnation + 1,
            ..subject
        };
        for (recipient, accepted) in [(subject, true), (other, false)] {
            let server = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = acceptor.accept(stream).await.unwrap();
                let Request::PlacementV1 {
                    request: placement::Request::ServiceEndpoints { nonce, object, .. },
                } = read_frame(&mut stream, REQUEST_LIMIT).await.unwrap()
                else {
                    panic!("expected an endpoint read");
                };
                let reply = placement::Reply::Endpoints {
                    nonce,
                    controller: subject.actor(),
                    recipient,
                    object,
                    page: ServiceEndpointPage {
                        revision: Cursor(1),
                        clock: 1,
                        items: Vec::new(),
                        next_after: None,
                    },
                };
                write_frame(
                    &mut stream,
                    &Reply::PlacementV1 { reply },
                    placement::REPLY_BYTES,
                )
                .await
                .unwrap();
            };
            let request = placement::Request::ServiceEndpoints {
                nonce: Uuid::new_v4(),
                consumer: work,
                object: work.object,
                after: None,
            };
            let (probe, _unused) = mesh::probe_channel();
            let ((), reply) = tokio::join!(server, contact_placement(&state, &key, request, probe));
            assert_eq!(reply.is_ok(), accepted, "recipient {recipient:?}");
        }

        let read = || {
            contact_placement(
                &state,
                &key,
                placement::Request::ServiceEndpoints {
                    nonce: Uuid::new_v4(),
                    consumer: work,
                    object: work.object,
                    after: None,
                },
                mesh::probe_channel().0,
            )
        };
        let interrupted = async {
            drop(listener.accept().await.unwrap());
        };
        let ((), reply) = tokio::join!(interrupted, read());
        assert!(matches!(reply, Err(Failure::Network)));
        drop(listener);
        assert!(matches!(read().await, Err(Failure::Network)));
    }

    #[tokio::test]
    async fn heartbeat_rejects_a_valid_signature_from_the_wrong_term() {
        use canaveral_supervisor::renewal::{LogId, RenewalGrant};
        let fixture = super::super::control::renewal_tests::heartbeat_tls().await;
        let roster = roster_from_verified_checkpoint(
            &fixture.checkpoint,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap();
        let heartbeat = fixture.heartbeat;
        let peer = fixture.issued.subject.node_id;
        let sent_term = heartbeat.term_floor.max(1) + 1;
        let contact = HeartbeatContact {
            identity: (&fixture.key, &fixture.issued),
            checkpoint: &fixture.checkpoint,
            roots: vec![],
            heartbeat,
            roster,
            envelope: String::new(),
        };
        for signed_term in [sent_term - 1, sent_term, sent_term + 1] {
            let grant = Message::Grant(RenewalGrant {
                heartbeat,
                issuer: peer,
                renewal: LogId {
                    term: signed_term,
                    index: heartbeat.policy.roster.index + 1,
                    leader: peer,
                },
                required_revocation: 0,
            });
            let bytes = grant.encode().unwrap();
            let signature = fixture
                .signer
                .sign(&Message::signing_bytes(&bytes))
                .unwrap();
            assert!(VerifiedEnvelope::verify(&bytes, &signature, &contact.roster).is_ok());
            let result = contact.verify(
                Reply::Renewal {
                    envelope: STANDARD.encode(bytes),
                    signature: STANDARD.encode(signature),
                },
                sent_term,
            );
            assert_eq!(result.is_ok(), signed_term == sent_term);
        }
    }

    #[tokio::test]
    async fn heartbeat_ignores_hint_for_a_trusted_nonvoter() {
        let fixture = super::super::control::renewal_tests::heartbeat_tls().await;
        let mut checkpoint = fixture.checkpoint;
        let nonvoter = Uuid::from_u128(95);
        let address = fixture.listener.local_addr().unwrap();
        checkpoint.endpoints.insert(nonvoter, vec![address]);
        checkpoint.authorities.insert(nonvoter, authority());
        let roster = roster_from_verified_checkpoint(
            &checkpoint,
            canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
        )
        .unwrap();
        let contact = HeartbeatContact {
            identity: (&fixture.key, &fixture.issued),
            checkpoint: &checkpoint,
            roots: vec![],
            heartbeat: fixture.heartbeat,
            roster,
            envelope: String::new(),
        };
        assert_eq!(
            contact.hint(&renewal::LeaderContact {
                id: nonvoter,
                address
            }),
            Err(ContactFailure::RejectedHint)
        );
    }

    fn authority() -> PublicControlCa {
        let key = key().unwrap();
        let mut params = CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        let certificate = params.self_signed(&key).unwrap();
        PublicControlCa::from_base64(&STANDARD.encode(certificate.der())).unwrap()
    }

    async fn pinned_member(
        authorities: Vec<PublicControlCa>,
        endpoints: Vec<SocketAddr>,
    ) -> MemberState {
        MemberState {
            installation_id: Uuid::nil(),
            node_id: Uuid::nil(),
            endpoints,
            authorities,
            epoch: initial_epoch(),
            _bundle_revision: 0,
            checkpoint: None,
            renewal_handoff: None,
            private_key: String::new(),
            pending_mesh_key: None,
            phase: Phase::Pending {
                operation_id: Uuid::nil(),
                previous_incarnation: None,
                name: String::new(),
                inventory: canaverald::inventory(Path::new("."), false).await.unwrap(),
                mesh_public_key: String::new(),
            },
        }
    }

    #[tokio::test]
    async fn member_refuses_a_removed_control_trust_proposal() {
        let former = authority();
        let survivor = authority();
        let legitimate_endpoint = "127.0.0.1:10100".parse().unwrap();
        let fork_endpoint = "127.0.0.1:10200".parse().unwrap();
        let state = pinned_member(
            vec![former.clone(), survivor.clone()],
            vec![legitimate_endpoint],
        )
        .await;
        let before = serde_json::to_value(&state).unwrap();
        // A former control has not lost its key and still matches an old pin.
        // It claims a later revision that drops the survivor, adds a CA the
        // member never pinned, or moves the member to its own endpoint.
        for (authorities, endpoints) in [
            (vec![former.clone()], vec![fork_endpoint]),
            (vec![former.clone()], vec![]),
            (vec![former.clone(), survivor.clone(), authority()], vec![]),
            (vec![former.clone(), survivor.clone()], vec![fork_endpoint]),
            (
                vec![former.clone(), survivor.clone()],
                vec![legitimate_endpoint, fork_endpoint],
            ),
        ] {
            let proposal = Trust {
                revision: u64::MAX,
                authorities,
                endpoints,
                checkpoint: None,
            };
            assert_eq!(
                state.check_trust(&proposal, None).unwrap(),
                TrustView::Refused
            );
        }
        assert_eq!(serde_json::to_value(&state).unwrap(), before);
    }

    #[tokio::test]
    async fn first_checkpoint_preserves_pinned_addresses() {
        let ca = authority();
        let endpoint = "127.0.0.1:10100".parse().unwrap();
        let mut state = pinned_member(vec![ca.clone()], vec![endpoint]).await;
        let voter = Uuid::from_u128(1);
        let mut checkpoint = Checkpoint {
            installation_id: state.installation_id,
            epoch: 1,
            position: canaverald::control_proof::Position {
                index: 1,
                term: 1,
                leader: voter,
            },
            predecessor: None,
            voter_sets: vec![[voter].into()],
            authorities: [(voter, ca.clone())].into(),
            endpoints: [(voter, vec!["127.0.0.1:10200".parse().unwrap()])].into(),
            api_endpoints: Default::default(),
            peers: Default::default(),
            leaf_pins: Default::default(),
            alternate_leaf_pins: Default::default(),
            final_disposition: None,
        };
        let proposal = |checkpoint| Trust {
            revision: 1,
            authorities: vec![ca.clone()],
            endpoints: vec![endpoint],
            checkpoint: Some(checkpoint),
        };
        assert!(
            !state
                .update_trust(proposal(checkpoint.clone()), None)
                .unwrap()
        );
        assert_eq!(state.endpoints, vec![endpoint]);
        assert!(state.checkpoint.is_none());
        checkpoint.endpoints.insert(voter, vec![endpoint]);
        assert!(state.update_trust(proposal(checkpoint), None).unwrap());
    }

    /// The first anchor a control offers must be in the member's own epoch,
    /// the initial one. An otherwise matching anchor at epoch zero or a
    /// newer epoch leaves the member unanchored with its pins.
    #[tokio::test]
    async fn first_checkpoint_must_name_the_members_epoch() {
        let ca = authority();
        let endpoint = "127.0.0.1:10100".parse().unwrap();
        let mut state = pinned_member(vec![ca.clone()], vec![endpoint]).await;
        let before = serde_json::to_value(&state).unwrap();
        let voter = Uuid::from_u128(1);
        let installation_id = state.installation_id;
        let at = |epoch| Trust {
            revision: 1,
            authorities: vec![ca.clone()],
            endpoints: vec![endpoint],
            checkpoint: Some(Checkpoint {
                installation_id,
                epoch,
                position: canaverald::control_proof::Position {
                    index: 1,
                    term: 1,
                    leader: voter,
                },
                predecessor: None,
                voter_sets: vec![[voter].into()],
                authorities: [(voter, ca.clone())].into(),
                endpoints: [(voter, vec![endpoint])].into(),
                api_endpoints: Default::default(),
                peers: Default::default(),
                leaf_pins: Default::default(),
                alternate_leaf_pins: Default::default(),
                final_disposition: None,
            }),
        };
        for epoch in [0, EPOCH + 1, u64::MAX] {
            let proposal = at(epoch);
            assert_eq!(
                state.check_trust(&proposal, None).unwrap(),
                TrustView::Refused,
                "epoch {epoch}"
            );
            assert!(
                !state.update_trust(proposal, None).unwrap(),
                "epoch {epoch}"
            );
            assert_eq!(serde_json::to_value(&state).unwrap(), before);
        }
        let current = at(EPOCH);
        assert_eq!(
            state.check_trust(&current, None).unwrap(),
            TrustView::Pinned
        );
        assert!(state.update_trust(current, None).unwrap());
        assert_eq!(state.checkpoint.as_ref().unwrap().epoch, EPOCH);
    }

    #[tokio::test]
    async fn first_checkpoint_must_match_the_persisted_offer_epoch_in_both_directions() {
        let ca = authority();
        let endpoint = "127.0.0.1:10100".parse().unwrap();
        let voter = Uuid::from_u128(1);
        for offer_epoch in [None, Some(1), Some(2)] {
            let directory = tempfile::tempdir().unwrap();
            let mut state = pinned_member(vec![ca.clone()], vec![endpoint]).await;
            state.epoch = offer_epoch.unwrap_or_else(initial_epoch);
            let epoch = state.epoch;
            state.write(directory.path(), false).unwrap();
            // The first reply can arrive after a crash. Only noninitial
            // epochs add a field to the existing private state file.
            let mut state = MemberState::read(directory.path()).unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(&state).unwrap().get("epoch").is_some(),
                epoch != 1
            );
            assert!(state.accepts_epoch(offer_epoch));
            assert_eq!(state.accepts_epoch(None), epoch == 1);
            let proposal = |epoch| Trust {
                revision: 1,
                authorities: vec![ca.clone()],
                endpoints: vec![endpoint],
                checkpoint: Some(Checkpoint {
                    installation_id: Uuid::nil(),
                    epoch,
                    position: canaverald::control_proof::Position {
                        index: 1,
                        term: 1,
                        leader: voter,
                    },
                    predecessor: None,
                    voter_sets: vec![[voter].into()],
                    authorities: [(voter, ca.clone())].into(),
                    endpoints: [(voter, vec![endpoint])].into(),
                    api_endpoints: Default::default(),
                    peers: Default::default(),
                    leaf_pins: Default::default(),
                    alternate_leaf_pins: Default::default(),
                    final_disposition: None,
                }),
            };
            let other = if epoch == 1 { 2 } else { 1 };
            assert!(!state.accepts_epoch(Some(other)));
            assert!(!state.update_trust(proposal(other), None).unwrap());
            assert!(state.checkpoint.is_none());
            assert!(state.update_trust(proposal(epoch), None).unwrap());
            state.write(directory.path(), true).unwrap();
            let mut state = MemberState::read(directory.path()).unwrap().unwrap();
            assert_eq!(state.checkpoint.as_ref().unwrap().epoch, epoch);
            state.checkpoint.as_mut().unwrap().epoch = other;
            state.write(directory.path(), true).unwrap();
            assert!(MemberState::read(directory.path()).is_err());
        }
    }

    #[tokio::test]
    async fn member_accepts_the_committed_view_that_matches_its_pins() {
        let first = authority();
        let second = authority();
        let endpoint = "127.0.0.1:10100".parse().unwrap();
        let state = pinned_member(vec![first.clone(), second.clone()], vec![endpoint]).await;
        for (revision, endpoints) in [(0, vec![]), (7, vec![endpoint])] {
            let committed = Trust {
                revision,
                authorities: vec![second.clone(), first.clone()],
                checkpoint: None,
                endpoints,
            };
            assert_eq!(
                state.check_trust(&committed, None).unwrap(),
                TrustView::Pinned
            );
        }
    }

    /// Member operations run only in the bootstrap epoch in this build. An
    /// authentic or edited pin of a later epoch opens no lane and leaves no
    /// dispatch journal behind.
    #[tokio::test]
    async fn a_member_pinned_outside_the_bootstrap_epoch_starts_nothing() {
        let fixture = super::super::control::renewal_tests::heartbeat_tls().await;
        let ca = fixture
            .checkpoint
            .authorities
            .values()
            .next()
            .unwrap()
            .clone();
        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = unused.local_addr().unwrap();
        drop(unused);
        let mut state = MemberState::placement_fixture(endpoint, ca, fixture.issued);
        state.private_key = STANDARD.encode(fixture.key.serialize_der());
        assert_eq!(state.operating_epoch().unwrap(), AuthorityEpoch::BOOTSTRAP);
        for epoch in [2, 3, u64::MAX] {
            let mut edited = state.clone();
            edited.epoch = epoch;
            assert!(edited.operating_epoch().is_err(), "epoch {epoch}");
            let directory = tempfile::tempdir().unwrap();
            let runtime = tempfile::tempdir().unwrap();
            let mesh = mesh::Config {
                advertise: None,
                listen_port: 0,
                interface: "cvltest".into(),
                socket: runtime.path().join("mesh.sock"),
            };
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                run_member(
                    edited,
                    directory.path(),
                    runtime.path(),
                    RENEW_BEFORE_SECONDS,
                    mesh.member(),
                    MemberServices::default(),
                    std::future::pending(),
                ),
            )
            .await;
            assert!(matches!(result, Ok(Err(_))), "epoch {epoch}");
            assert!(!directory.path().join("remote-dispatch.json").exists());
        }
    }

    // Even the heartbeat worker that forwards requests directly to control
    // must keep its startup pin. A crossed epoch gets no supervisor contact.
    #[tokio::test(start_paused = true)]
    async fn a_watched_epoch_change_skips_heartbeat_requests_until_the_pin_matches() {
        let fixture = super::super::control::renewal_tests::heartbeat_tls().await;
        let mut state = MemberState::placement_fixture(
            fixture.listener.local_addr().unwrap(),
            fixture
                .checkpoint
                .authorities
                .values()
                .next()
                .unwrap()
                .clone(),
            fixture.issued,
        );
        let pin = state.operating_epoch().unwrap();
        state.epoch = 2;
        let (watched, latest) = tokio::sync::watch::channel(state);
        let (host, mut supervisor) = HostHeartbeats::channel();
        let worker = tokio::spawn(async move {
            drive_heartbeats(host, latest, &fixture.key, pin).await;
        });
        assert!(
            tokio::time::timeout(HEARTBEAT_INTERVAL * 2, supervisor.recv())
                .await
                .is_err()
        );
        watched.send_modify(|current| current.epoch = initial_epoch());
        assert!(matches!(
            tokio::time::timeout(HEARTBEAT_INTERVAL * 2, supervisor.recv()).await,
            Ok(Some(SupervisorHeartbeat::Record { retry: None, .. }))
        ));
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
    }

    /// Every lane reads the watched member state through its startup pin. A
    /// watched state that names another epoch is refused, never adopted.
    #[tokio::test]
    async fn lanes_refuse_a_watched_state_that_changed_epoch() {
        let fixture = super::super::control::renewal_tests::heartbeat_tls().await;
        let ca = fixture
            .checkpoint
            .authorities
            .values()
            .next()
            .unwrap()
            .clone();
        let endpoint = fixture.listener.local_addr().unwrap();
        let state = MemberState::placement_fixture(endpoint, ca, fixture.issued);
        let (watched, latest) = tokio::sync::watch::channel(state.clone());
        let pin = AuthorityEpoch::BOOTSTRAP;
        assert!(pinned_state(&latest, pin).is_ok());
        for epoch in [0, 2, u64::MAX] {
            let mut changed = state.clone();
            changed.epoch = epoch;
            watched.send_replace(changed);
            assert!(pinned_state(&latest, pin).is_err(), "epoch {epoch}");
        }
        watched.send_replace(state);
        assert!(pinned_state(&latest, pin).is_ok());
    }
}
