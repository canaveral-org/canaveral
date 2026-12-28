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
use tokio::time::{sleep, Instant};
use uuid::Uuid;

/// How long to stay between two reads.
const PAUSE: Duration = Duration::from_secs(1);

#[derive(Args, Clone, Copy, Debug, Default)]
pub(super) struct Wait {
    /// Stay until the service is as asked, and say what it waits for.
    #[arg(long)]
    pub wait: bool,
    /// Stop waiting after this many seconds. The change itself stays.
    #[arg(long, requires = "wait", value_name = "SECONDS", default_value_t = 300)]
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
        let aloud = std::io::stderr().is_terminal();
        let mut said = String::new();
        loop {
            let read = GetServiceOptions { output: None };
            let now = match api
                .send(api.client.get_service(org, project, id, read))
                .await
            {
                Ok(service) => {
                    validate_resource(&service, "service")?;
                    if reached(&service, goal) {
                        return Ok(Some(service));
                    }
                    progress(&service)
                }
                Err(Failure::Api(refusal)) if refusal.status == 404 => {
                    return match goal {
                        Goal::Gone => Ok(None),
                        Goal::Settled { .. } => Err(Failure::Unsettled(
                            "The change was made, but someone deleted the service while this \
                             command waited for it."
                                .into(),
                        )),
                    };
                }
                // The change was made, so a control that restarts is no reason
                // to give up. Losing access is.
                Err(Failure::Network) => "no answer from the cluster, trying again".into(),
                Err(Failure::Api(refusal)) if refusal.status == 429 || refusal.status >= 500 => {
                    "the cluster can't answer now, trying again".into()
                }
                Err(failure) => return Err(failure),
            };
            if now != said {
                if aloud {
                    eprintln!("{now}");
                }
                said = now;
            }
            if Instant::now() + PAUSE > end {
                return Err(Failure::Unsettled(format!(
                    "The change was made, but it is not finished after {} seconds: {said}. \
                     Canaveral goes on with it. Look again with: canaveral service show {id}",
                    self.timeout
                )));
            }
            sleep(PAUSE).await;
        }
    }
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
        fake.reply("getService", FakeResponse::problem(503, "unavailable"));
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

        // Losing access ends it at once.
        fake.reply("getService", FakeResponse::problem(401, "unauthenticated"));
        let failure = wait(60).until(&api, id, id, id, goal).await.unwrap_err();
        assert_eq!(failure.exit_code(), 3);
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
