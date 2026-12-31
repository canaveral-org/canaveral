//! Between a stack and the JSON of the API: what a project runs now, what the
//! cluster can do, and the bodies that create and change resources.

use crate::{
    Architecture, Audience, Bytes, Container, Cpu, Health, Image, Item, Listener, Restart, Route,
    Service, Stack, Support, Volume,
    live::{Kind, Live, Manager, Resource, Secret, stack_id},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

/// The IDs of the resources that others refer to, by name.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Ids {
    pub volumes: BTreeMap<String, Uuid>,
    pub services: BTreeMap<String, Uuid>,
    pub secrets: BTreeMap<String, Uuid>,
}

impl Ids {
    /// What `project` already has of the stack, or has for it to take over.
    pub fn of(project: Uuid, stack: &Stack, live: &Live) -> Self {
        fn known<S, T>(
            owner: Uuid,
            wanted: &BTreeMap<String, S>,
            live: &[Resource<T>],
        ) -> BTreeMap<String, Uuid> {
            let mut ids = BTreeMap::new();
            for row in live.iter().filter(|row| !row.deleting) {
                if !wanted.contains_key(&row.name) {
                    continue;
                }
                if row.manager == Manager::Stack(owner) {
                    ids.insert(row.name.clone(), row.id);
                } else {
                    ids.entry(row.name.clone()).or_insert(row.id);
                }
            }
            ids
        }
        let owner = stack_id(project, &stack.name);
        Self {
            volumes: known(owner, &stack.volumes, &live.volumes),
            services: known(owner, &stack.services, &live.services),
            secrets: live
                .secrets
                .iter()
                .flatten()
                .map(|secret| (secret.name.clone(), secret.id))
                .collect(),
        }
    }

    /// Remembers a resource that was just created.
    pub fn add(&mut self, item: &Item, id: Uuid) {
        match item.kind {
            Kind::Volume => self.volumes.insert(item.name.clone(), id),
            Kind::Service => self.services.insert(item.name.clone(), id),
            Kind::Route => None,
        };
    }
}

impl Support {
    /// What a cluster can do, from the contract that it serves.
    pub fn of(contract: &Value) -> Self {
        let schemas = &contract["components"]["schemas"];
        let has = |schema: &str, field: &str| schemas[schema]["properties"].get(field).is_some();
        Self {
            images: schemas.get("RegistryImageRef").is_some(),
            environment: has("PermanentContainer", "environment"),
            clients: has("PermanentServicePort", "clients"),
            volumes: has("VolumeSpec", "name") && has("VolumeResource", "managedBy"),
            internet: has("PermanentServiceConfig", "internetAccess"),
            secrets: has("SecretResource", "name"),
        }
    }
}

/// The body that creates a resource of `stack` with `owner` as its manager.
/// `None` when the stack does not have it, or refers to something without an
/// ID.
pub fn create_body(stack: &Stack, owner: Uuid, item: &Item, ids: &Ids) -> Option<Value> {
    let manager = json!({"kind": "stack", "id": owner});
    let name = &item.name;
    Some(match item.kind {
        Kind::Volume => json!({
            "name": name,
            "sizeBytes": stack.volumes.get(name)?.size.0,
            "placement": {"kind": "scheduled"},
            "manager": manager,
        }),
        Kind::Service => {
            let config = service(stack.services.get(name)?, ids)?;
            json!({"spec": spec(name, "service", config), "manager": manager})
        }
        Kind::Route => {
            let config = route(stack.routes.get(name)?, ids)?;
            json!({"spec": spec(name, "route", config), "manager": manager})
        }
    })
}

/// The body that makes an existing resource what `stack` says. The API merges
/// it with what the resource has, so a setting that must go is `null`.
pub fn change_body(stack: &Stack, owner: Uuid, item: &Item, ids: &Ids) -> Option<Value> {
    let mut body = create_body(stack, owner, item, ids)?;
    match item.kind {
        Kind::Volume => {
            // The name is how it was found, and its place cannot change.
            let fields = body.as_object_mut()?;
            fields.remove("name");
            fields.remove("placement");
        }
        Kind::Service => {
            let config = body.pointer_mut("/spec/workload/config")?.as_object_mut()?;
            // Leaving it out is how the API says that a service runs, and that it
            // has no internet access.
            config.insert("stopped".into(), Value::Null);
            config.entry("internetAccess").or_insert(Value::Null);
        }
        Kind::Route => {
            let config = body.pointer_mut("/spec/workload/config")?;
            let absent = match stack.routes.get(&item.name)?.listener {
                Listener::Tcp(_) => "hostname",
                Listener::Https(_) => "port",
            };
            config["listener"][absent] = Value::Null;
            // Absent is what a file means: visitors are sent on to HTTPS.
            config["listener"]["redirectHttp"] = Value::Null;
            config["backend"]["requestId"] = Value::Null;
        }
    }
    Some(body)
}

fn spec(name: &str, kind: &str, config: Value) -> Value {
    json!({"schemaVersion": 1, "name": name, "workload": {"kind": kind, "config": config}})
}

fn service(service: &Service, ids: &Ids) -> Option<Value> {
    let Service {
        architecture,
        replicas,
        stopped: _,
        internet,
        containers,
    } = service;
    let containers = containers
        .iter()
        .map(|(name, spec)| container(name, spec, ids))
        .collect::<Option<Vec<_>>>()?;
    let mut config = json!({
        "architecture": architecture.word(),
        "replicas": replicas,
        "containers": containers,
    });
    if *internet {
        config["internetAccess"] = json!(true);
    }
    Some(config)
}

fn container(name: &str, container: &Container, ids: &Ids) -> Option<Value> {
    let Container {
        image,
        cpu,
        memory,
        disk,
        gpu_memory,
        command,
        args,
        environment,
        ports,
        clients,
        health,
        restart,
        volumes,
        secrets,
    } = container;
    let (registry, repository) = image.repository.split_once('/')?;
    let mut reference = json!({
        "registry": registry, "repository": repository, "digest": image.digest,
    });
    if let Some(tag) = &image.tag {
        reference["tag"] = json!(tag);
    }
    let volumes = volumes
        .iter()
        .map(|(name, directory)| {
            Some(json!({"id": ids.volumes.get(name)?, "destination": directory}))
        })
        .collect::<Option<Vec<_>>>()?;
    let secrets = secrets
        .iter()
        .map(|name| Some(json!({"id": ids.secrets.get(name)?})))
        .collect::<Option<Vec<_>>>()?;
    let ports: Vec<_> = ports
        .iter()
        .map(|(name, port)| {
            // Leaving it out is how the API says that a port is closed.
            if clients.contains(name) {
                json!({"name": name, "port": port, "clients": true})
            } else {
                json!({"name": name, "port": port})
            }
        })
        .collect();
    let mut body = json!({
        "name": name,
        "image": reference,
        "resources": {
            "cpuMillicores": cpu.0,
            "memoryBytes": memory.0,
            "diskBytes": disk.0,
            "gpuMemoryBytes": gpu_memory.0,
        },
        "ports": ports,
        "restartPolicy": snake(restart.word()),
        "volumes": volumes,
        "secrets": secrets,
    });
    let fields: &mut Map<_, _> = body.as_object_mut()?;
    for (name, items) in [("command", command), ("args", args)] {
        if let Some(items) = items {
            fields.insert(name.into(), json!(items));
        }
    }
    if !environment.is_empty() {
        let variables: Vec<_> = environment
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect();
        fields.insert("environment".into(), variables.into());
    }
    if let Some(health) = health {
        let mut check = json!({
            "port": health.port,
            "intervalSeconds": health.interval_seconds,
            "timeoutSeconds": health.timeout_seconds,
            "failureThreshold": health.failures,
            "successThreshold": health.successes,
        });
        if health.start_period_seconds != 0 {
            check["startPeriodSeconds"] = json!(health.start_period_seconds);
        }
        fields.insert("healthCheck".into(), check);
    }
    Some(body)
}

fn route(route: &Route, ids: &Ids) -> Option<Value> {
    let listener = match &route.listener {
        Listener::Tcp(port) => json!({"kind": "tcp", "port": port}),
        Listener::Https(hostname) => json!({"kind": "https", "hostname": hostname}),
    };
    Some(json!({
        "listener": listener,
        "backend": {
            "kind": "service",
            "serviceId": ids.services.get(&route.service)?,
            "port": route.port,
        },
        "audience": snake(route.audience.word()),
    }))
}

/// The API writes with an underscore what a file writes with a hyphen.
fn snake(word: &str) -> String {
    word.replace('-', "_")
}

fn word<T>(text: &str, read: impl Fn(&str) -> Option<T>) -> Result<T, String> {
    read(&text.replace('_', "-"))
        .or_else(|| read(text))
        .ok_or_else(|| UNKNOWN.into())
}

const UNKNOWN: &str = "a setting that this version of Canaveral's client does not know";

/// What a reference by ID is called in a file.
struct Names<'a>(Vec<(Uuid, &'a str, Manager, bool)>);

impl<'a> Names<'a> {
    fn of<T>(rows: &'a [Resource<T>]) -> Self {
        let rows = rows.iter();
        Self(
            rows.map(|row| (row.id, &*row.name, row.manager, row.deleting))
                .collect(),
        )
    }

    /// A name in a file means what the same stack has. Something else with
    /// that name is not it, so `by`, who refers to it, has to be that stack or
    /// the name has to mean one thing only.
    fn get(&self, id: Uuid, by: Manager, what: &str) -> Result<&'a str, String> {
        let row = self.0.iter().find(|row| row.0 == id);
        let &(_, name, manager, deleting) =
            row.ok_or_else(|| format!("{what} that is not in this project"))?;
        let own = matches!(by, Manager::Stack(_)) && manager == by && !deleting;
        let same = self.0.iter().filter(|row| row.1 == name).count();
        if own || same == 1 {
            Ok(name)
        } else {
            Err(format!(
                "{what} with the name {name:?}, which something else here has too"
            ))
        }
    }
}

impl Live {
    /// Everything in a project, from the items of the API's lists. `secrets`
    /// is `None` when the API does not show them to the caller. The result is
    /// `None` when an item is not a resource of its kind. A resource with settings that a
    /// file cannot hold is kept with the reason. The lists do not say whether a
    /// route is published: set [`Resource::published`] from its publication and
    /// its hostname.
    pub fn from_api(
        volumes: &[Value],
        services: &[Value],
        routes: &[Value],
        secrets: Option<&[Value]>,
    ) -> Option<Self> {
        let secrets = match secrets {
            None => None,
            Some(items) => Some(
                items
                    .iter()
                    .map(|item| {
                        let row: Stored = serde_json::from_value(item.clone()).ok()?;
                        Some(Secret {
                            id: row.id,
                            name: row.name,
                        })
                    })
                    .collect::<Option<Vec<_>>>()?,
            ),
        };
        let volumes = volumes
            .iter()
            .map(|item| {
                let row: Row = serde_json::from_value(item.clone()).ok()?;
                let spec: VolumeSpec = serde_json::from_value(row.spec.clone()).ok()?;
                // The name that the API gives a volume that has none.
                let name = spec
                    .name
                    .unwrap_or_else(|| format!("volume-{}", row.id.simple()));
                let volume = Volume {
                    size: Bytes(spec.size_bytes),
                    fixed: spec.placement["kind"] == "local",
                };
                Some(row.resource(name, Ok(volume)))
            })
            .collect::<Option<Vec<_>>>()?;
        let names = Names::of(&volumes);
        let services = services
            .iter()
            .map(|item| {
                let row: Row = serde_json::from_value(item.clone()).ok()?;
                let spec = row.workload("service")?;
                let read = read_service(spec.config, &names, secrets.as_deref(), row.manager());
                Some(row.resource(spec.name, read))
            })
            .collect::<Option<Vec<_>>>()?;
        let names = Names::of(&services);
        let routes = routes
            .iter()
            .map(|item| {
                let row: Row = serde_json::from_value(item.clone()).ok()?;
                let spec = row.workload("route")?;
                let read = read_route(spec.config, &names, row.manager());
                Some(row.resource(spec.name, read))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            volumes,
            services,
            routes,
            secrets,
        })
    }
}

#[derive(Deserialize)]
struct Stored {
    id: Uuid,
    name: String,
}

/// What every resource has. The API can add fields around a spec.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: Uuid,
    version: u64,
    state: String,
    managed_by: Option<Owner>,
    drift: Option<Owner>,
    spec: Value,
}

#[derive(Deserialize)]
struct Owner {
    kind: String,
    id: Option<Uuid>,
}

impl Owner {
    fn manager(&self) -> Manager {
        match (self.kind.as_str(), self.id) {
            ("direct", _) => Manager::Direct,
            ("stack", Some(id)) => Manager::Stack(id),
            _ => Manager::Other,
        }
    }
}

struct Workload {
    name: String,
    config: Value,
}

impl Row {
    fn workload(&self, kind: &str) -> Option<Workload> {
        let workload = &self.spec["workload"];
        (workload["kind"] == kind).then_some(())?;
        Some(Workload {
            name: self.spec["name"].as_str()?.into(),
            config: workload["config"].clone(),
        })
    }

    fn manager(&self) -> Manager {
        self.managed_by
            .as_ref()
            .map_or(Manager::Direct, Owner::manager)
    }

    fn resource<T>(self, name: String, spec: Result<T, String>) -> Resource<T> {
        Resource {
            id: self.id,
            name,
            version: self.version,
            manager: self.manager(),
            drift: self.drift.as_ref().map(Owner::manager),
            deleting: self.state == "deleting",
            published: false,
            stopped: self.spec["workload"]["config"]["stopped"] == true,
            spec,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VolumeSpec {
    name: Option<String>,
    size_bytes: u64,
    #[serde(default)]
    placement: Value,
}

// A field that is not known here could be lost by an edit, so it is an error.

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ServiceConfig {
    architecture: String,
    replicas: u16,
    #[serde(default)]
    stopped: bool,
    #[serde(default)]
    internet_access: bool,
    containers: Vec<ContainerConfig>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ContainerConfig {
    name: String,
    image: ImageConfig,
    command: Option<Vec<String>>,
    args: Option<Vec<String>>,
    #[serde(default)]
    environment: Vec<Variable>,
    resources: Amounts,
    ports: Vec<Port>,
    health_check: Option<Check>,
    restart_policy: String,
    volumes: Vec<Mount>,
    secrets: Vec<SecretRef>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum ImageConfig {
    Registry {
        registry: String,
        repository: String,
        digest: String,
        tag: Option<String>,
    },
    Imported {
        #[serde(rename = "id")]
        _id: Uuid,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Variable {
    name: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Amounts {
    cpu_millicores: u64,
    memory_bytes: u64,
    disk_bytes: u64,
    gpu_memory_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Port {
    name: String,
    port: u16,
    clients: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Check {
    port: String,
    #[serde(default)]
    start_period_seconds: u16,
    interval_seconds: u16,
    timeout_seconds: u16,
    failure_threshold: u8,
    #[serde(default = "two")]
    success_threshold: u8,
}

const fn two() -> u8 {
    2
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mount {
    id: Uuid,
    destination: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretRef {
    id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteConfig {
    listener: Listening,
    backend: Backend,
    audience: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Listening {
    Tcp {
        port: u16,
    },
    Https {
        hostname: String,
        #[serde(rename = "redirectHttp")]
        redirect_http: Option<bool>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Backend {
    #[serde(rename_all = "camelCase")]
    Service { service_id: Uuid, port: String },
    Environment {
        #[serde(rename = "requestId")]
        _request: Uuid,
        #[serde(rename = "port")]
        _port: u16,
    },
}

fn read_service(
    config: Value,
    volumes: &Names<'_>,
    secrets: Option<&[Secret]>,
    by: Manager,
) -> Result<Service, String> {
    let config: ServiceConfig = serde_json::from_value(config).map_err(|_| UNKNOWN)?;
    let containers = config
        .containers
        .into_iter()
        .map(|container| {
            Ok((
                container.name.clone(),
                read_container(container, volumes, secrets, by)?,
            ))
        })
        .collect::<Result<_, String>>()?;
    Ok(Service {
        architecture: word(&config.architecture, Architecture::from_word)?,
        replicas: config.replicas,
        stopped: config.stopped,
        internet: config.internet_access,
        containers,
    })
}

fn read_container(
    container: ContainerConfig,
    names: &Names<'_>,
    secrets: Option<&[Secret]>,
    by: Manager,
) -> Result<Container, String> {
    let image = match container.image {
        ImageConfig::Registry {
            registry,
            repository,
            digest,
            tag,
        } => Image {
            repository: format!("{registry}/{repository}"),
            tag,
            digest,
        },
        ImageConfig::Imported { .. } => {
            return Err("an image that only this cluster knows, by its ID".into());
        }
    };
    let secrets = container
        .secrets
        .iter()
        .map(|used| {
            let known = secrets.ok_or("a secret, and you may not see its name")?;
            let secret = known.iter().find(|secret| secret.id == used.id);
            Ok(secret
                .ok_or("a secret that is not in this project")?
                .name
                .clone())
        })
        .collect::<Result<_, String>>()?;
    let mut volumes = BTreeMap::new();
    for mount in container.volumes {
        let name = names.get(mount.id, by, "a volume")?;
        let directory = mount.destination.ok_or("a volume without a directory")?;
        if volumes.insert(name.to_owned(), directory).is_some() {
            return Err("one volume in two directories".into());
        }
    }
    let Amounts {
        cpu_millicores,
        memory_bytes,
        disk_bytes,
        gpu_memory_bytes,
    } = container.resources;
    Ok(Container {
        image,
        cpu: Cpu(cpu_millicores),
        memory: Bytes(memory_bytes),
        disk: Bytes(disk_bytes),
        gpu_memory: Bytes(gpu_memory_bytes),
        command: container.command,
        args: container.args,
        environment: container
            .environment
            .into_iter()
            .map(|variable| (variable.name, variable.value))
            .collect(),
        clients: container
            .ports
            .iter()
            .filter(|port| port.clients == Some(true))
            .map(|port| port.name.clone())
            .collect(),
        ports: container
            .ports
            .into_iter()
            .map(|port| (port.name, port.port))
            .collect(),
        health: container.health_check.map(|check| Health {
            port: check.port,
            start_period_seconds: check.start_period_seconds,
            interval_seconds: check.interval_seconds,
            timeout_seconds: check.timeout_seconds,
            failures: check.failure_threshold,
            successes: check.success_threshold,
        }),
        restart: word(&container.restart_policy, Restart::from_word)?,
        volumes,
        secrets,
    })
}

fn read_route(config: Value, services: &Names<'_>, by: Manager) -> Result<Route, String> {
    let config: RouteConfig = serde_json::from_value(config).map_err(|_| UNKNOWN)?;
    let Backend::Service { service_id, port } = config.backend else {
        return Err("a temporary environment behind it".into());
    };
    let service = services.get(service_id, by, "a service behind it")?;
    Ok(Route {
        listener: match config.listener {
            Listening::Tcp { port } => Listener::Tcp(port),
            Listening::Https {
                redirect_http: Some(false),
                ..
            } => return Err("no redirect from HTTP to HTTPS, which a file cannot say yet".into()),
            Listening::Https { hostname, .. } => Listener::Https(hostname),
        },
        service: service.to_owned(),
        port,
        audience: word(&config.audience, Audience::from_word)?,
    })
}
