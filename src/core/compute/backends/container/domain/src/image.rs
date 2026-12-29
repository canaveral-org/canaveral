//! What a service container runs: its image and its environment variables.

use crate::{
    HealthCheck, RegistryImageDescriptor, ServiceContainer, ServiceEngine, ServiceSpec,
    SERVICE_FOLDERS_FEATURE,
};
use canaveral_domain_foundation::{Fingerprint, ImageRef};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

/// The name people use for Docker Hub, and the host that serves its images.
const DOCKER_HUB: &str = "docker.io";
const DOCKER_HUB_ENDPOINT: &str = "registry-1.docker.io";

pub const MAX_ENVIRONMENT_VARIABLES: usize = 64;
const MAX_ENVIRONMENT_NAME_BYTES: usize = 128;
const MAX_ENVIRONMENT_VALUE_BYTES: usize = 4096;
/// Most bytes in all names and values of one container together.
pub const MAX_ENVIRONMENT_BYTES: usize = 16 * 1024;

/// A host with this feature launches a service that names its image by
/// registry, repository and digest.
pub const SERVICE_IMAGE_FEATURE: &str = "service_image";
/// A host with this feature passes a service's own environment variables.
pub const SERVICE_ENVIRONMENT_FEATURE: &str = "service_environment";
/// A host with this feature runs the server of a PostgreSQL database.
pub const POSTGRESQL_FEATURE: &str = "postgresql";
/// A host with this feature gives a service internet access when it asks.
pub const SERVICE_INTERNET_FEATURE: &str = "service_internet";
/// A host reports this only while it has a checked internet connection ready
/// for a service that asks. It comes and goes, so a host without it is not
/// outdated.
pub const INTERNET_READY_FEATURE: &str = "internet_ready";
/// A host with this feature gives a container the secrets it names, as files.
pub const SERVICE_SECRETS_FEATURE: &str = "service_secrets";
/// A host with this feature asks an HTTP path for a service's health.
pub const SERVICE_HTTP_CHECK_FEATURE: &str = "service_http_check";
/// A host with this feature gives a container the files of an AI model.
pub const SERVICE_MODEL_FEATURE: &str = "service_model";
/// A host with this feature also sets the environment variables that secrets
/// are named for.
pub const SERVICE_SECRET_ENVIRONMENT_FEATURE: &str = "service_secret_environment";
/// A host executor with this feature keeps its containers through a change of
/// the control nodes and starts them under several. No spec asks for it.
pub const EXECUTOR_CONTROL_CHANGE_FEATURE: &str = "executor_control_change";
/// A control node with this feature leaves its volumes to its host executor.
/// The first control node serves its own and never reports it, so that no two
/// processes serve one volume.
pub const EXECUTOR_VOLUMES_FEATURE: &str = "executor_volumes";
/// The features this version's host executor carries out in full.
pub const SERVICE_FEATURES: [&str; 10] = [
    EXECUTOR_CONTROL_CHANGE_FEATURE,
    POSTGRESQL_FEATURE,
    SERVICE_ENVIRONMENT_FEATURE,
    SERVICE_FOLDERS_FEATURE,
    SERVICE_HTTP_CHECK_FEATURE,
    SERVICE_IMAGE_FEATURE,
    SERVICE_INTERNET_FEATURE,
    SERVICE_MODEL_FEATURE,
    SERVICE_SECRET_ENVIRONMENT_FEATURE,
    SERVICE_SECRETS_FEATURE,
];

/// The image of one service container.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ServiceImage {
    Registry(RegistryImageRef),
    /// An ID that the control node's import file binds to a digest.
    Imported(ImageRef),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryImageRef {
    pub registry: String,
    pub repository: String,
    pub digest: String,
    /// What a person typed. Shown only, never resolved again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

impl From<ImageRef> for ServiceImage {
    fn from(image: ImageRef) -> Self {
        Self::Imported(image)
    }
}

impl ServiceImage {
    /// The key of this image among a generation's pins. A registry image
    /// has no ID of its own, so its key is derived from what it pins.
    pub fn key(&self) -> Uuid {
        match self {
            Self::Imported(image) => image.id,
            Self::Registry(image) => {
                let identity = serde_json::to_vec(&(
                    "service-image-v1",
                    &image.registry,
                    &image.repository,
                    &image.digest,
                ))
                .expect("image identity");
                let digest = Fingerprint::of(&identity).bytes();
                uuid::Builder::from_custom_bytes(digest[..16].try_into().expect("digest prefix"))
                    .into_uuid()
            }
        }
    }

    /// Whether `pin` is this image. The control node's import file vouches
    /// for an imported one.
    pub fn is_pinned_by(&self, pin: &RegistryImageDescriptor) -> bool {
        match self {
            Self::Imported(_) => true,
            Self::Registry(image) => {
                pin.name.registry == image.endpoint()
                    && pin.name.repository == image.repository
                    && pin.root.digest == image.digest
            }
        }
    }

    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Imported(image) => !image.id.is_nil(),
            Self::Registry(image) => image.valid(),
        }
    }
}

impl std::fmt::Display for ServiceImage {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Imported(image) => write!(out, "image {}", image.id),
            Self::Registry(image) => write!(
                out,
                "{}/{}@{}",
                image.registry, image.repository, image.digest
            ),
        }
    }
}

/// An image as a person types it, such as `nginx:1.29` or
/// `ghcr.io/acme/app@sha256:…`.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ImageName {
    pub registry: String,
    pub repository: String,
    pub tag: Option<String>,
    /// With a digest, the tag is only what the person typed beside it.
    pub digest: Option<String>,
}

impl ImageName {
    /// Reads a name the way container tools do: without a registry it is on
    /// Docker Hub, and without a tag or digest it is `latest`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.len() > 512 {
            return None;
        }
        let (rest, digest) = match text.split_once('@') {
            Some((rest, digest)) => (rest, Some(digest.to_owned())),
            None => (text, None),
        };
        // A colon after the last slash starts a tag. One before it is a port.
        let (path, tag) = match rest.rsplit_once(':') {
            Some((path, tag)) if !tag.contains('/') => (path, Some(tag.to_owned())),
            _ => (rest, None),
        };
        let (registry, repository) = match path.split_once('/') {
            Some((first, rest)) if first.contains(['.', ':']) || first == "localhost" => {
                (first, rest)
            }
            _ => (DOCKER_HUB, path),
        };
        let registry = match registry {
            DOCKER_HUB_ENDPOINT | "index.docker.io" => DOCKER_HUB,
            other => other,
        };
        let repository = if registry == DOCKER_HUB && !repository.contains('/') {
            format!("library/{repository}")
        } else {
            repository.to_owned()
        };
        let name = Self {
            registry: registry.to_owned(),
            repository,
            tag: tag.or_else(|| digest.is_none().then(|| "latest".into())),
            digest,
        };
        let some_digest = format!("sha256:{}", "0".repeat(64));
        name.pinned(name.digest.clone().unwrap_or(some_digest))
            .valid()
            .then_some(name)
    }

    /// The reference that this image's registry answers to.
    pub fn reference(&self) -> String {
        let image = self.pinned(String::new());
        let (separator, selector) = match (&self.digest, &self.tag) {
            (Some(digest), _) => ('@', digest.as_str()),
            (None, tag) => (':', tag.as_deref().unwrap_or("latest")),
        };
        format!(
            "{}/{}{separator}{selector}",
            image.endpoint(),
            image.repository
        )
    }

    /// This image at the digest that the registry gave for it.
    pub fn pinned(&self, digest: String) -> RegistryImageRef {
        RegistryImageRef {
            registry: self.registry.clone(),
            repository: self.repository.clone(),
            digest,
            tag: self.tag.clone(),
        }
    }
}

impl RegistryImageRef {
    /// The host that serves this image.
    pub fn endpoint(&self) -> &str {
        if self.registry == DOCKER_HUB {
            DOCKER_HUB_ENDPOINT
        } else {
            &self.registry
        }
    }

    fn valid(&self) -> bool {
        registry_valid(&self.registry)
            && self.registry.len() + self.repository.len() < 255
            && self.repository.split('/').all(repository_component_valid)
            && self.digest.strip_prefix("sha256:").is_some_and(|digest| {
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            })
            && self.tag.as_deref().is_none_or(tag_valid)
    }
}

/// A DNS name with an optional port. A name whose last label is a number is
/// an address to some parsers, so it is refused with every IP address.
fn registry_valid(registry: &str) -> bool {
    let (host, port) = match registry.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (registry, None),
    };
    let label = |part: &str| {
        (1..=63).contains(&part.len())
            && !part.starts_with('-')
            && !part.ends_with('-')
            && part
                .bytes()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
    };
    port.is_none_or(|port| {
        port.parse::<u16>()
            .is_ok_and(|number| number != 0 && number.to_string() == port)
    }) && host.contains('.')
        && host.split('.').all(label)
        && host
            .rsplit('.')
            .next()
            .is_some_and(|last| last.as_bytes()[0].is_ascii_lowercase())
}

/// One path component of the OCI distribution grammar: runs of lowercase
/// letters and digits joined by `.`, `_`, `__` or any number of `-`.
fn repository_component_valid(component: &str) -> bool {
    let word = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let bytes = component.as_bytes();
    bytes.first().copied().is_some_and(word)
        && bytes.last().copied().is_some_and(word)
        && component
            .split(|ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit())
            .all(|separator| {
                matches!(separator, "" | "." | "_" | "__")
                    || separator.bytes().all(|byte| byte == b'-')
            })
}

fn tag_valid(tag: &str) -> bool {
    (1..=128).contains(&tag.len())
        && tag.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric() || byte == b'_' || (index > 0 && b".-".contains(&byte))
        })
}

/// A plain setting. Everyone who may read the service can read its value.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentVariable {
    pub name: String,
    pub value: String,
}

/// A name every shell and runtime accepts.
pub fn environment_name_valid(name: &str) -> bool {
    (1..=MAX_ENVIRONMENT_NAME_BYTES).contains(&name.len())
        && name.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphabetic() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
        })
}

pub fn environment_value_valid(value: &str) -> bool {
    value.len() <= MAX_ENVIRONMENT_VALUE_BYTES && !value.contains('\0')
}

pub(crate) fn environment_valid(variables: &[EnvironmentVariable]) -> bool {
    let mut names = BTreeSet::new();
    variables.len() <= MAX_ENVIRONMENT_VARIABLES
        && variables.iter().all(|variable| {
            environment_name_valid(&variable.name)
                && environment_value_valid(&variable.value)
                && names.insert(&variable.name)
        })
        && variables
            .iter()
            .map(|variable| variable.name.len() + variable.value.len())
            .sum::<usize>()
            <= MAX_ENVIRONMENT_BYTES
}

/// The variables a container takes from secrets. Each one has a value from one
/// place, so none is also in its plain settings.
pub(crate) fn secret_variables_valid(container: &ServiceContainer) -> bool {
    let mut names: BTreeSet<_> = container
        .environment
        .iter()
        .flatten()
        .map(|variable| &variable.name)
        .collect();
    container
        .secrets
        .iter()
        .filter_map(|secret| secret.environment_variable.as_ref())
        .all(|name| environment_name_valid(name) && names.insert(name))
}

impl ServiceSpec {
    /// Whether this service uses what schema 61 added. Log entries from before
    /// it are replayed against exactly this, so it never grows.
    pub fn names_image_or_environment(&self) -> bool {
        self.containers.iter().any(|container| {
            matches!(container.image, ServiceImage::Registry(_)) || container.environment.is_some()
        })
    }

    /// The features a host must have to carry this service out as written.
    /// An earlier host refuses or silently drops what they stand for.
    pub fn required_features(&self) -> BTreeSet<&'static str> {
        self.containers
            .iter()
            .flat_map(|container| {
                let image = matches!(container.image, ServiceImage::Registry(_));
                let http = |check: &HealthCheck| check.path.is_some();
                [
                    image.then_some(SERVICE_IMAGE_FEATURE),
                    container
                        .environment
                        .is_some()
                        .then_some(SERVICE_ENVIRONMENT_FEATURE),
                    (!container.secrets.is_empty()).then_some(SERVICE_SECRETS_FEATURE),
                    container
                        .health_check
                        .as_ref()
                        .is_some_and(http)
                        .then_some(SERVICE_HTTP_CHECK_FEATURE),
                    container.model.is_some().then_some(SERVICE_MODEL_FEATURE),
                    container
                        .secrets
                        .iter()
                        .any(|secret| secret.environment_variable.is_some())
                        .then_some(SERVICE_SECRET_ENVIRONMENT_FEATURE),
                    container.needs_folders().then_some(SERVICE_FOLDERS_FEATURE),
                ]
            })
            .flatten()
            .chain(self.engine.map(|engine| match engine {
                ServiceEngine::Postgresql => POSTGRESQL_FEATURE,
            }))
            .chain(self.internet_access.then_some(SERVICE_INTERNET_FEATURE))
            .collect()
    }

    /// The AI models that a machine must hold to run this service.
    pub fn model_ids(&self) -> BTreeSet<Uuid> {
        self.containers
            .iter()
            .filter_map(|container| container.model.map(|model| model.id))
            .collect()
    }

    pub fn supported_by(&self, features: &BTreeSet<String>) -> bool {
        self.required_features()
            .into_iter()
            .all(|feature| features.contains(feature))
    }

    /// This service without what an earlier host cannot read. Only for a
    /// cleanup dispatch: its host acts on the execution it already recorded
    /// and launches nothing from this spec.
    pub fn for_earlier_host(&self) -> Self {
        let mut service = self.clone();
        service.engine = None;
        service.internet_access = false;
        for container in &mut service.containers {
            container.image = ImageRef {
                id: container.image.key(),
            }
            .into();
            container.environment = None;
            container.without_folders();
            container.model = None;
            if let Some(check) = &mut container.health_check {
                check.path = None;
            }
        }
        service
    }
}
