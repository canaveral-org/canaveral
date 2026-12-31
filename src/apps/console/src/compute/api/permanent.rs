//! The changes of permanent virtual machines, services and routes: create, edit, manage
//! and delete, as `canaveral permanent` makes them. A form builds the
//! contract's types; an edit lays the form over the spec as it was read, so a
//! field that this version does not know is never dropped. A spec typed as
//! JSON is sent as it is, in [`Body::raw`].

use canaveral_sdk::{
    Body, Call, CanaveralClient, Uuid,
    types::{
        Id, ImageRef, PermanentContainer, PermanentHealthCheck, PermanentManagement,
        PermanentResourceAmounts, PermanentRestartPolicy, PermanentRouteConfig,
        PermanentRouteConfigBackend, PermanentRouteConfigBackendEnvironment,
        PermanentRouteConfigBackendService, PermanentRouteConfigListener,
        PermanentRouteConfigListenerHttps, PermanentRouteConfigListenerTcp, PermanentServiceConfig,
        PermanentServicePort, PermanentVmBoot, PermanentVmBootLinux, PermanentVmBootMacos,
        PermanentVmBootWindows, PermanentVmConfig, PermanentWriteManager,
        PermanentWriteManagerDirect, PermanentWriteManagerStack, RouteSpec, RouteSpecWorkload,
        RouteWrite, SecretRef, ServiceImage, ServiceSpec, ServiceSpecWorkload, ServiceWrite,
        VmSpec, VmSpecWorkload, VmWrite, VolumeRef,
    },
};
use gpui_kit::App;
use serde_json::{Value, json};

use super::{
    MutationId, MutationState, Revision,
    changes::{client, reads_again, send, send_reading, send_versioned, send_versioned_reading},
};
use crate::model::{
    errors::{self, Wording},
    service_create::{ServiceEntry, SizeEntry},
    service_forms::{CheckEntry, ContainerEntry, DEFAULT_SUCCESSES, label},
    specs::{Backend, Listener, Manager, Platform, RouteEntry, VmEntry},
};

/// The kinds of permanent resource that the Console changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vm,
    Service,
    Route,
}

impl Kind {
    /// The contract's name of the kind, which its spec's workload names.
    fn name(self) -> &'static str {
        match self {
            Kind::Vm => "vm",
            Kind::Service => "service",
            Kind::Route => "route",
        }
    }
}

/// Where a permanent resource lives: its organisation, its project and
/// itself.
pub type Place = (Id, Id, Id);

fn boot(platform: Platform, image: Id) -> PermanentVmBoot {
    let image = ImageRef { id: image };
    match platform {
        Platform::Linux => PermanentVmBoot::Linux(PermanentVmBootLinux {
            image,
            platform: platform.as_str().into(),
        }),
        Platform::Macos => PermanentVmBoot::Macos(PermanentVmBootMacos {
            image,
            platform: platform.as_str().into(),
        }),
        Platform::Windows => PermanentVmBoot::Windows(PermanentVmBootWindows {
            install_media: image,
            platform: platform.as_str().into(),
            uefi: true,
            vtpm: true,
        }),
    }
}

/// The spec of a virtual machine as its form describes it.
fn vm_spec(entry: &VmEntry) -> VmSpec {
    let resources = &entry.resources;
    VmSpec {
        name: entry.name.clone(),
        schema_version: 1,
        workload: VmSpecWorkload {
            kind: Kind::Vm.name().into(),
            config: PermanentVmConfig {
                architecture: entry.architecture.clone(),
                boot: boot(entry.platform, entry.image),
                resources: PermanentResourceAmounts {
                    cpu_millicores: resources.cpu_millicores,
                    memory_bytes: resources.memory_bytes,
                    disk_bytes: resources.disk_bytes,
                    gpu_memory_bytes: resources.gpu_memory_bytes,
                },
                secrets: entry.secrets.iter().map(|&id| SecretRef { id }).collect(),
                ssh_keys: None,
                stopped: None,
                volumes: entry.volumes.iter().map(|&id| VolumeRef { id }).collect(),
            },
        },
    }
}

/// The spec of a route as its form describes it.
fn route_spec(entry: &RouteEntry) -> RouteSpec {
    let listener = match &entry.listener {
        Listener::Https(hostname) => {
            PermanentRouteConfigListener::Https(PermanentRouteConfigListenerHttps {
                hostname: hostname.clone(),
                kind: "https".into(),
                redirect_http: None,
            })
        }
        Listener::Tcp(port) => PermanentRouteConfigListener::Tcp(PermanentRouteConfigListenerTcp {
            kind: "tcp".into(),
            port: *port,
        }),
    };
    let backend = match &entry.backend {
        Backend::Service { id, port } => {
            PermanentRouteConfigBackend::Service(PermanentRouteConfigBackendService {
                kind: "service".into(),
                port: port.clone(),
                service_id: *id,
            })
        }
        Backend::Environment { id, port } => {
            PermanentRouteConfigBackend::Environment(PermanentRouteConfigBackendEnvironment {
                kind: "environment".into(),
                port: *port,
                request_id: *id,
            })
        }
    };
    RouteSpec {
        name: entry.name.clone(),
        schema_version: 1,
        workload: RouteSpecWorkload {
            kind: Kind::Route.name().into(),
            config: PermanentRouteConfig {
                audience: entry.audience.clone(),
                backend,
                listener,
            },
        },
    }
}

/// Creates a virtual machine from its form: `createVm`, with a new ID.
pub fn create_vm(
    organisation: Id,
    project: Id,
    entry: &VmEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.create_vm(
        organisation,
        project,
        Uuid::new_v4(),
        VmWrite {
            manager: None,
            spec: vm_spec(entry),
        },
    );
    Ok(send(call, false, reload, cx))
}

/// Creates a route from its form: `createRoute`, with a new ID.
pub fn create_route(
    organisation: Id,
    project: Id,
    entry: &RouteEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.create_route(
        organisation,
        project,
        Uuid::new_v4(),
        RouteWrite {
            manager: None,
            spec: route_spec(entry),
        },
    );
    Ok(send(call, false, reload, cx))
}

/// The spec of a new service with one container, as its form describes it.
fn service_spec(entry: &ServiceEntry) -> ServiceSpec {
    let check = |check: &CheckEntry| PermanentHealthCheck {
        start_period_seconds: None,
        port: check.port.clone(),
        path: None,
        interval_seconds: check.interval_seconds,
        timeout_seconds: check.timeout_seconds,
        failure_threshold: check.failure_threshold,
        success_threshold: Some(check.success_threshold)
            .filter(|successes| *successes != DEFAULT_SUCCESSES),
    };
    let port = |(name, port): &(String, u64)| PermanentServicePort {
        name: name.clone(),
        port: *port,
        clients: None,
    };
    let container = PermanentContainer {
        name: entry.name.clone(),
        image: ServiceImage::RegistryImageRef(entry.image.clone()),
        command: entry.command.clone(),
        args: None,
        environment: Some(entry.variables.clone()).filter(|variables| !variables.is_empty()),
        resources: PermanentResourceAmounts {
            cpu_millicores: entry.cpu_millicores,
            memory_bytes: entry.memory_bytes,
            disk_bytes: 0,
            gpu_memory_bytes: 0,
        },
        ports: entry.ports.iter().map(port).collect(),
        health_check: entry.check.as_ref().map(|one| Some(check(one))),
        restart_policy: PermanentRestartPolicy::Always,
        volumes: Vec::new(),
        temporary_folders: None,
        secrets: Vec::new(),
        model: None,
    };
    ServiceSpec {
        name: entry.name.clone(),
        schema_version: 1,
        workload: ServiceSpecWorkload {
            kind: Kind::Service.name().into(),
            config: PermanentServiceConfig {
                architecture: entry.architecture.as_str().into(),
                replicas: entry.copies,
                containers: vec![container],
                stopped: None,
                // Left out it is off.
                internet_access: entry.internet.then_some(true),
                // Only Canaveral itself runs an engine as a service.
                engine: None,
            },
        },
    }
}

/// An ID for something that is not made yet.
pub fn new_id() -> Id {
    Uuid::new_v4()
}

/// Creates a service from its form: `createService`. The ID is a new one, or
/// the same as before to try again, so that it is never made twice.
pub fn create_service(
    (organisation, project): (Id, Id),
    id: Id,
    entry: &ServiceEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = service_spec(entry);
    let body = ServiceWrite {
        manager: None,
        spec,
    };
    let call = client(cx)?.create_service(organisation, project, id, body);
    Ok(send(call, false, reload, cx))
}

/// Whether every field of `input` is in `typed`, what the contract's type made
/// of it, at every level. A null stands for a field left out.
fn covered(input: &Value, typed: &Value) -> bool {
    match (input, typed) {
        (Value::Object(input), Value::Object(typed)) => {
            input.iter().all(|(key, value)| match typed.get(key) {
                Some(typed) => covered(value, typed),
                None => value.is_null(),
            })
        }
        (Value::Array(input), Value::Array(typed)) => input
            .iter()
            .zip(typed)
            .all(|(value, typed)| covered(value, typed)),
        _ => true,
    }
}

/// Reads `value` as the contract's type, if it decodes and names no field
/// that the type does not declare, as the command line tool checks a new
/// spec.
macro_rules! known {
    ($name:ident, $type:ty) => {
        fn $name(value: &Value) -> Option<$type> {
            let decoded: $type = serde_json::from_value(value.clone()).ok()?;
            let typed = serde_json::to_value(&decoded).ok()?;
            covered(value, &typed).then_some(decoded)
        }
    };
}

known!(known_vm, VmSpec);
known!(known_service, ServiceSpec);
known!(known_route, RouteSpec);

/// A spec typed as JSON: an object, or the refusal.
fn spec_object(text: &str) -> Result<Value, Wording> {
    match serde_json::from_str(text.trim()) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => Err(errors::SPEC_NOT_JSON),
    }
}

fn check_json_name(spec: &Value) -> Result<(), Wording> {
    if !spec["name"].as_str().is_some_and(label) {
        return Err(errors::SERVICE_NAME_INVALID.at(0));
    }
    Ok(())
}

/// Creates a resource of `kind` from a spec typed as JSON, with a new ID. As
/// the command line tool does, a spec that does not decode into the kind's
/// spec, names another kind or has a field this version does not know is
/// refused before anything is sent.
pub fn create_from_json(
    kind: Kind,
    organisation: Id,
    project: Id,
    text: &str,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = spec_object(text).map_err(|error| error.at(0))?;
    let workload = match kind {
        Kind::Vm => known_vm(&spec).map(|spec| spec.workload.kind),
        Kind::Service => known_service(&spec).map(|spec| spec.workload.kind),
        Kind::Route => known_route(&spec).map(|spec| spec.workload.kind),
    };
    if workload.as_deref() != Some(kind.name()) {
        return Err(errors::SPEC_UNKNOWN.at(0));
    }
    check_json_name(&spec)?;
    let client = client(cx)?;
    let body = json!({ "spec": spec });
    let id = Uuid::new_v4();
    let call = match kind {
        Kind::Vm => client
            .create_vm(organisation, project, id, Body::raw(body))
            .untyped(),
        Kind::Service => client
            .create_service(organisation, project, id, Body::raw(body))
            .untyped(),
        Kind::Route => client
            .create_route(organisation, project, id, Body::raw(body))
            .untyped(),
    };
    Ok(send(call, false, reload, cx))
}

/// Lays `typed` over `target`: an object is laid over key by key, so a key
/// that `typed` lacks stays; anything else replaces what was there.
fn overlay(target: &mut Value, typed: Value) {
    match (target, typed) {
        (Value::Object(target), Value::Object(typed)) => {
            for (key, value) in typed {
                overlay(target.entry(key).or_insert(Value::Null), value);
            }
        }
        (target, typed) => *target = typed,
    }
}

/// References by ID, such as secrets: a reference that was read keeps its
/// object, with any field this version does not know, and a new one is only
/// its ID.
fn references(read: &Value, ids: &[Id]) -> Value {
    let read = read.as_array().cloned().unwrap_or_default();
    Value::Array(
        ids.iter()
            .map(|id| {
                read.iter()
                    .find(|item| item["id"].as_str() == Some(&id.to_string()))
                    .cloned()
                    .unwrap_or_else(|| json!({ "id": id }))
            })
            .collect(),
    )
}

/// Drops the part at `pointer` of `spec` when its `kind` (or `platform`)
/// differs from the one in `typed`, so that no field of the old kind stays
/// beside the new one.
fn replace_if_other(spec: &mut Value, typed: &Value, pointer: &str, tag: &str) {
    let read = spec
        .pointer(pointer)
        .and_then(|part| part.get(tag))
        .cloned();
    let new = typed
        .pointer(pointer)
        .and_then(|part| part.get(tag))
        .cloned();
    if read != new {
        if let Some(part) = spec.pointer_mut(pointer) {
            *part = Value::Null;
        }
    }
}

/// The spec that the edit form makes of `read`: the form's fields laid over
/// it, so that what the form does not cover stays.
fn edited_vm(read: &Value, entry: &VmEntry) -> Value {
    let typed = serde_json::to_value(vm_spec(entry)).unwrap_or_default();
    let mut spec = read.clone();
    replace_if_other(&mut spec, &typed, "/workload/config/boot", "platform");
    let secrets = references(&spec["workload"]["config"]["secrets"], &entry.secrets);
    let volumes = references(&spec["workload"]["config"]["volumes"], &entry.volumes);
    overlay(&mut spec, typed);
    spec["workload"]["config"]["secrets"] = secrets;
    spec["workload"]["config"]["volumes"] = volumes;
    spec
}

/// The spec that the edit form makes of the route `read`.
fn edited_route(read: &Value, entry: &RouteEntry) -> Value {
    let typed = serde_json::to_value(route_spec(entry)).unwrap_or_default();
    let mut spec = read.clone();
    replace_if_other(&mut spec, &typed, "/workload/config/listener", "kind");
    replace_if_other(&mut spec, &typed, "/workload/config/backend", "kind");
    overlay(&mut spec, typed);
    spec
}

/// The spec of the service `read` with container `index` as its form describes
/// it. A port keeps what this version does not know of it by its name.
fn edited_container(read: &Value, index: usize, entry: &ContainerEntry) -> Value {
    let mut spec = read.clone();
    let Some(container) = spec.pointer_mut(&format!("/workload/config/containers/{index}")) else {
        return spec;
    };
    let known = container["ports"].as_array().cloned().unwrap_or_default();
    let ports = entry.ports.iter().map(|(name, port)| {
        let mut one = known
            .iter()
            .find(|known| known["name"] == name.as_str())
            .cloned()
            .unwrap_or(Value::Null);
        overlay(&mut one, json!({ "name": name, "port": port }));
        one
    });
    let ports = Value::Array(ports.collect());
    overlay(container, json!({ "ports": ports }));
    match &entry.check {
        Some(check) => {
            let mut typed = json!({
                "port": check.port,
                "intervalSeconds": check.interval_seconds,
                "timeoutSeconds": check.timeout_seconds,
                "failureThreshold": check.failure_threshold,
            });
            // Left out is the default, and stays left out.
            if check.success_threshold != DEFAULT_SUCCESSES
                || !container["healthCheck"]["successThreshold"].is_null()
            {
                typed["successThreshold"] = json!(check.success_threshold);
            }
            overlay(container, json!({ "healthCheck": typed }));
        }
        None if container["healthCheck"].is_null() => {}
        None => container["healthCheck"] = Value::Null,
    }
    spec
}

fn read_version(kind: Kind, (organisation, project, id): Place, client: &CanaveralClient) -> Call {
    match kind {
        Kind::Vm => client.get_vm(organisation, project, id).untyped(),
        Kind::Service => client
            .get_service(organisation, project, id, Default::default())
            .untyped(),
        Kind::Route => client.get_route(organisation, project, id).untyped(),
    }
}

/// Sends an edit: `editVm`, `editService` or `editRoute` with the whole spec, on `version`,
/// as `canaveral permanent edit` sends it.
fn edit(
    kind: Kind,
    (organisation, project, id): Place,
    version: Revision,
    spec: Value,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let body = json!({ "spec": spec });
    let read = read_version(kind, (organisation, project, id), &client);
    let write = move |version| match kind {
        Kind::Vm => client
            .edit_vm(organisation, project, id, version, Body::raw(body.clone()))
            .untyped(),
        Kind::Service => client
            .edit_service(organisation, project, id, version, Body::raw(body.clone()))
            .untyped(),
        Kind::Route => client
            .edit_route(organisation, project, id, version, Body::raw(body.clone()))
            .untyped(),
    };
    Ok(send_versioned(version, read, write, reload, cx))
}

/// Edits a virtual machine from its form, on the version that was read. The
/// form is laid over `read`, the spec as the API sent it; an edit that
/// changes nothing is refused before sending.
pub fn edit_vm(
    place: Place,
    version: Revision,
    read: &Value,
    entry: &VmEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = edited_vm(read, entry);
    if spec == *read {
        return Err(errors::NOTHING_CHANGED);
    }
    edit(Kind::Vm, place, version, spec, reload, cx)
}

/// Edits a route from its form, as [`edit_vm`] does.
pub fn edit_route(
    place: Place,
    version: Revision,
    read: &Value,
    entry: &RouteEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = edited_route(read, entry);
    if spec == *read {
        return Err(errors::NOTHING_CHANGED);
    }
    edit(Kind::Route, place, version, spec, reload, cx)
}

pub(crate) fn link_canvas_address(
    place: Place,
    version: Revision,
    mut spec: Value,
    to: &PermanentRouteConfigBackendService,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let backend = spec
        .pointer_mut("/workload/config/backend")
        .ok_or(errors::REOPEN_CHANGED)?;
    let wanted = serde_json::to_value(to).map_err(|_| errors::REOPEN_CHANGED)?;
    if backend["kind"] == wanted["kind"] {
        overlay(backend, wanted);
    } else {
        *backend = wanted;
    }
    edit(Kind::Route, place, version, spec, reload, cx)
}

/// Changes a service on the version that was read, unless `spec` is as `read`.
fn edit_service(
    place: Place,
    version: Revision,
    read: &Value,
    spec: Value,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    if spec == *read {
        return Err(errors::SERVICE_NOT_CHANGED);
    }
    if crate::screens::change_dialog::collect_canvas_edit(place, read, &spec, cx) {
        return Err(errors::SERVICE_NOT_CHANGED);
    }
    edit(Kind::Service, place, version, spec, reload, cx)
}

/// The spec of the service `read` with this many copies, and with the CPUs and
/// memory of each container that has them here. The rest of what a container
/// asks for stays.
fn resized(read: &Value, (copies, each): &SizeEntry) -> Value {
    let mut spec = read.clone();
    let config = &mut spec["workload"]["config"];
    config["replicas"] = json!(copies);
    for (index, each) in each.iter().enumerate() {
        let container = config.pointer_mut(&format!("/containers/{index}/resources"));
        if let (Some(resources), Some((cpu, memory))) = (container, each) {
            overlay(
                resources,
                json!({ "cpuMillicores": cpu, "memoryBytes": memory }),
            );
        }
    }
    spec
}

/// Changes how many copies a service has and how much each of them gets.
pub fn edit_size(
    place: Place,
    version: Revision,
    read: &Value,
    entry: &SizeEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = resized(read, entry);
    edit_service(place, version, read, spec, reload, cx)
}

/// The spec of the service `read` after volumes came and went. One comes with
/// the name of its container and a folder there, and goes without. The rest
/// of the service stays as it is.
fn with_volumes(read: &Value, changes: &[(Id, Option<(String, String)>)]) -> Value {
    let mut spec = read.clone();
    let containers = spec.pointer_mut("/workload/config/containers");
    let containers = containers.and_then(Value::as_array_mut);
    for container in containers.into_iter().flatten() {
        let name = container["name"].as_str().unwrap_or_default().to_owned();
        let volumes = container.get("volumes").and_then(Value::as_array);
        let mut volumes = volumes.cloned().unwrap_or_default();
        let before = volumes.clone();
        for (volume, to) in changes {
            let id = volume.to_string();
            volumes.retain(|used| used["id"] != id.as_str());
            if let Some((_, path)) = to.as_ref().filter(|(at, _)| *at == name) {
                volumes.push(json!({ "id": id, "destination": path }));
            }
        }
        if volumes != before {
            container["volumes"] = json!(volumes);
        }
    }
    spec
}

/// Attaches volumes to a service and detaches them from it, in one edit.
pub fn change_volumes(
    place: Place,
    version: Revision,
    read: &Value,
    changes: &[(Id, Option<(String, String)>)],
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = with_volumes(read, changes);
    edit_service(place, version, read, spec, reload, cx)
}

/// Applies the settings and volume changes of a service on the same version.
pub(crate) fn change_canvas_service(
    place: Place,
    version: Revision,
    (read, settings): (&Value, &Value),
    volumes: &[(Id, Option<(String, String)>)],
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = with_volumes(settings, volumes);
    edit_service(place, version, read, spec, reload, cx)
}

/// Stops a service, or starts it again. An edit keeps what it leaves out, so
/// a start says that the service is not stopped.
pub fn set_stopped(
    place: Place,
    version: Revision,
    read: &Value,
    stopped: bool,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let mut spec = read.clone();
    spec["workload"]["config"]["stopped"] = json!(stopped);
    edit_service(place, version, read, spec, reload, cx)
}

/// Lets a service open connections to the internet, or no longer. An edit
/// keeps what it leaves out, so this says it also when it is off.
pub fn set_internet(
    place: Place,
    version: Revision,
    read: &Value,
    internet: bool,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let mut spec = read.clone();
    spec["workload"]["config"]["internetAccess"] = json!(internet);
    edit_service(place, version, read, spec, reload, cx)
}

/// Gives a service the exact images and settings of a kept generation.
pub fn roll_back_service(
    (organisation, project, id): Place,
    version: Revision,
    generation: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let read = read_version(Kind::Service, (organisation, project, id), &client);
    let write = move |version| {
        client
            .roll_back_service(
                organisation,
                project,
                id,
                version,
                canaveral_sdk::types::ServiceRollback {
                    generation,
                    manager: None,
                },
            )
            .untyped()
    };
    let again = |state: &MutationState| match state {
        MutationState::Failed(error)
            if matches!(
                error.code(),
                Some(
                    canaveral_sdk::ErrorCode::ServiceVersionNotKept
                        | canaveral_sdk::ErrorCode::ServiceVersionVolumeMissing
                )
            ) =>
        {
            true
        }
        state => reads_again(state, true),
    };
    Ok(send_versioned_reading(
        version, read, write, again, reload, cx,
    ))
}

/// Replaces every copy of a service. Its settings stay, so this asks for no
/// version. A refusal can mean that the service is no longer as it was read,
/// so then it is read again too.
pub fn restart(
    (organisation, project, id): Place,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client: CanaveralClient = client(cx)?;
    let call = client.restart_service(organisation, project, id).untyped();
    let again = |state: &MutationState| match state {
        MutationState::Failed(error) if errors::restart_found_other(error) => true,
        state => reads_again(state, true),
    };
    Ok(send_reading(call, again, reload, cx))
}

/// Changes container `index` of a service from its form.
pub fn edit_container(
    place: Place,
    version: Revision,
    read: &Value,
    (index, entry): (usize, &ContainerEntry),
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = edited_container(read, index, entry);
    edit_service(place, version, read, spec, reload, cx)
}

/// Gives container `index` of a service the secret `secret`, or takes it away.
pub fn edit_secrets(
    place: Place,
    version: Revision,
    read: &Value,
    (index, secret, give): (usize, Id, bool),
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let mut spec = read.clone();
    let path = format!("/workload/config/containers/{index}/secrets");
    if let Some(secrets) = spec.pointer_mut(&path).and_then(Value::as_array_mut) {
        let one = json!({ "id": secret });
        let same = |known: &Value| known["id"] == one["id"];
        match give {
            true if secrets.iter().any(same) => {}
            true => secrets.push(one),
            false => secrets.retain(|known| !same(known)),
        }
    }
    edit_service(place, version, read, spec, reload, cx)
}

/// Gives a container of a service a volume at a folder, or takes the volume
/// from the service when there is no folder. The volume and its data stay.
pub fn edit_volumes(
    place: Place,
    version: Revision,
    read: &Value,
    (volume, given): (Id, Option<(usize, String)>),
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let mut spec = read.clone();
    let containers = spec.pointer_mut("/workload/config/containers");
    let containers = containers.and_then(Value::as_array_mut);
    let volume = json!(volume);
    for (index, container) in containers.into_iter().flatten().enumerate() {
        let Some(volumes) = container.get_mut("volumes").and_then(Value::as_array_mut) else {
            continue;
        };
        // One place in the service: the contract takes a volume once.
        volumes.retain(|known| known["id"] != volume);
        if let Some((_, folder)) = given.as_ref().filter(|(to, _)| *to == index) {
            volumes.push(json!({ "id": volume, "destination": folder }));
        }
    }
    edit_service(place, version, read, spec, reload, cx)
}

/// Says of each field that `read` has and `spec` does not that it goes. The
/// API lays an edit over what there is, so a field that is only left out would
/// stay, such as an access that someone took away.
fn take_out(read: &Value, spec: &mut Value) {
    let (Some(read), Some(spec)) = (read.as_object(), spec.as_object_mut()) else {
        return;
    };
    for (name, read) in read {
        match spec.get_mut(name) {
            Some(spec) => take_out(read, spec),
            None => {
                spec.insert(name.clone(), Value::Null);
            }
        }
    }
}

/// Edits a resource of `kind` with a spec typed as JSON, which replaces the
/// one that was `read`, also as JSON.
pub fn edit_from_json(
    kind: Kind,
    place: Place,
    version: Revision,
    (read, text): (&str, &str),
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let read = spec_object(read)?;
    let mut spec = spec_object(text).map_err(|error| error.at(0))?;
    check_json_name(&spec)?;
    take_out(&read, &mut spec);
    if matches!(kind, Kind::Service)
        && crate::screens::change_dialog::collect_canvas_edit(place, &read, &spec, cx)
    {
        return Err(errors::SERVICE_NOT_CHANGED);
    }
    edit(kind, place, version, spec, reload, cx)
}

/// The spec of a resource as indented JSON, for the field that edits it.
pub fn spec_text(spec: &Value) -> String {
    serde_json::to_string_pretty(spec).expect("a JSON value can be written as JSON")
}

/// Changes who manages a resource: `manageVm`, `manageService` or
/// `manageRoute`, on the version that was read, as `canaveral permanent adopt` and `release` do.
pub fn manage(
    kind: Kind,
    (organisation, project, id): Place,
    version: Revision,
    manager: Manager,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let body = management(manager);
    let read = read_version(kind, (organisation, project, id), &client);
    let write = move |version| match kind {
        Kind::Vm => client
            .manage_vm(organisation, project, id, version, body.clone())
            .untyped(),
        Kind::Service => client
            .manage_service(organisation, project, id, version, body.clone())
            .untyped(),
        Kind::Route => client
            .manage_route(organisation, project, id, version, body.clone())
            .untyped(),
    };
    Ok(send_versioned(version, read, write, reload, cx))
}

pub(in crate::api) fn management(manager: Manager) -> PermanentManagement {
    let manager = match manager {
        Manager::Direct => PermanentWriteManager::Direct(PermanentWriteManagerDirect {
            kind: "direct".into(),
        }),
        Manager::Stack(id) => PermanentWriteManager::Stack(PermanentWriteManagerStack {
            id,
            kind: "stack".into(),
        }),
    };
    PermanentManagement { manager }
}

/// Marks a resource for deletion: `deleteVm`, `deleteService` or
/// `deleteRoute`, on the version that was read.
pub fn delete(
    kind: Kind,
    (organisation, project, id): Place,
    version: Revision,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    use crate::project_canvas::{map::Thing, removals::Removal};
    let thing = match kind {
        Kind::Vm => Thing::Vm(id),
        Kind::Service => Thing::Service(id),
        Kind::Route => Thing::Route(id),
    };
    if crate::screens::change_dialog::collect_canvas_removal(
        Removal {
            place: (organisation, project),
            thing,
            revision: version.clone(),
        },
        cx,
    ) {
        return Err(errors::NOTHING_CHANGED);
    }
    let client: CanaveralClient = client(cx)?;
    let read = read_version(kind, (organisation, project, id), &client);
    let write = move |version| match kind {
        Kind::Vm => client
            .delete_vm(organisation, project, id, version)
            .untyped(),
        Kind::Service => client
            .delete_service(organisation, project, id, version)
            .untyped(),
        Kind::Route => client
            .delete_route(organisation, project, id, version)
            .untyped(),
    };
    Ok(send_versioned(version, read, write, reload, cx))
}

#[cfg(test)]
mod tests {
    use canaveral_sdk::types::{PermanentRouteConfigAudience, PermanentVmConfigArchitecture};

    use super::*;
    use crate::model::{forms, service_forms::CheckEntry};

    const IMAGE: &str = "1a000000-0000-4000-8000-000000000001";
    const SECRET: &str = "2a000000-0000-4000-8000-000000000001";

    fn read_vm() -> Value {
        json!({
            "name": "build", "schemaVersion": 1, "future": { "kept": true },
            "workload": { "kind": "vm", "config": {
                "architecture": "x86_64",
                "boot": { "platform": "linux", "image": { "id": IMAGE }, "later": 1 },
                "resources": { "cpuMillicores": 1000, "memoryBytes": 1, "diskBytes": 1,
                               "gpuMemoryBytes": 0, "burst": 2 },
                "secrets": [ { "id": SECRET, "mount": "/run/secret" } ],
                "sshKeys": ["ssh-ed25519 AAAA example"], "stopped": true,
                "volumes": [],
            } },
        })
    }

    #[test]
    fn volumes_come_and_go_without_touching_the_rest_of_a_service() {
        let id = |number: u8| format!("3c000000-0000-4000-8000-0000000000{number:02x}");
        let (stays, goes, comes) = (id(1), id(2), id(3));
        let service = |first: Value, second: Value| {
            json!({ "name": "api", "later": 1, "workload": { "kind": "service", "config": {
                "replicas": 1, "containers": [
                    { "name": "api", "burst": 2, "volumes": first },
                    { "name": "side", "volumes": second },
                ],
            } } })
        };
        let read = service(
            json!([{ "id": stays, "destination": "/data", "later": true }]),
            json!([{ "id": goes, "destination": "/data" }]),
        );
        let changes = [
            (goes.parse().unwrap(), None),
            (
                comes.parse().unwrap(),
                Some(("side".into(), "/files".into())),
            ),
        ];
        let wanted = service(
            json!([{ "id": stays, "destination": "/data", "later": true }]),
            json!([{ "id": comes, "destination": "/files" }]),
        );
        assert_eq!(with_volumes(&read, &changes), wanted);
        assert_eq!(with_volumes(&read, &[]), read);
        // What is there already goes to its new folder, and is not there twice.
        let old = Some(("api".into(), "/old".into()));
        let moved = [(goes.parse().unwrap(), old)];
        let first = json!([{ "id": stays, "destination": "/data", "later": true },
                           { "id": goes, "destination": "/old" }]);
        assert_eq!(with_volumes(&read, &moved), service(first, json!([])));
    }

    #[test]
    fn a_container_that_names_no_volumes_can_get_one() {
        let service = |container: Value| {
            json!({ "workload": { "config": {
                "containers": [container, { "name": "side" }],
            } } })
        };
        let id = "3c000000-0000-4000-8000-000000000001";
        let to = Some(("api".into(), "/data".into()));
        let wanted = json!({ "name": "api", "volumes": [{ "id": id, "destination": "/data" }] });
        assert_eq!(
            with_volumes(
                &service(json!({ "name": "api" })),
                &[(id.parse().unwrap(), to)]
            ),
            service(wanted),
        );
    }

    fn entry(platform: Platform) -> VmEntry {
        VmEntry {
            name: "build".into(),
            architecture: PermanentVmConfigArchitecture::X8664,
            platform,
            image: IMAGE.parse().unwrap(),
            resources: forms::placement_amounts(["2", "1 bytes", "1 bytes", "0"]).unwrap(),
            secrets: vec![SECRET.parse().unwrap()],
            volumes: Vec::new(),
        }
    }

    #[test]
    fn an_edit_keeps_what_the_form_does_not_cover() {
        let edited = edited_vm(&read_vm(), &entry(Platform::Linux));
        let config = &edited["workload"]["config"];
        assert_eq!(config["resources"]["cpuMillicores"], 2000);
        // Fields this version does not know stay, at every level.
        assert_eq!(edited["future"], json!({ "kept": true }));
        assert_eq!(config["boot"]["later"], 1);
        assert_eq!(config["resources"]["burst"], 2);
        assert_eq!(config["secrets"][0]["mount"], "/run/secret");

        // Another platform replaces the boot, without the old one's fields.
        let windows = edited_vm(&read_vm(), &entry(Platform::Windows));
        assert_eq!(
            windows["workload"]["config"]["boot"],
            json!({ "platform": "windows", "installMedia": { "id": IMAGE },
                    "uefi": true, "vtpm": true })
        );

        // The form as read changes nothing.
        let mut same = entry(Platform::Linux);
        same.resources.cpu_millicores = 1000;
        assert_eq!(edited_vm(&read_vm(), &same), read_vm());
    }

    #[test]
    fn what_is_taken_out_of_the_json_goes() {
        let read = json!({ "name": "api", "schemaVersion": 1, "workload": { "config": {
            "internetAccess": true, "replicas": 2, "containers": [{ "a": 1, "b": 2 }] } } });
        let mut spec = json!({ "name": "api", "schemaVersion": 1, "later": 1,
            "workload": { "config": { "replicas": 3, "containers": [{ "a": 1 }] } } });
        take_out(&read, &mut spec);
        // A list replaces the one there was, so nothing is said of its parts.
        assert_eq!(
            spec,
            json!({ "name": "api", "schemaVersion": 1, "later": 1, "workload": { "config": {
                "internetAccess": null, "replicas": 3, "containers": [{ "a": 1 }] } } })
        );
        let mut same = read.clone();
        take_out(&read, &mut same);
        assert_eq!(same, read);
    }

    #[test]
    fn a_change_of_a_container_keeps_what_the_form_does_not_cover() {
        let read = json!({ "name": "web", "schemaVersion": 1, "future": 1, "workload": {
            "kind": "service", "config": { "architecture": "x86_64", "replicas": 1, "containers": [
                { "name": "proxy", "image": { "id": IMAGE }, "ports": [] },
                { "name": "web", "image": { "id": IMAGE, "later": 1 }, "command": ["/bin/web"],
                  "resources": { "cpuMillicores": 500, "memoryBytes": 1, "diskBytes": 0,
                                 "gpuMemoryBytes": 0, "burst": 2 },
                  "ports": [{ "name": "http", "port": 8080, "later": 2 }],
                  "healthCheck": { "port": "http", "intervalSeconds": 10, "timeoutSeconds": 5,
                                   "failureThreshold": 3, "later": 3 } } ] } } });
        let mut entry = ContainerEntry {
            ports: vec![("http".into(), 8080)],
            check: Some(CheckEntry {
                port: "http".into(),
                interval_seconds: 10,
                timeout_seconds: 5,
                failure_threshold: 3,
                success_threshold: DEFAULT_SUCCESSES,
            }),
        };
        // The form as read changes nothing.
        assert_eq!(edited_container(&read, 1, &entry), read);

        entry.ports = vec![("http".into(), 8081), ("metrics".into(), 9090)];
        entry.check.as_mut().unwrap().interval_seconds = 30;
        let mut expected = read.clone();
        let container = &mut expected["workload"]["config"]["containers"][1];
        container["ports"] = json!([{ "name": "http", "port": 8081, "later": 2 },
                                    { "name": "metrics", "port": 9090 }]);
        container["healthCheck"]["intervalSeconds"] = json!(30);
        assert_eq!(edited_container(&read, 1, &entry), expected);

        entry.check = None;
        expected["workload"]["config"]["containers"][1]["healthCheck"] = Value::Null;
        assert_eq!(edited_container(&read, 1, &entry), expected);

        // Its size is another change, which keeps the rest as well.
        let resize = |each| resized(&read, &(3, vec![None, each]));
        let mut expected = read.clone();
        expected["workload"]["config"]["replicas"] = json!(3);
        assert_eq!(resize(None), expected);
        expected["workload"]["config"]["containers"][1]["resources"] = json!({
            "cpuMillicores": 1000, "memoryBytes": 2, "diskBytes": 0, "gpuMemoryBytes": 0,
            "burst": 2 });
        assert_eq!(resize(Some((1000, 2))), expected);
    }

    #[test]
    fn a_route_edit_keeps_the_redirect_choice_of_its_hostname() {
        let mut entry = RouteEntry {
            name: "web".into(),
            listener: Listener::Https("app.example.com".into()),
            backend: Backend::Service {
                id: IMAGE.parse().unwrap(),
                port: "http".into(),
            },
            audience: PermanentRouteConfigAudience::MeshOnly,
        };
        let mut read = serde_json::to_value(route_spec(&entry)).unwrap();
        assert!(read["workload"]["config"]["listener"]["redirectHttp"].is_null());
        read["workload"]["config"]["listener"]["redirectHttp"] = json!(false);
        assert_eq!(edited_route(&read, &entry), read);

        entry.listener = Listener::Https("www.example.com".into());
        let listener = &edited_route(&read, &entry)["workload"]["config"]["listener"];
        assert_eq!(
            *listener,
            json!({ "hostname": "www.example.com", "kind": "https", "redirectHttp": false })
        );
        // A TCP listener has no such choice.
        entry.listener = Listener::Tcp(5432);
        let listener = &edited_route(&read, &entry)["workload"]["config"]["listener"];
        assert_eq!(*listener, json!({ "kind": "tcp", "port": 5432 }));
    }

    #[test]
    fn a_new_spec_typed_as_json_is_checked_as_the_tool_checks_it() {
        let spec = serde_json::to_value(vm_spec(&entry(Platform::Macos))).unwrap();
        assert!(known_vm(&spec).is_some());
        let mut unknown = spec.clone();
        unknown["workload"]["config"]["future"] = json!(1);
        assert!(known_vm(&unknown).is_none());
        // A null stands for a field left out.
        let mut null = spec;
        null["workload"]["config"]["future"] = Value::Null;
        assert!(known_vm(&null).is_some());

        let route = RouteEntry {
            name: "web".into(),
            listener: Listener::Tcp(5432),
            backend: Backend::Service {
                id: IMAGE.parse().unwrap(),
                port: "db".into(),
            },
            audience: PermanentRouteConfigAudience::MeshOnly,
        };
        let spec = serde_json::to_value(route_spec(&route)).unwrap();
        assert_eq!(
            spec["workload"]["config"],
            json!({ "audience": "mesh_only",
                    "backend": { "kind": "service", "port": "db", "serviceId": IMAGE },
                    "listener": { "kind": "tcp", "port": 5432 } })
        );
        assert!(known_route(&spec).is_some());
        assert_eq!(spec_object("[1]"), Err(errors::SPEC_NOT_JSON));
    }
}
