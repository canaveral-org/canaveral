//! `model serve`: a project's service that answers with a model of this
//! installation. It is an ordinary service, so everything that works on a
//! service works on it: show, logs, stop, edit and delete.

use super::{Api, Failure};
use crate::local;
use canaveral_sdk::{
    Body,
    types::{ModelResource, ModelSpec, SecretResource},
};
use clap::Args;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

/// The llama.cpp server b13741, for both architectures. Its containers never
/// change by themselves: a newer one arrives with a newer Canaveral.
const ENGINE: (&str, &str, &str) = (
    "ghcr.io",
    "ggml-org/llama.cpp",
    "sha256:f4f011fbe563d864a1cac994d9f12962c58ce6b2cc62eaf75da758a85e2fb6b2",
);
const PORT: u16 = 8080;
/// How much text the running conversations can hold together, in the model's
/// own units. One of them may use it all.
const CONTEXT: u32 = 8192;
const GIB: u64 = 1 << 30;

#[derive(Args)]
pub(super) struct Serve {
    /// The model, as `model list` shows its ID.
    model: Uuid,
    #[arg(long)]
    organisation: Uuid,
    /// Only containers of this project can use the endpoint.
    #[arg(long)]
    project: Uuid,
    /// The name the project's containers call, such as chat for
    /// http://chat.cvl:8080/v1.
    #[arg(long)]
    name: String,
    /// A secret of the project that holds an API key. Repeat to give each app
    /// a key of its own.
    #[arg(long = "key", required = true)]
    keys: Vec<Uuid>,
    /// The new service's ID.
    #[arg(long)]
    id: Option<Uuid>,
    /// The file to start with, when the model has more than one.
    #[arg(long)]
    file: Option<String>,
    /// aarch64 or x86_64. Needed only when machines of both have the model.
    #[arg(long)]
    arch: Option<String>,
    /// Memory in MiB. Without it, the size of the file it starts with and room to
    /// work.
    #[arg(long)]
    memory: Option<u32>,
    /// CPU in thousandths of a core. More answers faster.
    #[arg(long, default_value_t = 2000, value_parser = clap::value_parser!(u32).range(1..))]
    cpu: u32,
}

impl Serve {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let model: ModelResource = read(api.send(api.client.get_model(self.model)).await?)?;
        if model.removing {
            return Err(local("this model is being removed"));
        }
        let architecture = match &self.arch {
            Some(architecture) => architecture.clone(),
            None => self.architecture(api, &model).await?,
        };
        let mut keys = Vec::new();
        for id in &self.keys {
            let call = api.client.get_secret(self.organisation, self.project, *id);
            let secret: SecretResource = read(api.send(call).await?)?;
            keys.push((*id, secret.name));
        }
        let spec = self.spec(&model.spec, &architecture, &keys)?;
        // Without --id the service takes the operation's ID, so a repeat with
        // --operation-id names the same service.
        let operation = api.operation_id.unwrap_or_else(Uuid::new_v4);
        let call = api
            .client
            .create_service(
                self.organisation,
                self.project,
                self.id.unwrap_or(operation),
                Body::raw(json!({"spec": spec})),
            )
            .operation_id(operation);
        let service = api.send(call).await?;
        eprintln!(
            "Containers of this project reach it at http://{}.cvl:{PORT}/v1 once the model is \
             loaded. The API key is the value of the secret {}.",
            self.name, keys[0].1
        );
        Ok(service)
    }

    /// The architecture of the machines that hold the model or will.
    async fn architecture(&self, api: &Api, model: &ModelResource) -> Result<String, Failure> {
        let mut found = BTreeSet::new();
        for copy in model.copies.iter().filter(|copy| !copy.removing) {
            let node = api.send(api.client.get_node(copy.node_id)).await?;
            let architecture = node["inventory"]["architecture"].as_str();
            found.insert(architecture.ok_or(Failure::Network)?.to_owned());
        }
        only(found)
    }

    fn spec(
        &self,
        model: &ModelSpec,
        architecture: &str,
        keys: &[(Uuid, String)],
    ) -> Result<Value, Failure> {
        let file = first_file(model, self.file.as_deref())?;
        let (registry, repository, digest) = ENGINE;
        let mut args = vec![
            "--model".to_owned(),
            format!("/run/model/{file}"),
            "--alias".into(),
            model.repository.clone(),
            "--ctx-size".into(),
            CONTEXT.to_string(),
            // Without these the engine starts a thread for every core of the
            // machine, also those the service may not use.
            "--threads".into(),
            self.cpu.div_ceil(1000).to_string(),
            "--threads-http".into(),
            "8".into(),
            "--offline".into(),
            "--no-ui".into(),
            // Without a key the engine answers everyone, and it takes no key from
            // a secret that is only a comment or an empty line. No request can
            // send a line break, so this one keeps the check on.
            "--api-key".into(),
            "\n".into(),
        ];
        // Every file adds its keys, although the engine warns otherwise.
        for (_, name) in keys {
            args.push("--api-key-file".into());
            args.push(format!("/run/secrets/{name}"));
        }
        Ok(json!({
            "schemaVersion": 1,
            "name": self.name,
            "workload": {"kind": "service", "config": {
                "architecture": architecture,
                "replicas": 1,
                "containers": [{
                    "name": "engine",
                    "image": {"registry": registry, "repository": repository, "digest": digest},
                    "resources": {
                        "cpuMillicores": self.cpu,
                        "memoryBytes": self.memory.map_or_else(|| memory(model, file), |mib| u64::from(mib) << 20),
                        "diskBytes": 0,
                        "gpuMemoryBytes": 0,
                    },
                    "ports": [{"name": "http", "port": PORT}],
                    // The engine listens before it has loaded the model.
                    "healthCheck": {
                        "port": "http",
                        "path": "/health",
                        "intervalSeconds": 5,
                        "timeoutSeconds": 3,
                        "failureThreshold": 6,
                        "successThreshold": 1,
                    },
                    "restartPolicy": "always",
                    "volumes": [],
                    "secrets": keys.iter().map(|(id, _)| json!({"id": id})).collect::<Vec<_>>(),
                    "args": args,
                    "model": {"id": self.model},
                }],
            }},
        }))
    }
}

fn read<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value).map_err(|_| Failure::Network)
}

fn only(architectures: BTreeSet<String>) -> Result<String, Failure> {
    let mut found = architectures.into_iter();
    match (found.next(), found.next()) {
        (Some(architecture), None) => Ok(architecture),
        (None, _) => Err(local("no machine keeps this model")),
        _ => Err(local(
            "machines of both architectures keep this model; choose one with --arch",
        )),
    }
}

/// The file the engine opens. It finds the other parts of a split model next
/// to the first one by itself.
fn first_file<'a>(model: &'a ModelSpec, chosen: Option<&str>) -> Result<&'a str, Failure> {
    let mut usable = model
        .files
        .iter()
        .map(|file| file.path.as_str())
        .filter(|path| path.ends_with(".gguf") && !later_part(path));
    if let Some(chosen) = chosen {
        return usable
            .find(|path| *path == chosen)
            .ok_or(local("this model has no such file to start with"));
    }
    match (usable.next(), usable.next()) {
        (Some(file), None) => Ok(file),
        (None, _) => Err(local(
            "this model has no .gguf file, which the engine needs",
        )),
        _ => Err(local(
            "this model has more than one .gguf file; choose one with --file",
        )),
    }
}

/// Splits `NAME-00002-of-00005.gguf` into its name, its part and their number.
fn split(path: &str) -> Option<(&str, u32, u32)> {
    let number = |text: &str| {
        (text.len() == 5)
            .then(|| text.parse::<u32>().ok())
            .flatten()
    };
    let mut words = path.strip_suffix(".gguf")?.rsplitn(4, '-');
    let (total, of, part) = (words.next()?, words.next()?, words.next()?);
    let name = words.next().unwrap_or_default();
    (of == "of").then_some((name, number(part)?, number(total)?))
}

fn later_part(path: &str) -> bool {
    split(path).is_some_and(|(_, part, _)| part > 1)
}

/// The weights that the engine loads with this first file, a quarter more for
/// what it keeps per conversation, and 1 GiB for the engine itself.
fn memory(model: &ModelSpec, first: &str) -> u64 {
    let parts = split(first).map(|(name, _, total)| (name, total));
    let loaded = |path: &str| {
        path == first || split(path).is_some_and(|(name, _, total)| parts == Some((name, total)))
    };
    let weights: u64 = model
        .files
        .iter()
        .filter(|file| loaded(&file.path))
        .map(|file| file.size_bytes)
        .sum();
    let bytes = weights + weights / 4 + GIB;
    bytes.next_multiple_of(1 << 20)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::fake_api;
    use canaveral_sdk::{
        testing::{FakeApi, FakeResponse},
        types::ServiceSpec,
    };
    use clap::Parser;

    #[derive(Parser)]
    struct Command {
        #[command(flatten)]
        serve: Serve,
    }

    fn serve(more: &[&str]) -> Serve {
        let ids = [1, 2, 3, 4, 5].map(|id| Uuid::from_u128(id).to_string());
        let [model, organisation, project, key, other] = ids.each_ref().map(String::as_str);
        let required = [
            "serve",
            model,
            "--organisation",
            organisation,
            "--project",
            project,
            "--name",
            "chat",
            "--key",
            key,
            "--key",
            other,
        ];
        Command::try_parse_from([&required[..], more].concat())
            .unwrap()
            .serve
    }

    fn model(files: &[&str]) -> Value {
        let files: Vec<_> = files
            .iter()
            .map(|path| json!({"path": path, "sizeBytes": 400 << 20, "sha256": "ab".repeat(32)}))
            .collect();
        json!({
            "id": Uuid::from_u128(1), "version": 3, "removing": false,
            "spec": {
                "repository": "example/tiny", "revision": "0".repeat(40),
                "license": null, "files": files,
            },
            "copies": [
                {"nodeId": Uuid::from_u128(9), "inUse": false, "removing": true,
                    "progress": {"status": "ready"}},
                {"nodeId": Uuid::from_u128(8), "inUse": false, "removing": false,
                    "progress": {"status": "waiting"}},
            ],
        })
    }

    #[tokio::test]
    async fn the_service_reads_the_model_and_asks_for_the_projects_keys() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        fake.reply("getModel", FakeResponse::new(200, model(&["tiny.gguf"])));
        fake.reply(
            "getNode",
            FakeResponse::new(200, json!({"inventory": {"architecture": "aarch64"}})),
        );
        let project =
            json!({"organisationId": Uuid::from_u128(2), "projectId": Uuid::from_u128(3)});
        for (id, name) in [(4, "chat-key"), (5, "batch-key")] {
            let secret = json!({"id": Uuid::from_u128(id), "name": name, "project": project,
                "version": 1});
            fake.reply("getSecret", FakeResponse::new(200, secret));
        }
        fake.reply(
            "createService",
            FakeResponse::new(201, json!({"version": 1})),
        );
        serve(&["--cpu", "2500"]).run(&api).await.unwrap();

        let sent = fake.requests();
        assert_eq!(sent.len(), 5);
        // The machine that is deleting its copy is not asked.
        assert!(sent[1].path.ends_with(&Uuid::from_u128(8).to_string()));
        let created = &sent[4];
        assert!(
            created
                .path
                .ends_with(&created.operation_id.unwrap().to_string())
        );
        let spec = &created.body["spec"];
        assert!(
            super::super::decode_known::<ServiceSpec>(spec).is_some(),
            "{spec}"
        );
        let config = &spec["workload"]["config"];
        assert_eq!(config["architecture"], "aarch64");
        let engine = &config["containers"][0];
        assert_eq!(engine["model"], json!({"id": Uuid::from_u128(1)}));
        assert_eq!(
            engine["secrets"],
            json!([{"id": Uuid::from_u128(4)}, {"id": Uuid::from_u128(5)}])
        );
        assert_eq!(engine["resources"]["memoryBytes"], (500 << 20) + GIB);
        let args: Vec<_> = engine["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        for pair in [
            ["--model", "/run/model/tiny.gguf"],
            ["--threads", "3"],
            ["--api-key", "\n"],
            ["--api-key-file", "/run/secrets/chat-key"],
            ["--api-key-file", "/run/secrets/batch-key"],
        ] {
            assert!(
                args.windows(2).any(|words| words == pair),
                "{pair:?} in {args:?}"
            );
        }
    }

    #[test]
    fn the_first_file_is_chosen_only_when_there_is_one() {
        let first = |files: &[&str], chosen| {
            let model: ModelResource = serde_json::from_value(model(files)).unwrap();
            first_file(&model.spec, chosen).map(str::to_owned).ok()
        };
        let parts = [
            "q4/a-00001-of-00002.gguf",
            "q4/a-00002-of-00002.gguf",
            "README.md",
        ];
        assert_eq!(first(&parts, None).as_deref(), Some(parts[0]));
        assert_eq!(first(&parts, Some(parts[1])), None);
        assert_eq!(first(&["a.gguf", "b.gguf"], None), None);
        assert_eq!(
            first(&["a.gguf", "b.gguf"], Some("b.gguf")).as_deref(),
            Some("b.gguf")
        );
        assert_eq!(first(&["model.safetensors"], None), None);
    }

    #[test]
    fn memory_counts_the_file_it_starts_with_and_its_later_parts() {
        let files = [
            "q4/a-00001-of-00002.gguf",
            "q4/a-00002-of-00002.gguf",
            "q8/a-00001-of-00002.gguf",
            "b.gguf",
            "README.md",
        ];
        let model: ModelResource = serde_json::from_value(model(&files)).unwrap();
        // Every file of the fixture is 400 MiB.
        assert_eq!(memory(&model.spec, files[0]) >> 20, 800 + 200 + 1024);
        assert_eq!(memory(&model.spec, "b.gguf") >> 20, 400 + 100 + 1024);
    }

    #[test]
    fn machines_of_two_architectures_need_a_choice() {
        let of = |names: &[&str]| only(names.iter().map(|name| (*name).into()).collect());
        assert_eq!(of(&["x86_64"]).unwrap(), "x86_64");
        assert!(
            of(&["aarch64", "x86_64"])
                .unwrap_err()
                .to_string()
                .contains("--arch")
        );
        assert!(of(&[]).is_err());
    }
}
