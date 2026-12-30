//! Ephemeral environments as a person drives them: requests and leases in a
//! project, the policies and ceiling that bound them, and the queue.

use super::{
    decode_known,
    permanent::read_spec,
    render::{self, Cell, Listing, Tone},
    resources::Page,
    Api, Failure, Refusal,
};
use canaveral_sdk::{
    types::{EphemeralGeneration, EphemeralPolicy, EphemeralSubmit},
    Body,
};
use clap::Subcommand;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use uuid::Uuid;

// `canaveral environment --organisation O --project P ...`
#[derive(Subcommand)]
pub(super) enum Environment {
    /// Submit a request from a JSON file in the EphemeralSubmit shape.
    Request {
        id: Uuid,
        #[arg(long)]
        spec: PathBuf,
    },
    Run(super::run::Run),
    List(Page),
    Show {
        id: Uuid,
    },
    /// Explain where the request would be placed, or why it waits.
    Explain {
        id: Uuid,
    },
    /// Extend a granted lease.
    Renew {
        id: Uuid,
        #[arg(long)]
        generation: u64,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=86400))]
        ttl_seconds: u32,
    },
    /// Give a granted lease back.
    Release {
        id: Uuid,
        #[arg(long)]
        generation: u64,
    },
    /// Stop an environment and its programs. Keep its files for another start.
    Pause {
        id: Uuid,
        /// The current generation when left out.
        #[arg(long)]
        generation: Option<u64>,
    },
    /// Boot a paused environment with its files. Start any programs again.
    Resume {
        id: Uuid,
        /// The current generation when left out.
        #[arg(long)]
        generation: Option<u64>,
    },
    /// Withdraw a request that is still waiting.
    Cancel {
        id: Uuid,
        #[arg(long)]
        generation: u64,
    },
    /// Read the project's ephemeral policy.
    Policy,
    /// Replace the project's ephemeral policy from a JSON file.
    SetPolicy {
        #[arg(long)]
        spec: PathBuf,
    },
}

// `canaveral org policy, set-policy, ceiling and set-ceiling`
#[derive(Subcommand)]
pub(super) enum OrgPolicy {
    /// Read the organisation's ephemeral policy.
    Policy { id: Uuid },
    /// Replace the organisation's ephemeral policy from a JSON file.
    SetPolicy {
        id: Uuid,
        #[arg(long)]
        spec: PathBuf,
    },
    /// Read the ceiling an operator set on the organisation.
    Ceiling { id: Uuid },
    /// Replace the organisation's ceiling from a JSON file, as an operator.
    SetCeiling {
        id: Uuid,
        #[arg(long)]
        spec: PathBuf,
    },
}

fn policy(path: &Path) -> Result<Body<EphemeralPolicy>, Failure> {
    let value = read_spec(path)?;
    decode_known::<EphemeralPolicy>(&value).ok_or(Failure::Api(Refusal::invalid_request()))?;
    Ok(Body::raw(value))
}

/// The state of a request, with any problem on its lease.
fn state(request: &Value) -> String {
    let state = render::words(&request["state"]);
    let lease = &request["lease"];
    let mut problems = Vec::new();
    if lease["silentSince"].is_u64() {
        problems.push("machine silent".into());
    } else if request["state"] == "destroyed" && lease["fenced"] == true {
        problems.push("machine gone".into());
    }
    if let Some(problem) = lease.get("pauseProblem") {
        problems.push(render::words(problem));
    }
    if request["state"] == "paused" && request["spec"]["kind"] == "linux_sandbox" {
        problems.push("programs stopped, restart them after resume".into());
    }
    if problems.is_empty() {
        state
    } else {
        format!("{state} ({})", problems.join(", "))
    }
}

static ENVIRONMENTS: Listing = Listing {
    columns: &[
        ("KIND", |request| {
            Cell::new(render::words(&request["spec"]["kind"]))
        }),
        ("STATE", |request| {
            let tone = match request["state"].as_str() {
                Some("ready") => Tone::Good,
                Some("waiting" | "admitted" | "preemption_notice" | "pausing" | "resuming") => {
                    Tone::Waiting
                }
                Some("refused" | "deadline_passed" | "preempted") => Tone::Bad,
                _ => Tone::Plain,
            };
            let problem = request["lease"].get("pauseProblem").is_some()
                || render::lost_environment(request).is_some();
            Cell::toned(state(request), if problem { Tone::Bad } else { tone })
        }),
        ("IMAGE", |request| Cell::of(&request["spec"]["image"])),
        ("ENDS", |request| match render::wipe(request) {
            Some((text, true)) => Cell::toned(text, Tone::Bad),
            Some((text, false)) => Cell::new(text),
            None => Cell::new(render::when(&request["lease"]["deadline"])),
        }),
        ("GENERATION", |request| Cell::of(&request["generation"])),
        ("ID", |request| Cell::of(&request["id"])),
    ],
    empty: "No environments in this project.",
};

impl Environment {
    pub(super) fn listing(&self) -> Option<&'static Listing> {
        matches!(self, Self::List(_)).then_some(&ENVIRONMENTS)
    }

    /// The answer to print, unless the command wrote its own output.
    pub(super) async fn run(
        self,
        api: &Api,
        org: Uuid,
        project: Uuid,
    ) -> Result<Option<Value>, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Run(run) => return run.run(api, org, project).await.map(|()| None),
            Self::Request { id, spec } => {
                let value = read_spec(&spec)?;
                decode_known::<EphemeralSubmit>(&value)
                    .ok_or(Failure::Api(Refusal::invalid_request()))?;
                client
                    .submit_ephemeral(org, project, id, Body::raw(value))
                    .untyped()
            }
            Self::List(page) => client.list_ephemeral(org, project, page.into()).untyped(),
            Self::Show { id } => client.get_ephemeral(org, project, id).untyped(),
            Self::Explain { id } => client.explain_ephemeral(org, project, id).untyped(),
            Self::Renew {
                id,
                generation,
                ttl_seconds,
            } => {
                let body = json!({"generation": generation, "ttlSeconds": ttl_seconds});
                client
                    .renew_ephemeral(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::Release { id, generation } => {
                let body = json!({ "generation": generation });
                client
                    .release_ephemeral(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::Pause { id, generation } => {
                let body = generation_of(api, (org, project, id), generation).await?;
                client.pause_ephemeral(org, project, id, body).untyped()
            }
            Self::Resume { id, generation } => {
                let body = generation_of(api, (org, project, id), generation).await?;
                client.resume_ephemeral(org, project, id, body).untyped()
            }
            Self::Cancel { id, generation } => {
                let body = json!({ "generation": generation });
                client
                    .cancel_ephemeral(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::Policy => client.get_project_ephemeral_policy(org, project).untyped(),
            Self::SetPolicy { spec } => client
                .set_project_ephemeral_policy(org, project, policy(&spec)?)
                .untyped(),
        };
        api.send(call).await.map(Some)
    }
}

/// The body that names `generation`, or else the request's current one.
async fn generation_of(
    api: &Api,
    (org, project, id): (Uuid, Uuid, Uuid),
    generation: Option<u64>,
) -> Result<Body<EphemeralGeneration>, Failure> {
    let generation = match generation {
        Some(generation) => json!(generation),
        None => {
            let read = api.client.get_ephemeral(org, project, id).untyped();
            api.send(read).await?["generation"].clone()
        }
    };
    Ok(Body::raw(json!({ "generation": generation })))
}

impl OrgPolicy {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Policy { id } => client.get_organisation_ephemeral_policy(id).untyped(),
            Self::SetPolicy { id, spec } => client
                .set_organisation_ephemeral_policy(id, policy(&spec)?)
                .untyped(),
            Self::Ceiling { id } => client.get_organisation_ephemeral_ceiling(id).untyped(),
            Self::SetCeiling { id, spec } => client
                .set_organisation_ephemeral_ceiling(id, policy(&spec)?)
                .untyped(),
        };
        api.send(call).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_list_says_its_machine_is_silent_or_gone() {
        assert_eq!(
            state(&json!({"state": "ready", "lease": {"silentSince": 1}})),
            "ready (machine silent)"
        );
        assert_eq!(
            state(&json!({"state": "destroyed", "lease": {"fenced": true}})),
            "destroyed (machine gone)"
        );
    }

    #[test]
    fn a_paused_environment_that_did_not_start_says_why() {
        assert_eq!(
            state(&json!({"state": "waiting", "lease": null})),
            "waiting"
        );
        let mut request = json!({"state": "paused", "lease": {"keptUntil": 9}});
        assert_eq!(state(&request), "paused");
        request["lease"]["pauseProblem"] = json!("files_missing");
        assert_eq!(state(&request), "paused (files missing)");
        let sandbox = json!({"state": "paused", "spec": {"kind": "linux_sandbox"}});
        assert_eq!(
            state(&sandbox),
            "paused (programs stopped, restart them after resume)"
        );
    }
}
