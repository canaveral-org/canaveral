//! Stop a control node that a restore on another machine has replaced.
//!
//! Both have the same identity and keys, so nothing but their terms tells
//! them apart: a restore starts at a term the lost node can never reach. A
//! checkpoint with such a term, signed with this node's own key, proves that
//! a restored node exists. Workers keep the one they follow and show it to a
//! control node that is behind it. The two nodes also show each other
//! theirs, because the lost one still knows the address they share.

use super::{
    DEADLINE, Failure, PublicControlCa, REPLY_LIMIT, REQUEST_LIMIT, Reply, Request,
    control::Authority, crypto_error, key_from_base64, member::connect, now, private_file,
    read_frame, write_frame,
};
use canaveral_store::SqliteStore;
use canaverald::control_proof::{self, Checkpoint, Proof};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;

const FILE: &str = "superseded.json";
const ASK: Duration = Duration::from_secs(60);
/// The first question is asked before anything may run.
const FIRST: Duration = Duration::from_secs(5);

/// Whether `proof` shows that a restored node took the place of `node`. Read
/// its own newest checkpoint `own` after the proof came in: then nothing this
/// node signed itself can be ahead of it.
fn supersedes(proof: &Proof, own: &Checkpoint, node: Uuid) -> bool {
    proof.checkpoint.installation_id == own.installation_id
        && proof.checkpoint.position.term > own.position.term
        && proof.has_valid_signature(own, node)
}

/// This node's own newest checkpoint, signed.
async fn latest(store: &SqliteStore, ca: &Authority) -> Result<Proof, Failure> {
    let checkpoint = control_proof::current(store)
        .await
        .map_err(|_| crypto_error())?;
    let signer = ca.node.node_id;
    let key = key_from_base64(&ca.private_key)?;
    let signature = control_proof::attest(store, &checkpoint, signer, &key)
        .await
        .map_err(|_| crypto_error())?;
    Ok(Proof {
        checkpoint,
        signatures: BTreeMap::from([(signer, signature)]),
    })
}

/// Show `proof` to the control node at `endpoints` and return its own.
pub(super) async fn show(
    endpoints: &[SocketAddr],
    authorities: &[PublicControlCa],
    proof: Proof,
) -> Result<Proof, Failure> {
    let mut stream = connect(endpoints, authorities, None).await?;
    tokio::time::timeout(DEADLINE, async {
        write_frame(&mut stream, &Request::ControlV1 { proof }, REQUEST_LIMIT).await?;
        match read_frame(&mut stream, REPLY_LIMIT).await? {
            Reply::Checkpoint { proof: Some(proof) } => Ok(proof),
            _ => Err(crypto_error()),
        }
    })
    .await
    .map_err(|_| Failure::Network)?
}

/// Stops this control node for good once it has been replaced.
pub(crate) struct Fence {
    state: PathBuf,
    /// Where this node itself listens for other machines.
    listening: Option<SocketAddr>,
    stopped: watch::Sender<bool>,
}

impl Fence {
    pub(crate) fn new(state: &Path, listening: Option<SocketAddr>) -> Self {
        Self {
            state: state.to_owned(),
            listening,
            stopped: watch::Sender::new(false),
        }
    }

    /// Answer a proof with this node's own. Only one signed by this node or
    /// by its replacement gets an answer. Everyone can ask, so any other is
    /// refused before it costs a read, and `admit` limits the rest.
    pub(super) async fn answer(
        &self,
        store: &SqliteStore,
        ca: &Authority,
        proof: &Proof,
        admit: impl FnOnce() -> Result<(), Failure>,
    ) -> Result<Proof, Failure> {
        if !proof.is_signed_with(&ca.certificate, ca.node.node_id) {
            return Err(crypto_error());
        }
        admit()?;
        let own = latest(store, ca).await?;
        self.check(proof, &own.checkpoint, ca.node.node_id);
        Ok(own)
    }

    fn check(&self, proof: &Proof, own: &Checkpoint, node: Uuid) {
        if !supersedes(proof, own, node) || self.stopped.send_replace(true) {
            return;
        }
        let seen = serde_json::json!({"seenAt": now(), "position": proof.checkpoint.position});
        if let Err(error) =
            private_file::write_durable(&self.state.join(FILE), seen.to_string().as_bytes(), true)
        {
            tracing::error!(condition = "control_superseded_unrecorded", %error, "could not record that this control node was replaced");
        }
        tracing::error!(
            condition = "control_superseded",
            "a newer control node took the place of this one, which stops"
        );
    }

    /// Resolves once this node has to stop.
    pub(crate) async fn stopped(&self) -> Failure {
        let _ = self.stopped.subscribe().wait_for(|stopped| *stopped).await;
        replaced()
    }

    /// Ask at the address this node had whether another one answers there.
    /// A node that finds itself, or nobody, carries on. While this machine has
    /// that address, only the others can tell: a question would come back to
    /// this node, which does not answer yet when it starts.
    async fn ask(&self, store: &SqliteStore) -> Result<(), Failure> {
        let ca = super::load::<Authority>(&self.state.join(super::control::CA_FILE))?
            .ok_or_else(crypto_error)?;
        let own = latest(store, &ca).await?;
        let node = ca.node.node_id;
        let mut endpoints = own
            .checkpoint
            .endpoints
            .get(&node)
            .cloned()
            .unwrap_or_default();
        endpoints.retain(|endpoint| !self.is_here(*endpoint));
        if endpoints.is_empty() {
            return Ok(());
        }
        let other = show(&endpoints, &[ca.certificate], own).await?;
        let own = control_proof::current(store)
            .await
            .map_err(|_| crypto_error())?;
        self.check(&other, &own, node);
        Ok(())
    }

    /// Whether a connection to `endpoint` ends at this node's own listener.
    fn is_here(&self, endpoint: SocketAddr) -> bool {
        self.listening
            .is_some_and(|listening| listening.port() == endpoint.port())
            && is_local(endpoint)
    }

    /// The first question, before anything may run. Never returns when this
    /// node has to stop.
    pub(crate) async fn clear(&self, store: &SqliteStore) {
        let _ = tokio::time::timeout(FIRST, async {
            // Its own first election may still be under way.
            while control_proof::current(store).await.is_err() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            self.ask(store).await
        })
        .await;
        if *self.stopped.borrow() {
            std::future::pending::<()>().await;
        }
    }

    /// Keep asking: the restored node may start later than this one.
    pub(crate) async fn watch(&self, store: &SqliteStore) {
        loop {
            tokio::time::sleep(ASK).await;
            let _ = self.ask(store).await;
        }
    }
}

/// Whether this machine has the address of `endpoint`: the system then uses it
/// as the source as well. This sends nothing.
fn is_local(endpoint: SocketAddr) -> bool {
    let any: IpAddr = match endpoint {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let source = UdpSocket::bind((any, 0)).and_then(|socket| {
        socket.connect(endpoint)?;
        socket.local_addr()
    });
    source.is_ok_and(|source| source.ip() == endpoint.ip())
}

fn replaced() -> Failure {
    super::local(
        "a newer control node took the place of this one: it was restored from a backup, or the \
         state on this machine is an old copy. This one must not run again. To use this machine \
         for something else, uninstall Canaveral and delete its state first",
    )
}

/// Refuse to use the state of a control node that has been replaced.
pub(super) fn refuse(state: &Path) -> Result<(), Failure> {
    // Assume the worst when it cannot be told.
    match state.join(FILE).try_exists() {
        Ok(false) => Ok(()),
        _ => Err(replaced()),
    }
}
