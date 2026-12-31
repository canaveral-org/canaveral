//! Service-to-replica translation. The container engine turns a committed
//! service specification and the images pulled for it into the replica it
//! launches, refusing what a host does not run.

use crate::registry::{ImageProcessRefusal, PulledImage};
use crate::spec::{is_launcher, is_model, is_secrets};
use crate::{ContainerSpec, Limits, Port, Profile, Protocol, ReplicaSpec, VolumeMount};
use canaveral_domain_container::{service_volume_destination_valid, ServiceContainer, ServiceSpec};
use std::{borrow::Cow, collections::BTreeMap};
use uuid::Uuid;

/// Why a service replica cannot be launched as specified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchRefusal {
    /// Attached volume or secret delivery is incomplete, or a member requests GPU memory.
    AttachedInputs,
    /// The image a member names is not among the pulled images, by its key.
    ImageMissing(Uuid),
    /// The pulled image's process configuration is refused.
    ImageProcess(ImageProcessRefusal),
    /// The merged argument vector fails the rule the control API applies.
    ProcessInvalid,
    /// A member's name or CPU request does not fit the engine.
    InvalidMember,
}

/// The replica for `service` from its pulled `images`, keyed by [`canaveral_domain_container::ServiceImage::key`].
/// Members are checked in order and the first refusal is returned, so a
/// caller can pull a missing image and translate again.
pub fn replica_spec(
    service: &ServiceSpec,
    images: &BTreeMap<Uuid, PulledImage>,
    process_limit: u32,
) -> Result<ReplicaSpec, LaunchRefusal> {
    replica_spec_with_volumes(service, images, process_limit, BTreeMap::new())
}

/// Translate a service using the writable mounts already bound for this
/// replica. Every declared volume must have exactly one binding that
/// honors its destination. An ID alone never synthesizes a binding.
pub fn replica_spec_with_volumes(
    service: &ServiceSpec,
    images: &BTreeMap<Uuid, PulledImage>,
    process_limit: u32,
    mounted: BTreeMap<Uuid, VolumeMount>,
) -> Result<ReplicaSpec, LaunchRefusal> {
    replica_spec_with_inputs(
        service,
        images,
        process_limit,
        mounted,
        BTreeMap::new(),
        BTreeMap::new(),
    )
}

/// What is bound for a member that names secrets.
#[derive(Clone, Debug)]
pub struct SecretMounts {
    pub directory: VolumeMount,
    /// For a member that takes a secret as an environment variable.
    pub launcher: Option<VolumeMount>,
}

impl SecretMounts {
    fn fit(&self, member: &ServiceContainer) -> bool {
        let variables = member
            .secrets
            .iter()
            .any(|secret| secret.environment_variable.is_some());
        !member.secrets.is_empty()
            && is_secrets(&self.directory)
            && self.launcher.is_some() == variables
            && self.launcher.as_ref().is_none_or(is_launcher)
    }
}

/// As [`replica_spec_with_volumes`], with what is bound for the secrets of
/// each member that names any, and the directory of the AI model of each
/// member that names one, by member name. The caller adds
/// [`ContainerSpec::secret_variables`] once it knows the names of the files.
pub fn replica_spec_with_inputs(
    service: &ServiceSpec,
    images: &BTreeMap<Uuid, PulledImage>,
    process_limit: u32,
    mut mounted: BTreeMap<Uuid, VolumeMount>,
    mut secrets: BTreeMap<String, SecretMounts>,
    mut models: BTreeMap<String, VolumeMount>,
) -> Result<ReplicaSpec, LaunchRefusal> {
    let mut containers = Vec::with_capacity(service.containers.len());
    for member in &service.containers {
        let secrets = secrets.remove(&member.name);
        let model = models.remove(&member.name);
        if member.secrets.is_empty() != secrets.is_none()
            || !secrets.as_ref().is_none_or(|mounts| mounts.fit(member))
            || member.model.is_none() != model.is_none()
            || !model.as_ref().is_none_or(is_model)
            || member.resources.gpu_memory_bytes != 0
        {
            return Err(LaunchRefusal::AttachedInputs);
        }
        let temporary_folders = member.temporary_folders.as_deref().unwrap_or_default();
        let volumes = member
            .volumes
            .iter()
            .map(|volume| {
                let mount = mounted
                    .remove(&volume.id)
                    .ok_or(LaunchRefusal::AttachedInputs)?;
                if mount.read_only
                    || !service_volume_destination_valid(&mount.destination)
                    || volume
                        .destination
                        .as_ref()
                        .is_some_and(|path| path != &mount.destination)
                {
                    return Err(LaunchRefusal::AttachedInputs);
                }
                Ok(mount)
            })
            .collect::<Result<Vec<_>, _>>()?;
        // The storage engine chose a destination that the service left out, so
        // the whole set is checked again.
        if !canaveral_domain_container::folders_valid(
            volumes
                .iter()
                .map(|mount| &mount.destination)
                .chain(temporary_folders)
                .map(String::as_str),
        ) {
            return Err(LaunchRefusal::AttachedInputs);
        }
        let image = images
            .get(&member.image.key())
            .ok_or(LaunchRefusal::ImageMissing(member.image.key()))?;
        // An engine has its own command, volume and health check, so what the
        // image declares for them does not apply.
        let process = match &service.engine {
            Some(_) => image.process_without_defaults().map(Cow::Owned),
            None => image.checked_process().map(Cow::Borrowed),
        };
        let launch = match process {
            Ok(process) => Ok(process),
            Err(ImageProcessRefusal::Volumes) => image
                .process_for_mounts(&volumes, temporary_folders)
                .map(Cow::Owned),
            Err(refusal) => Err(refusal),
        }
        .map_err(LaunchRefusal::ImageProcess)?;
        // The Kubernetes override rule over the verified image config. The merged vector
        // is checked again with the rule the control API applies.
        let command = member.launch_arguments(&launch.entrypoint, &launch.cmd);
        if !canaveral_domain_container::start_arguments_valid(&command) {
            return Err(LaunchRefusal::ProcessInvalid);
        }
        let mut environment = launch.environment.clone();
        environment.extend(
            member
                .environment
                .iter()
                .flatten()
                .map(|variable| (variable.name.clone(), variable.value.clone())),
        );
        if command
            .first()
            .is_some_and(|program| !program.contains('/'))
        {
            environment
                .entry("PATH".into())
                .or_insert_with(|| crate::spec::DEFAULT_PATH.into());
        }
        containers.push(ContainerSpec {
            name: member
                .name
                .clone()
                .try_into()
                .map_err(|_| LaunchRefusal::InvalidMember)?,
            image: image.image_digest().clone(),
            command,
            working_directory: launch.working_directory.clone(),
            environment,
            limits: Limits {
                cpu_millis: member
                    .resources
                    .cpu_millicores
                    .try_into()
                    .map_err(|_| LaunchRefusal::InvalidMember)?,
                memory_bytes: member.resources.memory_bytes,
                processes: process_limit,
            },
            ports: member
                .ports
                .iter()
                .map(|port| Port {
                    number: port.port,
                    protocol: Protocol::Tcp,
                })
                .collect(),
            secret_variables: BTreeMap::new(),
            volumes: volumes
                .into_iter()
                .chain(
                    secrets.into_iter().flat_map(|mounts| {
                        std::iter::once(mounts.directory).chain(mounts.launcher)
                    }),
                )
                .chain(model)
                .collect(),
            temporary_folders: temporary_folders.to_vec(),
            secrets: Vec::new(),
            profile: service
                .engine
                .clone()
                .map_or(Profile::Standard, Profile::Plugin),
        });
    }
    if !mounted.is_empty() || !secrets.is_empty() || !models.is_empty() {
        return Err(LaunchRefusal::AttachedInputs);
    }
    Ok(ReplicaSpec { containers })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{fixture_image_with_process, ImageProcess, RegistryProject};
    use canaveral_domain_cluster::Resources;
    use canaveral_domain_container::{
        RestartPolicy, ServiceContainer, ServiceModelRef, ServicePort, ServiceVolumeRef,
    };
    use canaveral_domain_foundation::{ImageRef, SecretRef};

    const IMAGE: Uuid = Uuid::from_u128(7);

    fn member(name: &str) -> ServiceContainer {
        ServiceContainer {
            name: name.into(),
            image: ImageRef { id: IMAGE }.into(),
            resources: Resources {
                cpu_millicores: 250,
                memory_bytes: 64 << 20,
                ..Default::default()
            },
            ports: vec![ServicePort {
                name: "http".into(),
                port: 8080,
                clients: None,
            }],
            health_check: None,
            restart_policy: RestartPolicy::OnFailure,
            volumes: Vec::new(),
            secrets: Vec::new(),
            command: None,
            args: Some(vec!["--port".into(), "8080".into()]),
            environment: None,
            model: None,
            temporary_folders: None,
        }
    }

    fn service(containers: Vec<ServiceContainer>) -> ServiceSpec {
        ServiceSpec {
            architecture: "x86_64".into(),
            containers,
            replicas: 1,
            engine: None,
            stopped: false,
            internet_access: false,
        }
    }

    fn images(process: Result<ImageProcess, ImageProcessRefusal>) -> BTreeMap<Uuid, PulledImage> {
        let project = RegistryProject {
            organisation: Uuid::from_u128(1).try_into().unwrap(),
            project: Uuid::from_u128(2).try_into().unwrap(),
        };
        let digest = format!("registry.example/acme/app@sha256:{}", "a".repeat(64))
            .try_into()
            .unwrap();
        BTreeMap::from([(IMAGE, fixture_image_with_process(project, digest, process))])
    }

    fn process() -> ImageProcess {
        ImageProcess {
            entrypoint: vec!["/bin/server".into()],
            cmd: vec!["--default".into()],
            environment: BTreeMap::from([("MODE".into(), "production".into())]),
            working_directory: None,
        }
    }

    #[test]
    fn a_member_launches_its_image_process_with_the_declared_override() {
        let replica =
            replica_spec(&service(vec![member("web")]), &images(Ok(process())), 64).unwrap();
        let [container] = replica.containers.as_slice() else {
            panic!("one member");
        };
        assert_eq!(container.name.as_str(), "web");
        assert!(container.image.as_str().ends_with(&"a".repeat(64)));
        assert_eq!(container.command, ["/bin/server", "--port", "8080"]);
        assert_eq!(container.environment["MODE"], "production");
        assert_eq!(
            container.limits,
            Limits {
                cpu_millis: 250,
                memory_bytes: 64 << 20,
                processes: 64,
            }
        );
        assert_eq!(
            container.ports,
            [Port {
                number: 8080,
                protocol: Protocol::Tcp,
            }]
        );
        assert!(container.volumes.is_empty() && container.secrets.is_empty());
    }

    /// A container finds a program without a path along `PATH`. The host
    /// adds one only then, so containers that already run stay the same.
    #[test]
    fn a_program_without_a_path_starts_in_the_image_directory() {
        let launch = |program: &str, path: Option<&str>| {
            let mut process = process();
            process.entrypoint = vec![program.into()];
            process.working_directory = Some("/srv/app".into());
            if let Some(path) = path {
                process.environment.insert("PATH".into(), path.into());
            }
            let spec = replica_spec(&service(vec![member("web")]), &images(Ok(process)), 64);
            let mut spec = spec.unwrap();
            assert!(spec.validate());
            spec.containers.remove(0)
        };
        let bare = launch("server", None);
        assert_eq!(bare.command[0], "server");
        assert_eq!(bare.working_directory.as_deref(), Some("/srv/app"));
        assert_eq!(bare.environment["PATH"], crate::spec::DEFAULT_PATH);
        assert_eq!(launch("server", Some("/opt")).environment["PATH"], "/opt");
        for program in ["/bin/server", "./server"] {
            assert!(!launch(program, None).environment.contains_key("PATH"));
        }
        // Arguments of the service take the place of the image's `Cmd`.
        let mut shell = process();
        (shell.entrypoint, shell.cmd) = (Vec::new(), vec!["/bin/sh".into()]);
        let mut web = member("web");
        (web.command, web.args) = (None, Some(vec!["sleep".into(), "100".into()]));
        let spec = replica_spec(&service(vec![web]), &images(Ok(shell)), 64).unwrap();
        assert_eq!(spec.containers[0].command, ["sleep", "100"]);
        assert_eq!(
            spec.containers[0].environment["PATH"],
            crate::spec::DEFAULT_PATH
        );
    }

    /// The service's own value wins over the image's, and the image keeps
    /// every variable the service does not name.
    #[test]
    fn a_service_variable_replaces_the_image_variable_of_the_same_name() {
        let mut member = member("web");
        member.environment = Some(
            [("MODE", "staging"), ("GREETING", "hello")]
                .map(
                    |(name, value)| canaveral_domain_container::EnvironmentVariable {
                        name: name.into(),
                        value: value.into(),
                    },
                )
                .into(),
        );
        let mut process = process();
        process.environment.insert("PATH".into(), "/bin".into());
        let replica = replica_spec(&service(vec![member]), &images(Ok(process)), 64).unwrap();
        assert_eq!(
            replica.containers[0].environment,
            [("GREETING", "hello"), ("MODE", "staging"), ("PATH", "/bin")]
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .into()
        );
    }

    #[test]
    fn a_registry_image_launches_from_the_pull_under_its_key() {
        let image = canaveral_domain_container::ServiceImage::Registry(
            canaveral_domain_container::RegistryImageRef {
                registry: "registry.example".into(),
                repository: "acme/app".into(),
                digest: format!("sha256:{}", "a".repeat(64)),
                tag: None,
            },
        );
        let mut member = member("web");
        member.image = image.clone();
        let service = service(vec![member]);
        let mut pulled = images(Ok(process()));
        assert_eq!(
            replica_spec(&service, &pulled, 64).err(),
            Some(LaunchRefusal::ImageMissing(image.key()))
        );
        let only = pulled.remove(&IMAGE).unwrap();
        pulled.insert(image.key(), only);
        assert!(replica_spec(&service, &pulled, 64).is_ok());
    }

    #[test]
    fn attached_inputs_are_refused_before_the_image_is_needed() {
        let mut with_volume = member("web");
        with_volume.volumes.push(ServiceVolumeRef {
            id: Uuid::from_u128(3),
            destination: None,
        });
        let mut with_secret = member("web");
        with_secret.secrets.push(
            SecretRef {
                id: Uuid::from_u128(4),
            }
            .into(),
        );
        let mut with_gpu = member("web");
        with_gpu.resources.gpu_memory_bytes = 1;
        let mut with_model = member("web");
        with_model.model = Some(ServiceModelRef {
            id: Uuid::from_u128(5),
        });
        for member in [with_volume, with_secret, with_gpu, with_model] {
            assert_eq!(
                replica_spec(&service(vec![member]), &BTreeMap::new(), 64).err(),
                Some(LaunchRefusal::AttachedInputs)
            );
        }
    }

    #[test]
    fn a_member_with_secrets_needs_exactly_its_own_directory() {
        let mut web = member("web");
        web.secrets.push(
            SecretRef {
                id: Uuid::from_u128(4),
            }
            .into(),
        );
        let mount = |destination: &str, read_only| VolumeMount {
            attachment: crate::AttachmentId(Uuid::from_u128(8).try_into().unwrap()),
            destination: destination.into(),
            read_only,
        };
        let launch = |member: &ServiceContainer, bound: &[(&str, VolumeMount)]| {
            replica_spec_with_inputs(
                &service(vec![member.clone()]),
                &images(Ok(process())),
                64,
                BTreeMap::new(),
                bound
                    .iter()
                    .map(|(name, mount)| {
                        let mounts = SecretMounts {
                            directory: mount.clone(),
                            launcher: None,
                        };
                        ((*name).to_owned(), mounts)
                    })
                    .collect(),
                BTreeMap::new(),
            )
        };
        let own = mount(crate::SECRETS_DIRECTORY, true);
        let replica = launch(&web, &[("web", own.clone())]).unwrap();
        assert_eq!(replica.containers[0].volumes, std::slice::from_ref(&own));
        for bound in [
            vec![],
            vec![("worker", own.clone())],
            vec![("web", own.clone()), ("worker", own.clone())],
            vec![("web", mount(crate::SECRETS_DIRECTORY, false))],
            vec![("web", mount("/data", true))],
        ] {
            assert_eq!(launch(&web, &bound), Err(LaunchRefusal::AttachedInputs));
        }
        let plain = member("web");
        assert_eq!(
            launch(&plain, &[("web", own)]),
            Err(LaunchRefusal::AttachedInputs)
        );
    }

    #[test]
    fn a_member_with_a_model_needs_exactly_its_own_directory() {
        let mount = |destination: &str, read_only| VolumeMount {
            attachment: crate::AttachmentId(Uuid::from_u128(8).try_into().unwrap()),
            destination: destination.into(),
            read_only,
        };
        let launch = |member: &ServiceContainer, secret: Option<&VolumeMount>, bound: &[_]| {
            let secret = secret.map(|directory| SecretMounts {
                directory: directory.clone(),
                launcher: None,
            });
            let models = bound
                .iter()
                .map(|(name, mount): &(&str, VolumeMount)| ((*name).to_owned(), mount.clone()));
            replica_spec_with_inputs(
                &service(vec![member.clone()]),
                &images(Ok(process())),
                64,
                BTreeMap::new(),
                secret
                    .map(|mounts| ("web".into(), mounts))
                    .into_iter()
                    .collect(),
                models.collect(),
            )
        };
        let mut web = member("web");
        web.model = Some(ServiceModelRef {
            id: Uuid::from_u128(5),
        });
        let own = mount(crate::MODEL_DIRECTORY, true);
        let replica = launch(&web, None, &[("web", own.clone())]).unwrap();
        assert_eq!(replica.containers[0].volumes, std::slice::from_ref(&own));
        let secrets = mount(crate::SECRETS_DIRECTORY, true);
        for bound in [
            vec![],
            vec![("worker", own.clone())],
            vec![("web", own.clone()), ("worker", own.clone())],
            vec![("web", mount(crate::MODEL_DIRECTORY, false))],
            vec![("web", mount("/data", true))],
            vec![("web", secrets.clone())],
        ] {
            let launched = launch(&web, None, &bound);
            assert_eq!(launched, Err(LaunchRefusal::AttachedInputs), "{bound:?}");
        }
        let given = [("web", own.clone())];
        assert_eq!(
            launch(&member("web"), None, &given),
            Err(LaunchRefusal::AttachedInputs)
        );
        // It is not a volume of the service, and it never stands in for one.
        let bindings = [(None, "web", &own)];
        let mounts = crate::attached_volumes::service_mounts(&service(vec![web.clone()]), bindings);
        assert!(mounts.unwrap().is_empty());

        // With secrets as well it needs both.
        web.secrets.push(
            SecretRef {
                id: Uuid::from_u128(4),
            }
            .into(),
        );
        let replica = launch(&web, Some(&secrets), &given).unwrap();
        assert_eq!(
            replica.containers[0].volumes,
            [secrets.clone(), own.clone()]
        );
        for (secret, bound) in [
            (None, &given[..]),
            (Some(&secrets), &[]),
            (Some(&own), &given),
        ] {
            assert_eq!(
                launch(&web, secret, bound),
                Err(LaunchRefusal::AttachedInputs)
            );
        }
    }

    #[test]
    fn a_secret_as_a_variable_starts_through_the_launcher() {
        let mount = |id, destination: &str| VolumeMount {
            attachment: crate::AttachmentId(Uuid::from_u128(id).try_into().unwrap()),
            destination: destination.into(),
            read_only: true,
        };
        let directory = mount(8, crate::SECRETS_DIRECTORY);
        let own = mount(9, crate::LAUNCHER_DIRECTORY);
        let mut web = member("web");
        web.secrets
            .push(canaveral_domain_container::ServiceSecretRef {
                id: Uuid::from_u128(4),
                environment_variable: Some("TOKEN".into()),
            });
        let launch = |member: &ServiceContainer, launcher: Option<&VolumeMount>| {
            let mounts = SecretMounts {
                directory: directory.clone(),
                launcher: launcher.cloned(),
            };
            replica_spec_with_inputs(
                &service(vec![member.clone()]),
                &images(Ok(process())),
                64,
                BTreeMap::new(),
                [("web".into(), mounts)].into(),
                BTreeMap::new(),
            )
        };
        for launcher in [None, Some(&directory)] {
            assert_eq!(launch(&web, launcher), Err(LaunchRefusal::AttachedInputs));
        }
        let mut replica = launch(&web, Some(&own)).unwrap();
        // Nothing starts before the names of the files are known.
        assert!(!replica.validate());
        let program = replica.containers[0].command.clone();
        replica.containers[0].secret_variables = [("TOKEN".into(), "api-token".into())].into();
        assert!(replica.validate());
        assert_eq!(
            replica.containers[0].process(),
            [
                &[
                    "/run/canaveral/launch".to_owned(),
                    "TOKEN=/run/secrets/api-token".into(),
                    "--".into()
                ],
                &program[..]
            ]
            .concat()
        );
        for (name, file) in [("TO=KEN", "api-token"), ("TOKEN", "../key"), ("TOKEN", "")] {
            replica.containers[0].secret_variables = [(name.into(), file.into())].into();
            assert!(!replica.validate(), "{name} {file}");
        }
        // Without a variable there is no launcher.
        web.secrets[0].environment_variable = None;
        assert_eq!(launch(&web, Some(&own)), Err(LaunchRefusal::AttachedInputs));
        let plain = launch(&web, None).unwrap();
        assert!(plain.validate());
        assert_eq!(plain.containers[0].process(), program);
    }

    #[test]
    fn service_mounts_survive_image_lookup_and_require_the_exact_writer_set() {
        use crate::attached_volumes::service_mounts;
        let mut web = member("web");
        let mut worker = member("worker");
        let data = Uuid::from_u128(3);
        let cache = Uuid::from_u128(4);
        for (container, id) in [(&mut web, data), (&mut worker, cache)] {
            container.volumes.push(ServiceVolumeRef {
                id,
                destination: Some("/data".into()),
            });
        }
        let spec = service(vec![web, worker]);
        let pin = |id| VolumeMount {
            attachment: crate::AttachmentId(Uuid::from_u128(id).try_into().unwrap()),
            destination: "/data".into(),
            read_only: false,
        };
        let first = pin(8);
        let second = pin(9);
        let a = (Some(data), "web", &first);
        let b = (Some(cache), "worker", &second);
        let mounts = service_mounts(&spec, [b, a]).unwrap();
        assert_eq!(
            replica_spec_with_volumes(&spec, &BTreeMap::new(), 64, mounts.clone()),
            Err(LaunchRefusal::ImageMissing(IMAGE))
        );
        let replica = replica_spec_with_volumes(&spec, &images(Ok(process())), 64, mounts).unwrap();
        assert_eq!(replica.containers[0].volumes, std::slice::from_ref(&first));
        assert_eq!(replica.containers[1].volumes, std::slice::from_ref(&second));

        // The secrets of a member are not one of its volumes.
        let secrets = VolumeMount {
            destination: crate::SECRETS_DIRECTORY.into(),
            read_only: true,
            ..first.clone()
        };
        assert_eq!(
            service_mounts(&spec, [a, (None, "web", &secrets), b]).unwrap(),
            service_mounts(&spec, [a, b]).unwrap()
        );
        assert!(service_mounts(&spec, [a, b, (Some(data), "web", &secrets)]).is_err());

        // A standalone directory at the right path is not a service writer.
        let read_only = VolumeMount {
            read_only: true,
            ..first.clone()
        };
        let moved = VolumeMount {
            destination: "/other".into(),
            ..first.clone()
        };
        for invalid in [
            vec![],
            vec![a],
            vec![a, b, a],
            vec![a, a],
            vec![(None, "web", &first), b],
            vec![
                (Some(cache), "web", &first),
                (Some(data), "worker", &second),
            ],
            vec![(Some(data), "web", &read_only), b],
            vec![(Some(data), "web", &moved), b],
        ] {
            assert!(service_mounts(&spec, invalid).is_err());
        }
        let mut legacy = spec.clone();
        legacy.containers[0].volumes[0].destination = None;
        assert!(service_mounts(&legacy, [a, b]).is_err());
    }

    #[test]
    fn a_replica_uses_exactly_one_writable_binding_per_declared_volume() {
        let volume_id = Uuid::from_u128(3);
        let mut web = member("web");
        web.volumes.push(ServiceVolumeRef {
            id: volume_id,
            destination: None,
        });
        let spec = service(vec![web.clone(), member("worker")]);
        let images = images(Ok(process()));
        let mount = VolumeMount {
            attachment: crate::AttachmentId(Uuid::from_u128(8).try_into().unwrap()),
            destination: "/data".into(),
            read_only: false,
        };
        let with_binding = |spec: &ServiceSpec, mount| {
            replica_spec_with_volumes(spec, &images, 64, BTreeMap::from([(volume_id, mount)]))
        };
        let replica = with_binding(&spec, mount.clone()).unwrap();
        assert_eq!(replica.containers[0].volumes, std::slice::from_ref(&mount));
        assert!(replica.containers[1].volumes.is_empty());
        assert_eq!(
            with_binding(
                &spec,
                VolumeMount {
                    read_only: true,
                    ..mount.clone()
                }
            )
            .err(),
            Some(LaunchRefusal::AttachedInputs)
        );
        let mut other = web.clone();
        other.name = "other".into();
        assert_eq!(
            with_binding(&service(vec![web, other]), mount.clone()).err(),
            Some(LaunchRefusal::AttachedInputs)
        );
        assert_eq!(
            with_binding(&service(vec![member("web")]), mount).err(),
            Some(LaunchRefusal::AttachedInputs)
        );
    }

    #[test]
    fn a_binding_must_match_the_declared_guest_destination() {
        let volume_id = Uuid::from_u128(3);
        let mut web = member("web");
        web.volumes.push(ServiceVolumeRef {
            id: volume_id,
            destination: Some("/data".into()),
        });
        let images = images(Ok(process()));
        let mount = |destination: &str| VolumeMount {
            attachment: crate::AttachmentId(Uuid::from_u128(8).try_into().unwrap()),
            destination: destination.into(),
            read_only: false,
        };
        let launch = |member, bindings| {
            replica_spec_with_volumes(&service(vec![member]), &images, 64, bindings)
        };
        let bound = |path| BTreeMap::from([(volume_id, mount(path))]);
        let replica = launch(web.clone(), bound("/data")).unwrap();
        assert_eq!(replica.containers[0].volumes, vec![mount("/data")]);
        for bindings in [
            BTreeMap::new(),
            bound("/other"),
            BTreeMap::from([(Uuid::from_u128(4), mount("/data"))]),
        ] {
            assert_eq!(
                launch(web.clone(), bindings).err(),
                Some(LaunchRefusal::AttachedInputs)
            );
        }
        // A legacy ID-only reference cannot take the same destination.
        let mut conflict = web.clone();
        let other_id = Uuid::from_u128(5);
        conflict.volumes.push(ServiceVolumeRef {
            id: other_id,
            destination: None,
        });
        let mut bindings = bound("/data");
        let mut other = mount("/data");
        other.attachment = crate::AttachmentId(Uuid::from_u128(9).try_into().unwrap());
        bindings.insert(other_id, other);
        assert_eq!(
            launch(conflict, bindings).err(),
            Some(LaunchRefusal::AttachedInputs)
        );

        web.volumes[0].destination = Some("/proc".into());
        assert_eq!(
            launch(web, bound("/proc")).err(),
            Some(LaunchRefusal::AttachedInputs)
        );
    }

    #[test]
    fn a_temporary_folder_stands_in_for_a_directory_the_image_declares() {
        let mut member = member("web");
        member.temporary_folders = Some(vec!["/var/cache/app".into()]);
        let images = images(Ok(process()));
        let volume = Uuid::from_u128(3);
        let launch = |bound: Option<&str>| {
            let mut member = member.clone();
            let bindings = bound.map(|path| {
                member.volumes.push(ServiceVolumeRef {
                    id: volume,
                    destination: None,
                });
                let mount = VolumeMount {
                    attachment: crate::AttachmentId(Uuid::from_u128(8).try_into().unwrap()),
                    destination: path.into(),
                    read_only: false,
                };
                (volume, mount)
            });
            let service = service(vec![member]);
            replica_spec_with_volumes(&service, &images, 64, bindings.into_iter().collect())
        };
        let spec = launch(None).unwrap();
        assert!(spec.validate());
        assert_eq!(spec.containers[0].temporary_folders, ["/var/cache/app"]);
        assert!(launch(Some("/var/lib/app")).is_ok());
        // The storage engine's choice may not hide it, or be hidden by it.
        for path in ["/var/cache", "/var/cache/app", "/var/cache/app/x"] {
            assert_eq!(
                launch(Some(path)).err(),
                Some(LaunchRefusal::AttachedInputs)
            );
        }
    }

    #[test]
    fn a_missing_image_names_the_first_member_that_needs_it() {
        let mut later = member("worker");
        later.volumes.push(ServiceVolumeRef {
            id: Uuid::from_u128(3),
            destination: None,
        });
        // Members are checked in order: the first one's image is missing
        // before the second one's attached inputs are seen.
        assert_eq!(
            replica_spec(&service(vec![member("web"), later]), &BTreeMap::new(), 64).err(),
            Some(LaunchRefusal::ImageMissing(IMAGE))
        );
    }

    #[test]
    fn a_refused_image_process_names_its_field() {
        assert_eq!(
            replica_spec(
                &service(vec![member("web")]),
                &images(Err(ImageProcessRefusal::WorkingDirectory)),
                64
            )
            .err(),
            Some(LaunchRefusal::ImageProcess(
                ImageProcessRefusal::WorkingDirectory
            ))
        );
    }

    #[test]
    fn an_invalid_merged_process_is_refused() {
        let mut empty = member("web");
        empty.command = Some(Vec::new());
        empty.args = Some(Vec::new());
        assert_eq!(
            replica_spec(&service(vec![empty]), &images(Ok(process())), 64).err(),
            Some(LaunchRefusal::ProcessInvalid)
        );
    }

    #[test]
    fn a_member_the_engine_cannot_name_or_limit_is_refused() {
        let mut too_much_cpu = member("web");
        too_much_cpu.resources.cpu_millicores = u64::from(u32::MAX) + 1;
        for member in [member("Web Server"), too_much_cpu] {
            assert_eq!(
                replica_spec(&service(vec![member]), &images(Ok(process())), 64).err(),
                Some(LaunchRefusal::InvalidMember)
            );
        }
    }
}
