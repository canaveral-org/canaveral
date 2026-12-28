use super::{Api, Failure};
use clap::Subcommand;
use serde_json::Value;
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Command {
    /// List the systems a VM can start from, and the VMs that use them.
    List,
}

impl Command {
    pub(super) async fn run(
        self,
        api: &Api,
        organisation: Uuid,
        project: Uuid,
    ) -> Result<Value, Failure> {
        let Self::List = self;
        api.send(
            api.client
                .list_system_images(organisation, project)
                .untyped(),
        )
        .await
    }
}
