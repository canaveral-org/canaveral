use super::{context::Place, Api, Failure};
use canaveral_sdk::{GetNodeMetricsOptions, GetServiceMetricsOptions, ListNodeMetricsOptions};
use clap::{Args, Subcommand};
use serde_json::Value;
use uuid::Uuid;

#[derive(Args)]
pub(super) struct Usage {
    #[command(flatten)]
    points: Points,
    #[command(subcommand)]
    of: Option<Of>,
}

#[derive(Args)]
struct Points {
    /// Also show the last hour, with one point for every 10 or 60 seconds.
    #[arg(long, value_parser = ["10", "60"])]
    step: Option<String>,
    /// Only show points that start at or after this Unix time.
    #[arg(long, requires = "step")]
    since: Option<u64>,
}

/// Leave this out to show every machine.
#[derive(Subcommand)]
enum Of {
    /// One machine
    Node {
        node_id: Uuid,
        #[command(flatten)]
        points: Points,
    },
    /// Each copy of a service
    Service {
        id: Uuid,
        #[command(flatten)]
        place: Place,
        #[command(flatten)]
        points: Points,
    },
}

impl Points {
    fn split(self) -> (Option<u16>, Option<u64>) {
        let step = self.step.map(|step| step.parse().expect("a listed step"));
        (step, self.since)
    }
}

impl Usage {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        match self.of {
            None => {
                let (step, since) = self.points.split();
                api.send(
                    api.client
                        .list_node_metrics(ListNodeMetricsOptions { step, since }),
                )
                .await
            }
            Some(Of::Node { node_id, points }) => {
                let (step, since) = points.split();
                api.send(
                    api.client
                        .get_node_metrics(node_id, GetNodeMetricsOptions { step, since }),
                )
                .await
            }
            Some(Of::Service {
                id,
                place,
                points,
            }) => {
                let scope = place.resolve(api).await?;
                let (step, since) = points.split();
                let options = GetServiceMetricsOptions { step, since };
                api.send(
                    api.client
                        .get_service_metrics(scope.organisation, scope.project, id, options),
                )
                .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::cli::Args;
    use clap::Parser;

    #[test]
    fn usage_reads_machines_one_machine_or_a_service() {
        let id = "00000000-0000-4000-8000-000000000001";
        let accepted = |words: &[&str]| {
            Args::try_parse_from(["canaveral", "usage"].iter().chain(words)).is_ok()
        };
        assert!(accepted(&[]));
        assert!(accepted(&["--step", "60"]));
        assert!(accepted(&[
            "node",
            id,
            "--step",
            "10",
            "--since",
            "1798400000"
        ]));
        assert!(accepted(&[
            "service",
            id,
            "--organisation",
            id,
            "--project",
            id
        ]));
        // The remembered project stands in for one that isn't named.
        assert!(accepted(&["service", id]));
        // A machine needs to be named, and only two steps exist.
        assert!(!accepted(&["node"]));
        assert!(!accepted(&["--step", "30"]));
        assert!(!accepted(&["--since", "1798400000"]));
    }
}
