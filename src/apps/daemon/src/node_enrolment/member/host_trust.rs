//! The node identity as the host executor may use it. An executor under the
//! daemon's own account reads the daemon's file and trusts it as before.
//! Beside a daemon with an account of its own, that file is only a claim:
//! whoever controls the daemon can write it. The executor then keeps a pin
//! in its private directory, and only a checkpoint chain that the pinned
//! control voters signed moves the pin.
use super::*;
use canaverald::control_proof::follow;
use std::path::PathBuf;
use std::sync::Mutex;

pub(in crate::node_enrolment) const PIN: &str = "control-trust.json";
pub(in crate::node_enrolment) const UNPINNED: &str = "host_executor_control_trust_missing";
pub(in crate::node_enrolment) const UNPROVEN: &str = "host_executor_control_trust_unproven";
pub(in crate::node_enrolment) const CHANGED: &str = "host_executor_enrolment_changed";
const MISSING: &str = "host_executor_enrolment_missing";

/// What the executor's owner accepted: this node, and the control voters
/// whose signatures it follows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct Pin {
    subject: SubjectId,
    checkpoint: Checkpoint,
}

#[derive(Clone)]
pub(in crate::node_enrolment) enum Identity {
    /// The executor runs under the daemon's account.
    Shared { state: PathBuf },
    /// The daemon runs under `account`; `pin` is private to the executor.
    Pinned {
        state: PathBuf,
        account: u32,
        pin: PathBuf,
        /// One reader moves the pin at a time, so it never moves back.
        moving: Arc<Mutex<()>>,
    },
}

impl Identity {
    pub(in crate::node_enrolment) fn pinned(state: PathBuf, account: u32, queue: &Path) -> Self {
        Self::Pinned {
            state,
            account,
            pin: queue.join(PIN),
            moving: Arc::default(),
        }
    }

    pub(in crate::node_enrolment) fn member(&self) -> Result<MemberState, Failure> {
        let (state, account, path, moving) = match self {
            Self::Shared { state } => {
                return MemberState::read(state)?.ok_or_else(|| local(MISSING));
            }
            Self::Pinned {
                state,
                account,
                pin,
                moving,
            } => (state, *account, pin, moving),
        };
        let _moving = moving.lock().map_err(|_| crypto_error())?;
        let pin: Pin = load(path)?.ok_or_else(|| local(UNPINNED))?;
        let claimed = MemberState::read_from(state, account)?.ok_or_else(|| local(MISSING))?;
        let (member, moved) = pin.admit(claimed)?;
        if let Some(moved) = moved {
            save(path, &moved, true)?;
            tracing::info!(
                condition = "host_executor_control_trust_moved",
                index = moved.checkpoint.position.index,
                "followed a signed control change"
            );
        }
        Ok(member)
    }
}

impl Pin {
    /// Accept the identity the daemon holds now. Only the executor's owner
    /// decides this, once per enrolment.
    pub(in crate::node_enrolment) fn accept(state: &Path, account: u32) -> Result<Self, Failure> {
        let member = MemberState::read_from(state, account)?.ok_or_else(|| local(MISSING))?;
        let (subject, _) = member.local_identity()?;
        let checkpoint = member
            .checkpoint
            .filter(|pin| pin.validates_pins(member.installation_id, &member.authorities))
            .ok_or_else(|| local("node has no verified control checkpoint"))?;
        Ok(Self {
            subject,
            checkpoint,
        })
    }

    /// Store this pin beside the queue. An existing pin that already covers
    /// the same enrolment stays, so repeating the step changes nothing.
    pub(in crate::node_enrolment) fn store(
        self,
        queue: &Path,
        state: &Path,
        account: u32,
        replace: bool,
    ) -> Result<Self, Failure> {
        let path = queue.join(PIN);
        let previous: Option<Self> = load(&path)?;
        if !replace && previous.is_some() {
            Identity::pinned(state.to_owned(), account, queue).member()?;
            return load(&path)?.ok_or_else(|| local(UNPINNED));
        }
        save(&path, &self, previous.is_some())?;
        Ok(self)
    }

    /// What the owner compares with control: the node and the fingerprints
    /// of the control certificates this host will follow.
    pub(in crate::node_enrolment) fn summary(&self) -> Result<serde_json::Value, Failure> {
        let control = self
            .checkpoint
            .authorities
            .iter()
            .map(|(node, ca)| {
                let der = STANDARD
                    .decode(ca.certificate())
                    .map_err(|_| crypto_error())?;
                let digest: String = ring::digest::digest(&ring::digest::SHA256, &der)
                    .as_ref()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                Ok((node.to_string(), format!("sha256:{digest}").into()))
            })
            .collect::<Result<serde_json::Map<_, _>, Failure>>()?;
        Ok(serde_json::json!({
            "installationId": self.subject.installation_id,
            "nodeId": self.subject.node_id,
            "incarnation": self.subject.incarnation,
            "controlCertificates": control,
        }))
    }

    /// The claimed identity with every trust field replaced by the pin, and
    /// the moved pin when signed steps lead past it.
    fn admit(&self, mut claimed: MemberState) -> Result<(MemberState, Option<Self>), Failure> {
        let (subject, _) = claimed.local_identity()?;
        if subject != self.subject || claimed.epoch != self.checkpoint.epoch {
            return Err(local(CHANGED));
        }
        let offered = claimed.checkpoint.take();
        let handoff = claimed.renewal_handoff.take();
        let moved = self.follow(offered.as_ref(), handoff.as_ref())?;
        let checkpoint = moved.as_ref().unwrap_or(&self.checkpoint).clone();
        // A running container checks these steps again from its own pin. Steps
        // that end anywhere else are only the daemon's claim.
        let renewal_handoff = handoff.filter(|path| {
            path.steps
                .last()
                .is_some_and(|step| step.checkpoint == checkpoint)
        });
        let (endpoints, authorities) = checkpoint.enrolment_material();
        let member = MemberState {
            endpoints,
            authorities,
            checkpoint: Some(checkpoint),
            renewal_handoff,
            pending_mesh_key: None,
            ..claimed
        };
        let moved = moved.map(|checkpoint| Self {
            subject,
            checkpoint,
        });
        Ok((member, moved))
    }

    fn follow(
        &self,
        offered: Option<&Checkpoint>,
        handoff: Option<&RosterHandoff>,
    ) -> Result<Option<Checkpoint>, Failure> {
        let pinned = &self.checkpoint;
        let unproven = || local(UNPROVEN);
        let offered = offered.ok_or_else(unproven)?;
        // A daemon restored from a backup can be behind. The pin stays.
        if offered == pinned || offered.position.index < pinned.position.index {
            return Ok(None);
        }
        let path = handoff.ok_or_else(unproven)?;
        let first = if path.anchor == *pinned {
            0
        } else {
            path.steps
                .iter()
                .position(|step| step.checkpoint == *pinned)
                .ok_or_else(unproven)?
                + 1
        };
        let reached = follow(pinned, &path.steps[first..]).map_err(|_| unproven())?;
        if reached != *offered {
            return Err(unproven());
        }
        Ok(Some(reached))
    }
}

#[cfg(test)]
mod tests;
