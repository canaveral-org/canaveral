//! `--wait`: stay until a service is what a change asked for, and say on the
//! way what it still waits for.

use super::{
    permanent::{copies, status, validate_resource},
    render::{self, Cell},
    Api, Failure,
};
use canaveral_sdk::GetServiceOptions;
use clap::Args;
use serde_json::Value;
use std::{io::IsTerminal, time::Duration};
use tokio::time::{sleep, timeout_at, Instant};
use uuid::Uuid;

/// How long to stay between two reads.
const PAUSE: Duration = Duration::from_secs(1);

#[derive(Args, Clone, Copy, Debug, Default)]
pub(super) struct Wait {
    /// Stay until the service is as asked, and say what it waits for.
    #[arg(long)]
    pub wait: bool,
    /// Stop waiting after this many seconds. The change itself stays.
    #[arg(long, requires = "wait", value_name = "SECONDS", default_value_t = 300,
        value_parser = clap::value_parser!(u64).range(1..=604_800))]
    pub timeout: u64,
}

/// What ends the wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Goal {
    /// This version runs with every copy ready, or is stopped if it says so.
    Settled { version: u64 },
    /// The service is gone.
    Gone,
}

impl Wait {
    /// The service when it got there, or nothing when it is gone.
    pub(super) async fn until(
        self,
        api: &Api,
        org: Uuid,
        project: Uuid,
        id: Uuid,
        goal: Goal,
    ) -> Result<Option<Value>, Failure> {
        // The operation is over. These reads are not part of it.
        let api = Api {
            operation_id: None,
            ..api.clone()
        };
        let end = Instant::now() + Duration::from_secs(self.timeout);
        let expired = |last: &str| Failure::Unsettled {
            id,
            message: format!(
                "The change was made, but it is not finished after {} seconds: {last}. \
                 Canaveral goes on with it. Look again with: canaveral service show {id}",
                self.timeout
            ),
            cause: None,
        };
        let aloud = api.person && std::io::stderr().is_terminal();
        let mut said = String::new();
        loop {
            let read = GetServiceOptions { output: None };
            let result = timeout_at(
                end,
                api.send(api.client.get_service(org, project, id, read)),
            )
            .await
            .map_err(|_| {
                expired(if said.is_empty() {
                    "no answer from the cluster"
                } else {
                    &said
                })
            })?;
            let now = match result {
                Ok(service) => {
                    if validate_resource(&service, "service").is_err() {
                        let cause = "this version can't read the answer of the cluster";
                        return Err(lost_sight(id, crate::local(cause)));
                    }
                    let seen = without_drift(&service);
                    if reached(&seen, goal) {
                        return Ok(Some(service));
                    }
                    progress(&seen)
                }
                Err(Failure::Api(refusal)) if refusal.status == 404 => {
                    return match goal {
                        Goal::Gone => Ok(None),
                        Goal::Settled { .. } => Err(Failure::Unsettled {
                            id,
                            message: format!(
                                "The change was made, but someone deleted the service {id} while \
                                 this command waited for it."
                            ),
                            cause: None,
                        }),
                    };
                }
                // The change was made, so a control that restarts is no reason
                // to give up. Losing access is.
                Err(Failure::Network) => "no answer from the cluster, trying again".into(),
                Err(Failure::Api(refusal)) if refusal.status == 429 || refusal.status >= 500 => {
                    "the cluster can't answer now, trying again".into()
                }
                Err(failure) => return Err(lost_sight(id, failure)),
            };
            if now != said {
                if aloud {
                    eprintln!("{now}");
                }
                said = now;
            }
            if Instant::now() + PAUSE > end {
                return Err(expired(&said));
            }
            sleep(PAUSE).await;
        }
    }
}

/// The wait can't go on, but the change was made: a refusal alone would read as
/// if it was not.
pub(super) fn lost_sight(id: Uuid, cause: Failure) -> Failure {
    Failure::Unsettled {
        id,
        message: format!(
            "The change was made, but this command can't see if it is finished: {cause}. Look \
             again with: canaveral service show {id}"
        ),
        cause: Some(Box::new(cause)),
    }
}

/// A service that a person changed beside its stack keeps that condition until
/// the stack is applied again. It says nothing about the copies.
fn without_drift(service: &Value) -> Value {
    let mut service = service.clone();
    if let Some(conditions) = service["conditions"].as_array_mut() {
        conditions.retain(|condition| condition["type"] != "management_drift");
    }
    service
}

fn reached(service: &Value, goal: Goal) -> bool {
    let Goal::Settled { version } = goal else {
        return false;
    };
    let status = status(service);
    service["version"].as_u64() >= Some(version)
        && (status == super::permanent::ready_cell() || status == Cell::new("stopped"))
}

fn progress(service: &Value) -> String {
    let name = render::safe(service["spec"]["name"].as_str().unwrap_or("service"));
    let status = status(service);
    match copies(service) {
        (_, 0) => format!("{name}: {}", status.text()),
        (ready, wanted) => format!("{name}: {ready} of {wanted} ready, {}", status.text()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::permanent::{Command, Kind};
    use canaveral_sdk::testing::{FakeApi, FakeResponse};
    use serde_json::json;

    fn service(version: u64, ready: bool, stopped: bool) -> Value {
        let state = if ready { "ready" } else { "starting" };
        let id = Uuid::from_u128(1);
        let mut service = json!({"id": id, "project": {"organisationId": id, "projectId": id},
            "state": "desired", "managedBy": {"kind": "direct"}, "drift": null,
            "spec": {"schemaVersion": 1, "name": "web", "workload": {"kind": "service", "config": {
                "architecture": "aarch64", "replicas": 1, "containers": [{"name": "web",
                "image": {"id": id}, "resources": {"cpuMillicores": 0, "memoryBytes": 0,
                    "diskBytes": 0, "gpuMemoryBytes": 0}, "ports": [], "healthCheck": null,
                "restartPolicy": "always", "volumes": [], "secrets": []}]}}}});
        service["version"] = json!(version);
        service["generation"] = json!(version);
        service["observed"] = json!([{"replica": 0, "generation": version, "permitId": 1,
            "sequence": 1, "state": state, "exits": 0, "restarts": 0, "stopEvidence": null}]);
        service["conditions"] = json!([]);
        if stopped {
            service["spec"]["workload"]["config"]["stopped"] = json!(true);
            service["conditions"] = json!([{"type": "stopped", "reason": "stopped_on_request"}]);
        }
        service
    }

    fn wait(timeout: u64) -> Wait {
        Wait {
            wait: true,
            timeout,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_retry_respects_the_service_wait_deadline() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = crate::cli::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        fake.reply("getService", FakeResponse::problem(503, "unavailable"));
        fake.hang("getService");
        let started = Instant::now();
        let failure = wait(1)
            .until(&api, id, id, id, Goal::Settled { version: 2 })
            .await
            .unwrap_err();
        assert_eq!(started.elapsed(), Duration::from_secs(1));
        assert_eq!(fake.requests().len(), 2);
        assert_eq!(failure.json()["code"], "wait_ended");
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_ends_when_the_asked_version_is_ready_or_says_what_is_missing() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = crate::cli::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        let goal = Goal::Settled { version: 2 };
        let answer = |body: Value| fake.reply("getService", FakeResponse::new(200, body));

        // The version before it is ready, which is not what was asked. A
        // control that restarts on the way does not end the wait.
        answer(service(1, true, false));
        fake.reply(
            "getService",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        fake.disconnect("getService");
        answer(service(2, false, false));
        answer(service(2, true, false));
        let shown = wait(60).until(&api, id, id, id, goal).await.unwrap();
        assert_eq!(shown, Some(service(2, true, false)));
        assert_eq!(fake.requests().len(), 5);

        // A service that should be stopped is there when it is stopped.
        answer(service(3, true, true));
        assert!(wait(60).until(&api, id, id, id, goal).await.is_ok());

        // In time it says what is missing, and that the change was made.
        for _ in 0..3 {
            answer(service(2, false, false));
        }
        let failure = wait(2).until(&api, id, id, id, goal).await.unwrap_err();
        assert_eq!(failure.exit_code(), 10);
        assert_eq!(failure.json()["code"], "wait_ended");
        let text = failure.to_string();
        assert!(text.contains("The change was made") && text.contains("0 of 1 ready, starting"));

        // Losing access ends it at once, and so does an answer that cannot be
        // read. Neither may look as if nothing was changed.
        fake.reply("getService", FakeResponse::problem(401, "unauthenticated"));
        let failure = wait(60).until(&api, id, id, id, goal).await.unwrap_err();
        assert_eq!(failure.json()["cause"]["code"], "unauthenticated");
        let before = fake.requests().len();
        answer(json!({"id": id}));
        let unread = wait(60).until(&api, id, id, id, goal).await.unwrap_err();
        assert_eq!(fake.requests().len(), before + 1);
        for failure in [failure, unread] {
            assert_eq!(failure.exit_code(), 10);
            assert_eq!(failure.json()["resourceId"], json!(id));
            let text = failure.to_string();
            assert!(text.contains("The change was made") && text.contains(&id.to_string()));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_beside_the_stack_does_not_hold_up_the_wait() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = crate::cli::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        let drifted = |ready| {
            let mut service = service(2, ready, false);
            service["managedBy"] = json!({"kind": "stack", "id": id});
            service["drift"] = json!({"kind": "direct"});
            service["conditions"] =
                json!([{"type": "management_drift", "reason": "manager_changed"}]);
            service
        };
        for ready in [false, true] {
            fake.reply("getService", FakeResponse::new(200, drifted(ready)));
        }
        let goal = Goal::Settled { version: 2 };
        let shown = wait(60).until(&api, id, id, id, goal).await.unwrap();
        assert_eq!(shown, Some(drifted(true)));
        assert_eq!(fake.requests().len(), 2);
    }

    #[test]
    fn a_timeout_is_a_week_at_most() {
        use clap::Parser;
        for (seconds, taken) in [
            ("1", true),
            ("604800", true),
            ("0", false),
            ("604801", false),
            ("18446744073709551615", false),
        ] {
            let id = Uuid::from_u128(1).to_string();
            let words = ["canaveral", "service", "delete", &id, "--wait", "--timeout"];
            let words = words.into_iter().chain([seconds]);
            let parsed = crate::cli::Args::try_parse_from(words);
            assert_eq!(parsed.is_ok(), taken, "{seconds}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_deletion_is_over_when_the_service_is_gone() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = crate::cli::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        let mut deleting = service(4, true, false);
        deleting["state"] = json!("deleting");
        fake.reply(
            "getService",
            FakeResponse::new(200, service(3, true, false)),
        );
        // The API may answer a change with the new version alone.
        fake.reply(
            "deleteService",
            FakeResponse::new(200, json!({"version": 4})),
        );
        fake.reply("getService", FakeResponse::new(200, deleting.clone()));
        fake.reply("getService", FakeResponse::problem(404, "not_found"));
        let delete = Command::Delete {
            id: id.to_string().parse().unwrap(),
            version: None,
            wait: wait(60),
        };
        let shown = delete.run(&api, id, id, Kind::Service).await.unwrap();
        assert_eq!(shown, json!({"id": id, "state": "deleted"}));
        // The version was looked up, because none was given.
        let sent = fake.requests();
        assert_eq!(sent[1].operation, "deleteService");
        assert_eq!(sent[1].expected_version, Some(3));
        assert_eq!(sent.len(), 4);
    }
}
