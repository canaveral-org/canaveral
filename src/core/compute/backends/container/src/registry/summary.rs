//! What an image asks for, read from its manifest and configuration alone.

use super::document::{image_process_with_mounts, manifest_type, Document, ImageConfiguration};
use super::{
    Blob, ImageProcess, ImageProcessRefusal, Platform, PullError, PullLimits, RegistryClient,
    RegistryReference, Session,
};
use crate::VolumeMount;
use canaveral_domain::ServiceContainer;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Ports below this need a capability that no service container has.
const FIRST_UNPRIVILEGED_PORT: u16 = 1024;
const MAX_LISTED_PORTS: usize = 32;
/// Answers are kept in memory, so an image may not decide how long one is.
const MAX_LISTED_VOLUMES: usize = 8;

/// An image as its registry describes it. No layer was downloaded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageSummary {
    /// The digest of the document that the name led to.
    pub digest: String,
    /// The versions this software can run, in a fixed order.
    pub platforms: Vec<PlatformSummary>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlatformSummary {
    /// `x86_64` or `aarch64`.
    pub architecture: &'static str,
    pub download_bytes: u64,
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    /// The TCP ports the image names.
    pub ports: Vec<u16>,
    pub problems: Vec<ImageProblem>,
}

/// Something an image needs that a service container does not give it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImageProblem {
    RunsAsRoot,
    PrivilegedPort(u16),
    WorkingDirectory,
    /// The directories the image keeps data in and has no volume for.
    ImageVolumes(ImageVolumes),
    HealthCheck,
    StartCommand,
    Environment,
    TooLarge {
        layer_bytes: u64,
        total_bytes: u64,
    },
}

/// Directories without a volume. A few are named, whatever the image lists.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ImageVolumes {
    /// Where a volume can be added, at most [`MAX_LISTED_VOLUMES`].
    pub paths: Vec<String>,
    /// There are more of them.
    pub more: bool,
    /// At least one is where no volume can be added.
    pub unusable: bool,
}

impl ImageVolumes {
    pub fn new(paths: impl IntoIterator<Item = String>) -> Self {
        let mut listed = Self::default();
        for path in paths {
            if !canaveral_domain::service_volume_destination_valid(&path) {
                listed.unusable = true;
            } else if listed.paths.len() < MAX_LISTED_VOLUMES {
                listed.paths.push(path);
            } else {
                listed.more = true;
            }
        }
        listed
    }
}

impl ImageProblem {
    pub fn code(&self) -> &'static str {
        match self {
            Self::RunsAsRoot => "runs_as_root",
            Self::PrivilegedPort(_) => "privileged_port",
            Self::WorkingDirectory => "working_directory",
            Self::ImageVolumes(_) => "image_volumes",
            Self::HealthCheck => "health_check",
            Self::StartCommand => "start_command",
            Self::Environment => "environment",
            Self::TooLarge { .. } => "too_large",
        }
    }

    /// Whether the container is refused as it is. The others may still work.
    pub fn blocking(&self) -> bool {
        !matches!(
            self,
            Self::RunsAsRoot | Self::PrivilegedPort(_) | Self::HealthCheck
        )
    }

    /// The problem, and what helps, in words for the person who chose it.
    pub fn detail(&self) -> String {
        match self {
            Self::RunsAsRoot => "This image expects to run as root. Canaveral runs it as an ordinary user, so it may stop right after it starts.".into(),
            Self::PrivilegedPort(port) => format!("This image listens on port {port}. Canaveral only lets it listen on ports from {FIRST_UNPRIVILEGED_PORT}."),
            Self::WorkingDirectory => "This image starts in a folder that Canaveral can't use.".into(),
            Self::ImageVolumes(volumes) if volumes.unusable => {
                "This image keeps its data in a folder where Canaveral can't add a volume.".into()
            }
            Self::ImageVolumes(volumes) => format!(
                "This image keeps its data in {}{}. Add a volume there, or a temporary folder if nothing needs to be kept.",
                volumes.paths.join(" and "),
                if volumes.more { " and more folders" } else { "" }
            ),
            Self::HealthCheck => "This image has a health check of its own. Canaveral doesn't use it. Add a health check to the service, so it only gets traffic when it works.".into(),
            Self::StartCommand => "This image doesn't say which program to start. Set the command, for example to /usr/bin/app.".into(),
            Self::Environment => "This image sets variables that Canaveral can't pass on.".into(),
            Self::TooLarge { layer_bytes, total_bytes } => format!(
                "This image is too large. Canaveral downloads at most {} MiB for an image and {} MiB for one layer of it.",
                total_bytes >> 20,
                layer_bytes >> 20
            ),
        }
    }
}

/// The verified configuration of one image.
pub struct ImageConfig(pub(super) Vec<u8>);

impl ImageConfig {
    /// What stops this image from starting as `member`, by the same rule the
    /// host applies when it launches it.
    pub fn launch_problem(&self, member: &ServiceContainer) -> Option<ImageProblem> {
        // The host lets the storage engine choose a destination that the
        // service leaves out, so it is not known here.
        if member
            .volumes
            .iter()
            .any(|volume| volume.destination.is_none())
        {
            return None;
        }
        let mounts: Vec<_> = member
            .volumes
            .iter()
            .filter_map(|volume| {
                Some(VolumeMount {
                    attachment: crate::AttachmentId(volume.id.try_into().ok()?),
                    destination: volume.destination.clone()?,
                    read_only: false,
                })
            })
            .collect();
        let temporary = member.temporary_folders.as_deref().unwrap_or_default();
        match image_process_with_mounts(&self.0, &mounts, temporary) {
            Err(refusal) => self.problem(refusal, &mounts, temporary),
            Ok(process) => {
                let command = member.launch_arguments(&process.entrypoint, &process.cmd);
                (!canaveral_domain::start_arguments_valid(&command))
                    .then_some(ImageProblem::StartCommand)
            }
        }
    }

    /// `None` for a document that is no image at all.
    fn problem(
        &self,
        refusal: ImageProcessRefusal,
        mounts: &[VolumeMount],
        temporary: &[String],
    ) -> Option<ImageProblem> {
        Some(match refusal {
            ImageProcessRefusal::Config | ImageProcessRefusal::Platform => return None,
            ImageProcessRefusal::Command => ImageProblem::StartCommand,
            ImageProcessRefusal::Environment => ImageProblem::Environment,
            ImageProcessRefusal::WorkingDirectory => ImageProblem::WorkingDirectory,
            ImageProcessRefusal::Volumes => ImageProblem::ImageVolumes(ImageVolumes::new(
                self.hints().volumes.into_keys().filter(|path| {
                    !temporary.contains(path)
                        && !mounts.iter().any(|mount| mount.destination == *path)
                }),
            )),
        })
    }

    fn hints(&self) -> Hints {
        #[derive(Deserialize)]
        struct Document {
            config: Hints,
        }
        serde_json::from_slice::<Document>(&self.0).map_or_else(|_| Hints::default(), |d| d.config)
    }

    /// Every problem of the image on its own, and its process without them.
    ///
    /// The launch rule names one refusal at a time. Each refused field is
    /// taken out and the rule is asked again, so this list cannot disagree
    /// with what a host does.
    pub(super) fn problems(&self) -> Result<(ImageProcess, Vec<ImageProblem>), PullError> {
        let mut problems = Vec::new();
        let mut document: Value =
            serde_json::from_slice(&self.0).map_err(|_| PullError::InvalidDocument)?;
        // One pass for each field that can be taken out, and one to finish.
        for _ in 0..5 {
            let bytes = serde_json::to_vec(&document).map_err(|_| PullError::InvalidDocument)?;
            let refusal = match image_process_with_mounts(&bytes, &[], &[]) {
                Ok(process) => {
                    if process.command().is_none()
                        && !problems.contains(&ImageProblem::StartCommand)
                    {
                        problems.push(ImageProblem::StartCommand);
                    }
                    return Ok((process, problems));
                }
                Err(refusal) => refusal,
            };
            problems.push(
                self.problem(refusal, &[], &[])
                    .ok_or(PullError::InvalidDocument)?,
            );
            let config = document["config"]
                .as_object_mut()
                .ok_or(PullError::InvalidDocument)?;
            match refusal {
                ImageProcessRefusal::Command => {
                    config.remove("Entrypoint");
                    config.remove("Cmd");
                }
                other => {
                    config.remove(other.field());
                }
            }
        }
        Err(PullError::InvalidDocument)
    }
}

/// Fields that only inform. Nothing at launch reads them, so an unexpected
/// value is passed over.
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Hints {
    #[serde(deserialize_with = "or_default")]
    user: String,
    #[serde(deserialize_with = "or_default")]
    exposed_ports: BTreeMap<String, Value>,
    #[serde(deserialize_with = "or_default")]
    volumes: BTreeMap<String, Value>,
    #[serde(deserialize_with = "or_default")]
    healthcheck: BTreeMap<String, Value>,
}

fn or_default<'de, D: serde::Deserializer<'de>, T: Default + serde::de::DeserializeOwned>(
    input: D,
) -> Result<T, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(input)?).unwrap_or_default())
}

impl Hints {
    fn root(&self) -> bool {
        let user = self.user.split(':').next().unwrap_or_default();
        user.is_empty() || user == "root" || user.parse() == Ok(0)
    }

    /// Docker's own way to switch an inherited check off is `NONE`.
    fn health_check(&self) -> bool {
        self.healthcheck
            .get("Test")
            .and_then(|test| test.get(0))
            .is_some_and(|first| first != "NONE")
    }

    fn ports(&self) -> Vec<u16> {
        self.exposed_ports
            .keys()
            .filter_map(|port| match port.split_once('/') {
                Some((number, "tcp")) => number.parse().ok(),
                Some(_) => None,
                None => port.parse().ok(),
            })
            .filter(|&port| port != 0)
            .collect::<BTreeSet<u16>>()
            .into_iter()
            .take(MAX_LISTED_PORTS)
            .collect()
    }
}

impl RegistryClient {
    /// Look the reference up for every architecture this software runs.
    /// Reads manifests and configurations only.
    pub async fn inspect(&self, reference: &RegistryReference) -> Result<ImageSummary, PullError> {
        let _permit = self.reserve()?;
        self.bounded(async {
            let mut session = Session::new(self, &reference.name)?;
            let (root, bytes) = session.manifest(&reference.selector, None).await?;
            debug_assert!(manifest_type(&root.media_type));
            let mut platforms = Vec::new();
            match Document::parse(&root, &bytes)? {
                Document::Index(index) => {
                    for platform in Platform::ALL {
                        let leaf = match index.select(platform, self.limits.manifest_bytes) {
                            Ok(leaf) => leaf,
                            Err(PullError::Platform) => continue,
                            Err(error) => return Err(error),
                        };
                        let (leaf, bytes) = session.manifest(&leaf.digest, Some(&leaf)).await?;
                        platforms.push(
                            self.summarize(&mut session, &leaf, &bytes, &[platform])
                                .await?,
                        );
                    }
                }
                Document::Manifest(_) => platforms.push(
                    self.summarize(&mut session, &root, &bytes, &Platform::ALL)
                        .await?,
                ),
            }
            if platforms.is_empty() {
                return Err(PullError::Platform);
            }
            Ok(ImageSummary {
                digest: root.digest,
                platforms,
            })
        })
        .await
    }

    /// `expected` are the platforms that the configuration may be for.
    async fn summarize(
        &self,
        session: &mut Session<'_>,
        leaf: &Blob,
        bytes: &[u8],
        expected: &[Platform],
    ) -> Result<PlatformSummary, PullError> {
        let manifest = Document::parse(leaf, bytes)?.manifest()?;
        let too_large = match manifest.validate(self.limits) {
            Ok(_) => None,
            Err(PullError::LayerCount | PullError::LayerSize | PullError::TotalSize) => {
                let PullLimits {
                    layer_bytes,
                    total_bytes,
                    ..
                } = self.limits;
                Some(ImageProblem::TooLarge {
                    layer_bytes,
                    total_bytes,
                })
            }
            Err(error) => return Err(error),
        };
        let config = session.config(&manifest.config).await?;
        let mut platform = Err(PullError::Platform);
        for &candidate in expected {
            match ImageConfiguration::parse(&config, candidate, manifest.layers.len()) {
                Ok(_) => {
                    platform = Ok(candidate);
                    break;
                }
                Err(PullError::Platform) => {}
                Err(error) => return Err(error),
            }
        }
        let config = ImageConfig(config);
        let hints = config.hints();
        let ports = hints.ports();
        let (process, blocking) = config.problems()?;
        let problems = too_large
            .into_iter()
            .chain(blocking)
            .chain(hints.health_check().then_some(ImageProblem::HealthCheck))
            .chain(hints.root().then_some(ImageProblem::RunsAsRoot))
            .chain(
                ports
                    .iter()
                    .find(|&&port| port < FIRST_UNPRIVILEGED_PORT)
                    .map(|&port| ImageProblem::PrivilegedPort(port)),
            )
            .collect();
        Ok(PlatformSummary {
            architecture: platform?.architecture(),
            download_bytes: manifest
                .layers
                .iter()
                .fold(manifest.config.size, |sum, layer| {
                    sum.saturating_add(layer.size)
                }),
            entrypoint: process.entrypoint,
            cmd: process.cmd,
            ports,
            problems,
        })
    }
}
