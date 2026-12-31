use crate::{
    Error, Result,
    layout::{BIND, MESH_SOCKET},
};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::PathBuf};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallMode {
    #[default]
    Bootstrap,
    HostJoin,
    ControlJoin,
}

/// The mesh address of this node, or the one it has on its path to control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MeshAdvertise {
    Fixed(SocketAddr),
    Auto,
}

impl Serialize for MeshAdvertise {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Fixed(address) => address.serialize(serializer),
            Self::Auto => serializer.serialize_str("auto"),
        }
    }
}

impl<'de> Deserialize<'de> for MeshAdvertise {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text == "auto" {
            return Ok(Self::Auto);
        }
        text.parse()
            .map(Self::Fixed)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Network {
    pub bind: Option<SocketAddr>,
    pub api_advertise: Option<SocketAddr>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub replication_bind: Option<SocketAddr>,
    pub enrolment_bind: Option<SocketAddr>,
    pub mesh_advertise: Option<MeshAdvertise>,
    /// The list of registry images, a private file of the service account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry_imports: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ordinary_renewal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected_host_failover: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loss_timing_lab: Option<bool>,
    /// Lab only: the managed control unit sets `CANAVERAL_LAB_RAFT_CUTS=1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lab_raft_cuts: Option<bool>,
    /// Lab only: the control daemon reads a measured-lab timing profile from
    /// its fixed guest path when that file is present at startup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lab_loss_timing_profile: Option<bool>,
}

/// What this node runs for projects beside the daemon.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Runtime {
    Containers,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Deployment {
    pub mode: InstallMode,
    pub network: Network,
    /// Install the mesh network and its worker beside the daemon. Without
    /// it, someone else provides both, as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub managed_mesh: bool,
    /// Install this runtime and its executor beside the daemon too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<Runtime>,
}

impl Deployment {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn joins(&self) -> bool {
        self.mode != InstallMode::Bootstrap
    }

    /// Whether the deployment opts into a lab capability. Only a Linux build
    /// with the lab Raft fault hook may install or upgrade such a service.
    pub(crate) fn lab_hooks(&self) -> bool {
        self.network.lab_raft_cuts.is_some() || self.network.lab_loss_timing_profile.is_some()
    }

    pub(crate) fn lab_raft_cuts(&self) -> bool {
        self.network.lab_raft_cuts == Some(true)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let Network {
            bind,
            api_advertise,
            tls_cert,
            tls_key,
            replication_bind,
            enrolment_bind,
            mesh_advertise,
            registry_imports,
            ordinary_renewal,
            protected_host_failover,
            loss_timing_lab,
            lab_raft_cuts,
            lab_loss_timing_profile,
        } = &self.network;
        if self.mode == InstallMode::HostJoin
            && (bind.is_some()
                || tls_cert.is_some()
                || tls_key.is_some()
                || api_advertise.is_some()
                || replication_bind.is_some()
                || enrolment_bind.is_some()
                || registry_imports.is_some())
        {
            return Err(Error::Invalid("host-join accepts only mesh settings"));
        }
        if (protected_host_failover.is_some() || loss_timing_lab.is_some()) && self.joins() {
            return Err(Error::Invalid(
                "loss policy settings require bootstrap mode",
            ));
        }
        if (*ordinary_renewal == Some(true) || *loss_timing_lab == Some(true))
            && (self.mode == InstallMode::HostJoin
                || replication_bind.is_none()
                || enrolment_bind.is_none())
        {
            return Err(Error::Invalid(
                "renewal and lab loss timing require replicated control with enrolment",
            ));
        }
        if *protected_host_failover == Some(true)
            && (*ordinary_renewal == Some(false)
                || replication_bind.is_none()
                || enrolment_bind.is_none())
        {
            return Err(Error::Invalid(
                "protected host failover requires ordinary renewal",
            ));
        }
        if self.lab_hooks() {
            if *lab_raft_cuts == Some(false) || *lab_loss_timing_profile == Some(false) {
                return Err(Error::Invalid("lab settings accept only true"));
            }
            // The seed and control learners only: never a host or a standalone node.
            if self.mode == InstallMode::HostJoin || replication_bind.is_none() {
                return Err(Error::Invalid("lab settings require replicated control"));
            }
        }
        if self.managed_mesh && !self.joins() && enrolment_bind.is_none() {
            return Err(Error::Invalid(
                "a managed mesh needs other nodes: join a cluster, or set enrolment_bind",
            ));
        }
        if self.runtime.is_some() && !(self.managed_mesh && self.mode == InstallMode::HostJoin) {
            return Err(Error::Invalid(
                "a container runtime needs host-join and a managed mesh",
            ));
        }
        if self.mode == InstallMode::ControlJoin && replication_bind.is_none() {
            return Err(Error::Invalid("control-join requires replication_bind"));
        }
        if self.mode == InstallMode::Bootstrap
            && replication_bind.is_some()
            && enrolment_bind.is_none()
        {
            return Err(Error::Invalid(
                "replicated bootstrap requires enrolment_bind",
            ));
        }
        let mesh_address = match mesh_advertise {
            Some(MeshAdvertise::Fixed(address)) => &Some(*address),
            Some(MeshAdvertise::Auto) | None => &None,
        };
        if [
            bind,
            api_advertise,
            replication_bind,
            enrolment_bind,
            mesh_address,
        ]
        .into_iter()
        .flatten()
        .any(|address| address.port() == 0 || address.ip().is_unspecified())
        {
            return Err(Error::Invalid(
                "installation addresses must be concrete with nonzero ports",
            ));
        }
        if tls_cert.is_some() != tls_key.is_some()
            || [tls_cert, tls_key]
                .into_iter()
                .flatten()
                .any(|path| !path.is_absolute())
        {
            return Err(Error::Invalid(
                "a TLS listener requires absolute certificate and key paths",
            ));
        }
        if registry_imports
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(Error::Invalid("registry_imports requires an absolute path"));
        }
        if bind.is_some_and(|bind| !bind.ip().is_loopback()) && tls_cert.is_none() {
            return Err(Error::Invalid("a non-loopback API listener requires TLS"));
        }
        Ok(())
    }

    pub(crate) fn config(&self) -> Result<Vec<u8>> {
        if self.is_default() {
            return Ok(b"{}\n".to_vec());
        }
        // Keep the ordinary single-node defaults for a bootstrap with no
        // replicated role. Distributed bootstrap starts as a control voter.
        let mut settings = serde_json::json!({
            "installed_join": self.joins(),
            "control": self.mode != InstallMode::HostJoin,
            "host": self.mode == InstallMode::HostJoin
                || (self.mode == InstallMode::Bootstrap && self.network.replication_bind.is_none())
        });
        let mut network = serde_json::to_value(&self.network)
            .map_err(|_| Error::Invalid("could not encode installer network settings"))?;
        if self.managed_mesh {
            network["mesh_socket"] = MESH_SOCKET.into();
            if self.network.mesh_advertise.is_none() {
                network["mesh_advertise"] = "auto".into();
            }
        }
        settings.as_object_mut().expect("settings object").extend(
            network
                .as_object()
                .expect("network object")
                .iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        let bytes = serde_json::to_vec(&settings)
            .map_err(|_| Error::Invalid("could not encode managed daemon settings"))?;
        if bytes.len() > crate::DOCUMENT_LIMIT / 2 {
            return Err(Error::Invalid("managed daemon settings are too large"));
        }
        Ok(bytes)
    }

    pub(crate) fn http_probe(&self) -> Option<SocketAddr> {
        (self.network.tls_cert.is_none()).then(|| {
            self.network
                .bind
                .unwrap_or_else(|| BIND.parse().expect("loopback"))
        })
    }
}
