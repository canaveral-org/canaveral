use super::{Api, Failure};
use canaveral_sdk::Body;
use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};
use uuid::Uuid;

/// An own image is never edited, so it keeps its first version.
const ONLY_VERSION: u64 = 1;

#[derive(Subcommand)]
pub(super) enum Command {
    /// List the systems a VM can start from, and the VMs that use them.
    List,
    /// Add an image of your own by its address and checksum.
    ///
    /// Nothing is downloaded until a node needs the image. A node refuses a
    /// file with another checksum, and an address that is not on the public
    /// internet. Everybody who can list the project's VMs sees the address.
    Add {
        /// The name people see in the list.
        name: String,
        /// The https address of the file.
        #[arg(long)]
        from: String,
        /// sha256: or sha512: and the checksum of the file at the address.
        #[arg(long)]
        checksum: String,
        #[arg(long, value_enum)]
        architecture: Architecture,
        #[arg(long, value_enum)]
        format: Format,
        /// The exact size of the file in bytes, when you know it.
        #[arg(long)]
        size: Option<u64>,
        #[arg(long)]
        id: Option<Uuid>,
    },
    /// Remove an image of your own that no VM starts from.
    Remove { id: Uuid },
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Architecture {
    #[value(alias = "arm64")]
    Aarch64,
    #[value(name = "x86_64", alias = "amd64")]
    X86_64,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Format {
    Raw,
    Qcow2,
}

impl Command {
    pub(super) async fn run(
        self,
        api: &Api,
        organisation: Uuid,
        project: Uuid,
    ) -> Result<Value, Failure> {
        let client = &api.client;
        match self {
            Self::List => {
                api.send(client.list_system_images(organisation, project).untyped())
                    .await
            }
            Self::Add {
                name,
                from,
                checksum,
                architecture,
                format,
                size,
                id,
            } => {
                // Without --id the image takes the operation's ID, so a repeat
                // with --operation-id names the same image.
                let operation = api.operation_id.unwrap_or_else(Uuid::new_v4);
                let mut body = json!({
                    "name": name,
                    "architecture": match architecture {
                        Architecture::Aarch64 => "aarch64",
                        Architecture::X86_64 => "x86_64",
                    },
                    "source": from,
                    "checksum": checksum,
                    "format": match format {
                        Format::Raw => "raw",
                        Format::Qcow2 => "qcow2",
                    },
                });
                if let Some(size) = size {
                    body["downloadBytes"] = size.into();
                }
                let id = id.unwrap_or(operation);
                let call = client
                    .add_system_image(organisation, project, id, Body::raw(body))
                    .operation_id(operation);
                api.send(call).await
            }
            Self::Remove { id } => {
                api.send(client.remove_system_image(organisation, project, id, ONLY_VERSION))
                    .await
            }
        }
    }
}
