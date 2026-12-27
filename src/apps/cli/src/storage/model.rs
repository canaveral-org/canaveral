use super::{Api, Failure};
use canaveral_sdk::types::LookUpModelOptions;
use clap::Subcommand;
use serde_json::Value;

#[derive(Subcommand)]
pub(super) enum Command {
    /// Show a model's licence and files. Nothing is downloaded.
    LookUp {
        /// The published name on huggingface.co, as owner/name.
        repository: String,
        /// The full 40-character commit.
        #[arg(long)]
        revision: String,
    },
}

impl Command {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let Self::LookUp {
            repository,
            revision,
        } = self;
        let options = LookUpModelOptions {
            repository,
            revision,
        };
        api.send(api.client.look_up_model(options)).await
    }
}
