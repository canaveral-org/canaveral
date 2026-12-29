use super::{resources::Page, Api, Failure};
use canaveral_sdk::{Body, LookUpModelOptions};
use clap::Subcommand;
use serde_json::{json, Value};
use uuid::Uuid;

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
    /// Download chosen files of a model to chosen nodes.
    Add {
        id: Uuid,
        /// The published name on huggingface.co, as owner/name.
        repository: String,
        /// The full 40-character commit.
        #[arg(long)]
        revision: String,
        /// The licence that the look-up showed, or "none".
        #[arg(long)]
        license: String,
        #[arg(long = "file", required = true)]
        files: Vec<String>,
        #[arg(long = "node", required = true)]
        nodes: Vec<Uuid>,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    /// Choose the nodes that hold the model. The others delete it.
    SetNodes {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long = "node", required = true)]
        nodes: Vec<Uuid>,
    },
    /// Give a project an address that answers with the model, for any client of
    /// the OpenAI API.
    Serve(super::serve::Serve),
    /// Delete the model from every node.
    Remove {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

impl Command {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::LookUp {
                repository,
                revision,
            } => return look_up(api, repository, revision).await,
            Self::Add {
                id,
                repository,
                revision,
                license,
                files,
                nodes,
            } => {
                let listing = look_up(api, repository, revision).await?;
                let body = chosen(listing, &license, &files, &nodes).map_err(crate::local)?;
                client.add_model(id, Body::raw(body)).untyped()
            }
            Self::List(page) => client.list_models(page.into()).untyped(),
            Self::Show { id } => client.get_model(id).untyped(),
            Self::SetNodes { id, version, nodes } => client
                .set_model_nodes(id, version, Body::raw(json!({"nodes": nodes})))
                .untyped(),
            Self::Serve(serve) => return serve.run(api).await,
            Self::Remove { id, version } => client.remove_model(id, version).untyped(),
        };
        api.send(call).await
    }
}

async fn look_up(api: &Api, repository: String, revision: String) -> Result<Value, Failure> {
    let options = LookUpModelOptions {
        repository,
        revision,
    };
    api.send(api.client.look_up_model(options)).await
}

/// Only what the publisher lists now can be added, and only under the licence
/// the caller has seen.
fn chosen(
    listing: Value,
    license: &str,
    files: &[String],
    nodes: &[Uuid],
) -> Result<Value, &'static str> {
    if listing["license"].as_str().unwrap_or("none") != license {
        return Err("the licence differs from what the look-up shows");
    }
    let listed = listing["files"].as_array().map_or(&[][..], Vec::as_slice);
    let wanted: Vec<_> = listed
        .iter()
        .filter(|file| files.iter().any(|path| file["path"] == path.as_str()))
        .collect();
    if wanted.len() != files.len() {
        return Err("a file is not listed for this revision, or is named twice");
    }
    Ok(json!({
        "repository": listing["repository"],
        "revision": listing["revision"],
        "license": listing["license"],
        "files": wanted,
        "nodes": nodes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_files_under_the_seen_licence_are_added() {
        let listing = json!({
            "repository": "example/tiny", "revision": "0", "license": null, "needsAccount": false,
            "files": [{"path": "a.gguf"}, {"path": "b.gguf"}],
        });
        let add = |license, files: &[&str]| {
            let files: Vec<_> = files.iter().map(|file| (*file).to_owned()).collect();
            chosen(listing.clone(), license, &files, &[Uuid::nil()])
        };
        assert_eq!(
            add("none", &["b.gguf"]).unwrap(),
            json!({
                "repository": "example/tiny", "revision": "0", "license": null,
                "files": [{"path": "b.gguf"}], "nodes": [Uuid::nil()],
            })
        );
        for (license, files) in [
            ("mit", &["b.gguf"][..]),
            ("none", &["c.gguf"]),
            ("none", &["a.gguf", "a.gguf"]),
        ] {
            assert!(add(license, files).is_err(), "{license} {files:?}");
        }
    }
}
