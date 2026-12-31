//! Versions can change when a machine reports, without anyone editing a resource.

use canaveral_sdk::{Call, Error, ErrorCode, types::Id};
use gpui_kit::{App, AsyncApp};
use serde_json::Value;

use super::{Session, expired};
use crate::bridge;

/// The version the person is editing, and what they saw at that version.
#[derive(Clone, Debug, PartialEq)]
pub struct Revision {
    pub(crate) number: u64,
    basis: Option<Basis>,
}

#[derive(Clone, Debug, PartialEq)]
struct Basis {
    id: Value,
    generation: Value,
    state: Value,
    manager: Value,
    drift: Value,
    spec: Value,
    snapshot_schedule: Value,
    pending_move: Value,
}

impl Basis {
    fn read(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id")?.clone(),
            generation: value.get("generation")?.clone(),
            state: value.get("state")?.clone(),
            manager: value.get("managedBy")?.clone(),
            drift: value["drift"].clone(),
            spec: value.get("spec")?.clone(),
            snapshot_schedule: value["snapshotSchedule"].clone(),
            pending_move: value["move"].clone(),
        })
    }
}

impl Revision {
    /// A version that only an exact match can stand for.
    pub(crate) fn exact(number: u64) -> Self {
        Self {
            number,
            basis: None,
        }
    }

    pub(crate) fn from_read(value: &Value) -> Option<Self> {
        Some(Self {
            number: value.get("version")?.as_u64()?,
            basis: Basis::read(value),
        })
    }

    pub(crate) fn of(number: u64, mut resource: Value, raw_spec: Option<&Value>) -> Self {
        if let Some(spec) = raw_spec {
            resource["spec"] = spec.clone();
        }
        Self {
            number,
            basis: Basis::read(&resource),
        }
    }

    pub(crate) fn same_settings(&self, other: &Self) -> bool {
        self.basis.is_some() && self.basis == other.basis
    }
}

/// Reconsider a refused write before making a new operation. The original
/// call is still what can be replayed if the answer is lost.
pub(super) struct Recheck {
    epoch: u64,
    sign_in: (Id, u64),
    basis: Basis,
    read: Call,
    write: Box<dyn Fn(u64) -> Call>,
    left: u8,
}

impl Recheck {
    pub(super) fn new(
        revision: Revision,
        read: Call,
        write: impl Fn(u64) -> Call + 'static,
        cx: &App,
    ) -> Option<Self> {
        let session = Session::global(cx);
        let session = session.read(cx);
        Some(Self {
            epoch: session.epoch()?,
            sign_in: session.confirmed_sign_in()?,
            basis: revision.basis?,
            read,
            write: Box::new(write),
            left: 2,
        })
    }

    pub(super) async fn after_refusal(
        &mut self,
        call: &Call,
        error: &Error,
        cx: &mut AsyncApp,
    ) -> Option<Call> {
        if self.left == 0
            || !matches!(error, Error::Api(_))
            || error.code() != Some(&ErrorCode::VersionConflict)
            || call.may_have_committed()
        {
            return None;
        }
        let session = cx.update(|cx| Session::global(cx));
        let current = |cx: &App| {
            let session = session.read(cx);
            session.epoch() == Some(self.epoch) && session.confirmed_sign_in() == Some(self.sign_in)
        };
        let reading =
            cx.update(|cx| current(cx).then(|| bridge::run(cx, self.read.clone().send())))?;
        let answer = match reading.await {
            Ok(answer) => answer,
            Err(error) => {
                if expired(&error) {
                    cx.update(|cx| {
                        if current(cx) {
                            session.update(cx, |session, cx| session.report(&error, cx));
                        }
                    });
                }
                return None;
            }
        };
        let revision = Revision::from_read(&answer.data)?;
        if revision.basis.as_ref() != Some(&self.basis)
            || revision.number <= call.expected_version()?
            || !cx.update(|cx| current(cx))
        {
            return None;
        }
        self.left -= 1;
        Some((self.write)(revision.number))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn another_report_closes_the_recheck_if_the_write_basis_changed() {
        let before = json!({
            "id": "test-resource",
            "version": 6,
            "generation": 2,
            "state": "desired",
            "managedBy": { "kind": "direct" },
            "spec": { "sizeBytes": 1000 },
            "move": null,
        });
        let revision = Revision::from_read(&before).unwrap();
        let mut report = before.clone();
        report["version"] = json!(7);
        report["observed"] = json!({ "sizeBytes": 1000, "attached": false });
        assert!(revision.same_settings(&Revision::from_read(&report).unwrap()));

        for (field, change) in [
            ("generation", json!(3)),
            ("managedBy", json!({ "kind": "stack", "id": "test-stack" })),
            ("state", json!("deleting")),
            ("move", json!({ "phase": "copying" })),
        ] {
            let mut changed = report.clone();
            changed[field] = change;
            assert!(
                !revision.same_settings(&Revision::from_read(&changed).unwrap()),
                "{field} is part of the write basis"
            );
        }
    }
}
