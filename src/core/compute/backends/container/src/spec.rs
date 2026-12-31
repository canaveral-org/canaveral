use canaveral_domain_container::PluginName;
use serde::{Deserialize, Serialize};
#[cfg(any(target_os = "linux", test))]
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
#[cfg(any(target_os = "linux", test))]
use std::collections::BTreeSet;
use std::num::NonZeroU64;
use uuid::Uuid;

pub type OperationId = NonZeroU64;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "Uuid", into = "Uuid")]
pub struct Id(Uuid);

impl TryFrom<Uuid> for Id {
    type Error = &'static str;
    fn try_from(value: Uuid) -> Result<Self, Self::Error> {
        if value.is_nil() {
            Err("nil identity")
        } else {
            Ok(Self(value))
        }
    }
}
impl From<Id> for Uuid {
    fn from(value: Id) -> Self {
        value.0
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Execution {
    pub organisation: Id,
    pub workload: Id,
    pub generation: NonZeroU64,
    pub slot: u16,
    pub node_incarnation: NonZeroU64,
    pub permit: Id,
}

/// The host a runtime answers for. Control numbers permits per installation,
/// and a host that joins again gets a new identity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostIdentity {
    pub installation: Uuid,
    pub node: Uuid,
    pub incarnation: u64,
}

#[cfg(any(target_os = "linux", test))]
impl Execution {
    #[cfg(target_os = "linux")]
    pub(crate) fn namespace(self) -> String {
        organisation_namespace(self.organisation)
    }
    pub(crate) fn owner(self) -> String {
        format!(
            "{}:{}:{}:{}:{}:{}",
            self.organisation.0,
            self.workload.0,
            self.generation,
            self.slot,
            self.node_incarnation,
            self.permit.0
        )
    }
    /// The name of the replica's cgroup under the delegated parent.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn group(self, root: uuid::Uuid) -> String {
        let mut hash = Sha256::new();
        hash.update(root.as_bytes());
        hash.update(self.owner());
        format!("r-{:x}", hash.finalize())
    }
    /// The engine object name of `member`: its container ID, snapshot key,
    /// task ID and member cgroup.
    pub(crate) fn object(self, prefix: ObjectPrefix, member: &MemberName) -> String {
        let mut digest = Sha256::new();
        digest.update(self.owner());
        digest.update(b":");
        digest.update(member.as_str());
        format!("{}{:x}", prefix.as_str(), digest.finalize())
    }
    pub(crate) fn same_slot(self, other: Self) -> bool {
        self.organisation == other.organisation
            && self.workload == other.workload
            && self.slot == other.slot
    }
}

/// The prefix of a replica's engine object names, fixed when its journal
/// entry is created. New replicas use `cvl-`. A replica journaled by the
/// previous release keeps the `cnv-` names it already issued, so an upgrade
/// keeps managing it instead of creating a second set of objects. `Cnv` is
/// a one-release compatibility measure (CVRL-205).
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum ObjectPrefix {
    #[serde(rename = "cnv")]
    Cnv,
    #[serde(rename = "cvl")]
    Cvl,
}

#[cfg(any(target_os = "linux", test))]
impl ObjectPrefix {
    pub(crate) const CURRENT: Self = Self::Cvl;

    /// What a journal entry without a recorded prefix used.
    pub(crate) fn journaled_before_cvl() -> Self {
        Self::Cnv
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Cnv => "cnv-",
            Self::Cvl => "cvl-",
        }
    }

    /// The other prefix. An object under it with the same digest is never
    /// this replica's, and its presence holds the replica.
    pub(crate) fn other(self) -> Self {
        match self {
            Self::Cnv => Self::Cvl,
            Self::Cvl => Self::Cnv,
        }
    }

    /// Whether `name` is a member object under either prefix.
    #[cfg(target_os = "linux")]
    pub(crate) fn names_member(name: &str) -> bool {
        [Self::Cnv, Self::Cvl]
            .into_iter()
            .any(|prefix| name.starts_with(prefix.as_str()))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Request {
    pub operation: OperationId,
    pub execution: Execution,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct MemberName(String);

impl TryFrom<String> for MemberName {
    type Error = &'static str;
    fn try_from(name: String) -> Result<Self, Self::Error> {
        if name.is_empty()
            || name.len() > 63
            || !name.as_bytes()[0].is_ascii_lowercase()
            || !name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            return Err("invalid member name");
        }
        Ok(Self(name))
    }
}
impl From<MemberName> for String {
    fn from(value: MemberName) -> Self {
        value.0
    }
}
impl MemberName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct ImageDigest(String);

pub(crate) fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl TryFrom<String> for ImageDigest {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        let (repository, digest) = value.split_once("@sha256:").ok_or("digest required")?;
        // A qualified repository without a mutable tag, URL, credentials or
        // arguments. Registry selection is the trusted image resolver's job.
        let mut components = repository.split('/');
        let registry = components.next().unwrap_or_default();
        if value.starts_with('-')
            || value.len() > 384
            || !valid_hash(digest)
            || !crate::registry::valid_registry(registry)
            || components.clone().next().is_none()
            || components.any(|part| {
                part.is_empty()
                    || part == "."
                    || part == ".."
                    || !part.bytes().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c)
                    })
            })
        {
            return Err("invalid digest reference");
        }
        Ok(Self(value))
    }
}
impl From<ImageDigest> for String {
    fn from(value: ImageDigest) -> Self {
        value.0
    }
}
impl ImageDigest {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn digest(&self) -> &str {
        self.0.split_once('@').expect("validated digest").1
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Limits {
    pub cpu_millis: u32,
    pub memory_bytes: u64,
    pub processes: u32,
}

#[cfg(any(target_os = "linux", test))]
impl Limits {
    pub(crate) fn valid(self) -> bool {
        (1..=64_000).contains(&self.cpu_millis)
            && (1024 * 1024..=1024 * 1024 * 1024 * 1024).contains(&self.memory_bytes)
            && (1..=65536).contains(&self.processes)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Protocol {
    Tcp,
    Udp,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Port {
    pub number: u16,
    pub protocol: Protocol,
}

/// An opaque lease from the volume attachment authority.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct AttachmentId(pub Id);

/// A reference to a project secret, without its value.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct SecretId(pub Id);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VolumeMount {
    pub attachment: AttachmentId,
    pub destination: String,
    pub read_only: bool,
}

/// Where a container finds its secrets, one file for each. No volume can be
/// mounted there or above it.
pub const SECRETS_DIRECTORY: &str = "/run/secrets";
/// Where a container finds the files of its AI model. No volume can be mounted
/// there or above it.
pub const MODEL_DIRECTORY: &str = "/run/model";

/// Where a container finds the launcher, if it takes secrets as variables. It
/// is the only mount from which a program can run.
pub const LAUNCHER_DIRECTORY: &str = "/run/canaveral";
/// The launcher's name in its directory.
pub const LAUNCHER_NAME: &str = "launch";

pub(crate) fn is_secrets(mount: &VolumeMount) -> bool {
    mount.read_only && mount.destination == SECRETS_DIRECTORY
}

pub(crate) fn is_model(mount: &VolumeMount) -> bool {
    mount.read_only && mount.destination == MODEL_DIRECTORY
}

pub(crate) fn is_launcher(mount: &VolumeMount) -> bool {
    mount.read_only && mount.destination == LAUNCHER_DIRECTORY
}

/// A mount that the host adds by itself. No volume can take its place.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn is_own(mount: &VolumeMount) -> bool {
    is_secrets(mount) || is_launcher(mount) || is_model(mount)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SecretReference {
    pub secret: SecretId,
    pub destination: String,
}

/// What a container may do beyond an ordinary application. The recorded
/// form of an ordinary container does not change.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Profile {
    #[default]
    Standard,
    /// What this plugin asks for, as far as the runtime may give it. Recorded
    /// as the plugin's name.
    Plugin(PluginName),
}

const STANDARD: &str = "standard";

impl Serialize for Profile {
    fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(match self {
            Self::Standard => STANDARD,
            Self::Plugin(name) => name.as_str(),
        })
    }
}

impl<'de> Deserialize<'de> for Profile {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let name = PluginName::deserialize(input)?;
        Ok(if name.as_str() == STANDARD {
            Self::Standard
        } else {
            Self::Plugin(name)
        })
    }
}

impl Profile {
    fn is_standard(&self) -> bool {
        *self == Self::Standard
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContainerSpec {
    pub name: MemberName,
    pub image: ImageDigest,
    pub command: Vec<String>,
    /// Where the process starts. Absent is the image's root directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    /// Nonsecret literals. Secrets appear only as references.
    pub environment: BTreeMap<String, String>,
    /// Variables that the launcher sets, each from one file in
    /// [`SECRETS_DIRECTORY`]. Only names are kept here, never a value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_variables: BTreeMap<String, String>,
    pub limits: Limits,
    pub ports: Vec<Port>,
    pub volumes: Vec<VolumeMount>,
    /// Folders in memory, counted against the memory limit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub temporary_folders: Vec<String>,
    pub secrets: Vec<SecretReference>,
    #[serde(default, skip_serializing_if = "Profile::is_standard")]
    pub profile: Profile,
}

impl ContainerSpec {
    /// The launcher is there exactly if it has something to do.
    #[cfg(any(target_os = "linux", test))]
    fn secret_variables_valid(&self) -> bool {
        self.secret_variables.is_empty() != self.volumes.iter().any(is_launcher)
            && (self.secret_variables.is_empty() || self.volumes.iter().any(is_secrets))
            && self.secret_variables.len() <= 8
            && self.secret_variables.iter().all(|(name, file)| {
                canaveral_domain_container::environment_name_valid(name) && file_name_valid(file)
            })
    }

    /// What the container starts: the launcher followed by its program, or
    /// the program itself.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn process(&self) -> Vec<String> {
        if self.secret_variables.is_empty() {
            return self.command.clone();
        }
        let launcher = format!("{LAUNCHER_DIRECTORY}/{LAUNCHER_NAME}");
        let variables = self
            .secret_variables
            .iter()
            .map(|(name, file)| format!("{name}={SECRETS_DIRECTORY}/{file}"));
        std::iter::once(launcher)
            .chain(variables)
            .chain(["--".into()])
            .chain(self.command.iter().cloned())
            .collect()
    }
}

/// The file of a secret has the secret's name, which is a label.
#[cfg(any(target_os = "linux", test))]
fn file_name_valid(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReplicaSpec {
    pub containers: Vec<ContainerSpec>,
}

use canaveral_domain_container::absolute_guest_path;

pub(crate) fn command_valid(command: &[String]) -> bool {
    canaveral_domain_container::start_arguments_valid(command)
}

/// Where a program without a path is looked for when the image does not say.
pub(crate) const DEFAULT_PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// A directory of the image to start in. The kernel's own directories hold
/// links that lead elsewhere.
pub(crate) fn working_directory_valid(directory: &str) -> bool {
    absolute_guest_path(directory)
        && !["/proc", "/sys", "/dev"].iter().any(|system| {
            directory
                .strip_prefix(system)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
}

/// An image's variables and a service's own, each within the service bound.
pub(crate) fn environment_valid(environment: &BTreeMap<String, String>) -> bool {
    environment.len() <= 2 * canaveral_domain_container::MAX_ENVIRONMENT_VARIABLES
        && environment.iter().all(|(name, value)| {
            canaveral_domain_container::environment_name_valid(name)
                && canaveral_domain_container::environment_value_valid(value)
        })
}

#[cfg(any(target_os = "linux", test))]
impl ReplicaSpec {
    pub(crate) fn validate(&self) -> bool {
        let mut names = BTreeSet::new();
        (1..=16).contains(&self.containers.len())
            && self.containers.iter().all(|spec| {
                let limits = spec.limits;
                names.insert(&spec.name)
                    && command_valid(&spec.command)
                    && spec
                        .working_directory
                        .as_deref()
                        .is_none_or(working_directory_valid)
                    && environment_valid(&spec.environment)
                    && spec.secret_variables_valid()
                    && limits.valid()
                    && spec.ports.len() <= 64
                    && spec.ports.iter().all(|port| port.number != 0)
                    && spec.volumes.len() <= 32
                    && spec
                        .volumes
                        .iter()
                        .all(|item| absolute_guest_path(&item.destination))
                    && spec.temporary_folders.len()
                        <= canaveral_domain_container::MAX_TEMPORARY_FOLDERS
                    && canaveral_domain_container::folders_valid(
                        spec.temporary_folders.iter().map(String::as_str),
                    )
                    && spec.secrets.len() <= 32
                    && spec
                        .secrets
                        .iter()
                        .all(|item| absolute_guest_path(&item.destination))
            })
    }

    pub(crate) fn needs_delivery(&self) -> bool {
        self.containers
            .iter()
            .any(|member| !member.volumes.is_empty() || !member.secrets.is_empty())
    }
}

/// The containerd namespace that holds one organisation's executions.
#[cfg(target_os = "linux")]
pub(crate) fn organisation_namespace(organisation: Id) -> String {
    format!("org-{}", organisation.0.simple())
}
