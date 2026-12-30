//! The server Canaveral runs for a database: one container from a pinned
//! image, on one volume.
//!
//! The API takes the recipe from the engine's plugin when somebody creates or
//! starts a database and commits it whole. Voters of different versions
//! therefore store the same service, whatever plugins their own binary has.

use super::*;
use canaveral_plugin::{Data, Plugin};

/// A complete server: everything an apply needs that is not in the database's
/// own settings.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatabaseLaunch {
    pub engine_version: String,
    pub engine: PluginName,
    pub image: ServiceImage,
    /// One manifest of that image per architecture, so a start needs no
    /// lookup first.
    pub images: Vec<RegistryImageDescriptor>,
    /// The process. Apply adds the memory and the volume size in bytes.
    pub command: Vec<String>,
    pub port: ServicePort,
    /// Where the volume appears in the container.
    pub data: String,
}

impl DatabaseLaunch {
    /// The recipe of `plugin`, unless it runs no server or keeps no data. One
    /// that needs something else first has none either: the recipe does not
    /// carry that yet, so it could be placed where the need is not met.
    pub fn of(plugin: &Plugin) -> Option<Self> {
        let server = plugin.server.filter(|_| plugin.needs.is_empty())?;
        let Data::OneWriter { folder } = plugin.data else {
            return None;
        };
        let end = plugin.endpoints.first()?;
        let image = &server.image;
        let blob = |blob: canaveral_plugin::Blob, media_type: &str| RegistryBlob {
            digest: blob.digest.into(),
            size: blob.size,
            media_type: media_type.into(),
        };
        let manifest = |found, platform| RegistryImageDescriptor {
            name: RegistryRepository {
                registry: image.endpoint.into(),
                repository: image.repository.into(),
            },
            root: blob(image.index, "application/vnd.oci.image.index.v1+json"),
            manifest: blob(found, "application/vnd.oci.image.manifest.v1+json"),
            platform,
        };
        Some(Self {
            engine_version: server.version.into(),
            engine: PluginName::new(plugin.name).ok()?,
            image: ServiceImage::Registry(RegistryImageRef {
                registry: image.registry.into(),
                repository: image.repository.into(),
                digest: image.index.digest.into(),
                tag: Some(image.tag.into()),
            }),
            images: vec![
                manifest(image.amd64, RegistryPlatform::Amd64),
                manifest(image.arm64, RegistryPlatform::Arm64),
            ],
            command: server.command.iter().map(|&part| part.into()).collect(),
            port: ServicePort {
                name: end.name.into(),
                port: end.port,
                clients: None,
            },
            data: folder.into(),
        })
    }

    /// The manifest of the image for a host's architecture.
    pub fn image_for(&self, architecture: &str) -> Option<&RegistryImageDescriptor> {
        self.images
            .iter()
            .find(|pin| pin.valid(architecture) && self.image.is_pinned_by(pin))
    }

    /// The service that runs this server on a host of `architecture`.
    pub fn service(
        &self,
        architecture: &str,
        volume_id: Uuid,
        cpu_millicores: u64,
        memory_bytes: u64,
        size_bytes: u64,
    ) -> ServiceSpec {
        let mut command = self.command.clone();
        command.extend([memory_bytes.to_string(), size_bytes.to_string()]);
        ServiceSpec {
            architecture: architecture.into(),
            replicas: 1,
            engine: Some(self.engine.clone()),
            stopped: false,
            internet_access: false,
            containers: vec![ServiceContainer {
                name: "server".into(),
                image: self.image.clone(),
                resources: Resources {
                    cpu_millicores,
                    memory_bytes,
                    ..Resources::default()
                },
                ports: vec![self.port.clone()],
                health_check: Some(HealthCheck {
                    start_period_seconds: 0,
                    port: self.port.name.clone(),
                    interval_seconds: 5,
                    timeout_seconds: 3,
                    failure_threshold: 3,
                    success_threshold: 1,
                    path: None,
                }),
                model: None,
                restart_policy: RestartPolicy::Always,
                volumes: vec![ServiceVolumeRef {
                    id: volume_id,
                    destination: Some(self.data.clone()),
                }],
                secrets: Vec::new(),
                temporary_folders: None,
                command: Some(command),
                args: None,
                environment: None,
            }],
        }
    }
}
