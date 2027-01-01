use crate::{Deployment, Error, Result, deployment::Runtime};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Platform {
    Linux,
    MacOs,
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub platform: Platform,
    pub account: &'static str,
    pub binary: &'static str,
    pub definition: &'static str,
    pub service: &'static str,
    pub state: &'static str,
    pub runtime: &'static str,
    pub logs: Option<&'static str>,
    pub config: &'static str,
    pub manifest: &'static str,
    pub assets: &'static str,
}

pub(crate) const UNIT: &str = "canaveral-core.service";
pub(crate) const ENABLED: &str =
    "/etc/systemd/system/multi-user.target.wants/canaveral-core.service";
pub(crate) const SUPERVISOR_UNIT: &str = "canaveral-supervisor.service";
pub(crate) const SUPERVISOR_ENABLED: &str =
    "/etc/systemd/system/multi-user.target.wants/canaveral-supervisor.service";
pub(crate) const NETWORK_UNIT: &str = "canaveral-network.service";
const NETWORK_ENABLED: &str =
    "/etc/systemd/system/multi-user.target.wants/canaveral-network.service";
pub(crate) const MESH_UNIT: &str = "canaveral-mesh.service";
const MESH_ENABLED: &str = "/etc/systemd/system/multi-user.target.wants/canaveral-mesh.service";
pub(crate) const CONTAINERD_UNIT: &str = "canaveral-containerd.service";
const CONTAINERD_ENABLED: &str =
    "/etc/systemd/system/multi-user.target.wants/canaveral-containerd.service";
/// Ends a container at its deadline while no executor does.
pub(crate) const KEEPER_UNIT: &str = "canaveral-keeper.service";
const KEEPER_ENABLED: &str = "/etc/systemd/system/multi-user.target.wants/canaveral-keeper.service";
const EXECUTOR_UNIT: &str = "canaveral-executor.service";
const EXECUTOR_ENABLED: &str =
    "/etc/systemd/system/multi-user.target.wants/canaveral-executor.service";
/// Images, volumes and the executor's records.
pub(crate) const CONTAINERS: &str = "/var/lib/canaveral-containers";
const EXECUTOR_RUNTIME: &str = "/run/canaveral-executor";
pub(crate) const MESH_SOCKET: &str = "/run/canaveral-mesh/mesh.sock";
pub(crate) const LABEL: &str = "com.canaveral.core";
pub(crate) const LAUNCH_TARGET: &str = "system/com.canaveral.core";
pub(crate) const BIND: &str = "127.0.0.1:8080";
pub const SETUP_FILE: &str = "operator-setup.token";

impl Platform {
    pub fn native() -> Result<Self> {
        if cfg!(target_os = "linux") {
            Ok(Self::Linux)
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Ok(Self::MacOs)
        } else {
            Err(Error::Unsupported)
        }
    }

    pub const fn layout(self) -> Layout {
        match self {
            Self::Linux => Layout {
                platform: self,
                account: "canaveral-core",
                binary: "/usr/lib/canaveral-core/canaverald",
                definition: "/etc/systemd/system/canaveral-core.service",
                service: UNIT,
                state: "/var/lib/canaveral-core",
                runtime: "/run/canaveral-core",
                logs: None,
                config: "/etc/canaveral-core/config.json",
                manifest: "/var/lib/.canaveral-core-install.json",
                assets: "/var/lib/.canaveral-core-install-assets",
            },
            Self::MacOs => Layout {
                platform: self,
                account: "_canaveral_core",
                binary: "/Library/Application Support/Canaveral Core/canaverald",
                definition: "/Library/LaunchDaemons/com.canaveral.core.plist",
                service: LABEL,
                state: "/Library/Application Support/Canaveral Core/state",
                runtime: "/Library/Application Support/Canaveral Core/runtime",
                logs: Some("/Library/Application Support/Canaveral Core/logs"),
                config: "/Library/Application Support/Canaveral Core/config.json",
                manifest: "/Library/Application Support/.canaveral-core-install.json",
                assets: "/Library/Application Support/.canaveral-core-install-assets",
            },
        }
    }
}

impl Layout {
    pub(crate) fn supervisor(self) -> Self {
        Self {
            account: "canaveral-supervisor",
            binary: "/usr/lib/canaveral-core/canaveral-supervisor",
            definition: "/etc/systemd/system/canaveral-supervisor.service",
            service: SUPERVISOR_UNIT,
            state: "/var/lib/canaveral-supervisor",
            runtime: "/run/canaveral-supervisor",
            ..self
        }
    }

    pub(crate) fn enablement(self) -> &'static str {
        match self.service {
            SUPERVISOR_UNIT => SUPERVISOR_ENABLED,
            NETWORK_UNIT => NETWORK_ENABLED,
            MESH_UNIT => MESH_ENABLED,
            KEEPER_UNIT => KEEPER_ENABLED,
            CONTAINERD_UNIT => CONTAINERD_ENABLED,
            EXECUTOR_UNIT => EXECUTOR_ENABLED,
            _ => ENABLED,
        }
    }

    /// The units beside the daemon with their definitions, in the order they
    /// start: the network first, the mesh worker last.
    pub(crate) fn companions(self, deployment: &Deployment) -> Vec<(Self, String)> {
        if !deployment.managed_mesh {
            return Vec::new();
        }
        let containers = deployment.runtime == Some(Runtime::Containers);
        let [network, mesh] = self.mesh_units(containers);
        let mut units = vec![network];
        if containers {
            units.extend(self.container_units());
        }
        units.push(mesh);
        units
    }

    /// These run as root. The daemon reaches the executor through a socket
    /// that only its account may use, so the directory around it may be open.
    ///
    /// Nothing holds a deadline once the keeper has stopped, so its unit then
    /// ends every container.
    ///
    /// The executor has no order after containerd, whose start can take many
    /// minutes or hang. Virtual machines do not wait for that, and they do not
    /// need the keeper either.
    fn container_units(self) -> [(Self, String); 3] {
        let queue = format!("{CONTAINERS}/queue");
        [
            (
                Self {
                    definition: "/etc/systemd/system/canaveral-keeper.service",
                    service: KEEPER_UNIT,
                    ..self
                },
                format!(
                    "[Unit]\nDescription=Canaveral container deadlines\nStartLimitIntervalSec=0\n\n\
                     [Service]\nType=exec\nExecStart={binary} host-keeper run\n\
                     ExecStopPost={binary} host-keeper end\n\
                     Restart=always\nRestartSec=1s\nUMask=0077\nLimitCORE=0\nOOMScoreAdjust=-999\n\
                     RuntimeDirectory=canaveral-keeper\nRuntimeDirectoryMode=0700\n\n\
                     [Install]\nWantedBy=multi-user.target\n",
                    binary = self.binary,
                ),
            ),
            (
                Self {
                    definition: "/etc/systemd/system/canaveral-containerd.service",
                    service: CONTAINERD_UNIT,
                    ..self
                },
                format!(
                    "[Unit]\nDescription=Canaveral container runtime\nWants=network-online.target {EXECUTOR_UNIT}\n\
                     After=local-fs.target network-online.target\nStartLimitIntervalSec=0\n\n\
                     [Service]\nType=notify\nExecCondition={binary} host-runtime provided\n\
                     ExecStart={binary} host-runtime run\n\
                     ExecStartPost=/bin/chmod 0600 /run/canaveral-containerd/containerd.sock\n\
                     TimeoutStartSec=20min\nRestart=always\nRestartSec=3s\nUMask=0022\n\
                     Delegate=yes\nKillMode=process\nTasksMax=infinity\nLimitNOFILE=1048576\n\
                     LimitCORE=0\nOOMScoreAdjust=-999\nRuntimeDirectory=canaveral-containerd\n\
                     RuntimeDirectoryMode=0700\nRuntimeDirectoryPreserve=yes\n\n\
                     [Install]\nWantedBy=multi-user.target\n",
                    binary = self.binary,
                ),
            ),
            (
                Self {
                    definition: "/etc/systemd/system/canaveral-executor.service",
                    service: EXECUTOR_UNIT,
                    ..self
                },
                format!(
                    "[Unit]\nDescription=Canaveral workload executor\n\
                     Requires={NETWORK_UNIT}\nWants={KEEPER_UNIT} {CONTAINERD_UNIT}\n\
                     After={NETWORK_UNIT} {KEEPER_UNIT} {UNIT}\n\
                     StartLimitIntervalSec=0\n\n\
                     [Service]\nType=exec\nEnvironment=HOME=/root\n\
                     ExecStartPre={binary} host-executor-trust-control --state-dir {state} --queue {queue} \
                     --daemon-account {account}\n\
                     ExecStartPre={binary} host-runtime configure\n\
                     ExecStart={binary} host-executor --state-dir {state} --queue {queue} \
                     --config {CONTAINERS}/executor.json --socket {EXECUTOR_RUNTIME}/executor.sock \
                     --daemon-account {account}\n\
                     Restart=always\nRestartSec=3s\nUMask=0077\nLimitCORE=0\n\
                     RuntimeDirectory=canaveral-executor\nRuntimeDirectoryMode=0711\n\
                     RuntimeDirectoryPreserve=yes\n\n\
                     [Install]\nWantedBy=multi-user.target\n",
                    account = self.account,
                    binary = self.binary,
                    state = self.state,
                ),
            ),
        ]
    }

    /// Root sets the network up for each boot. The worker inside it has the
    /// daemon's account and may only configure that network.
    ///
    /// The network wants what needs it, and so does containerd: one that only
    /// comes up at its second attempt has already cancelled their first start.
    #[cfg(feature = "testing")]
    pub(crate) fn keeper_definition(self) -> String {
        let [(_, keeper), ..] = self.container_units();
        keeper
    }

    fn mesh_units(self, containers: bool) -> [(Self, String); 2] {
        let network = format!(
            "{} host-network %s --state-dir {} --daemon-account {}",
            self.binary, self.state, self.account
        );
        let network = |action| network.replace("%s", action);
        let (guard, executor) = if containers {
            (
                format!(" --project-guard {EXECUTOR_RUNTIME}/project-guard.json"),
                format!(" {EXECUTOR_UNIT}"),
            )
        } else {
            Default::default()
        };
        [
            (
                Self {
                    definition: "/etc/systemd/system/canaveral-network.service",
                    service: NETWORK_UNIT,
                    ..self
                },
                format!(
                    "[Unit]\nDescription=Canaveral mesh and project network\nWants=network-online.target {MESH_UNIT}{executor}\n\
                     After=network-online.target\nStartLimitIntervalSec=0\n\n\
                     [Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart={}\nExecReload={}\nExecStop={}\n\
                     Restart=on-failure\nRestartSec=5s\nUMask=0022\nLimitCORE=0\n\
                     RuntimeDirectory=canaveral-network\nRuntimeDirectoryMode=0755\n\n\
                     [Install]\nWantedBy=multi-user.target\n",
                    network("prepare"),
                    network("prepare"),
                    network("remove"),
                ),
            ),
            (
                Self {
                    definition: "/etc/systemd/system/canaveral-mesh.service",
                    service: MESH_UNIT,
                    ..self
                },
                format!(
                    "[Unit]\nDescription=Canaveral mesh\nRequires={NETWORK_UNIT}\nAfter={NETWORK_UNIT}\n\
                     StartLimitIntervalSec=0\n\n\
                     [Service]\nType=exec\nUser={}\nNetworkNamespacePath=/run/netns/canaveral\n\
                     ExecStart={} mesh-worker --host-socket --socket {MESH_SOCKET} \
                     --bpffs /run/canaveral-network/bpf --adapter-runtime {}/mesh-adapter{guard}\n\
                     ExecStopPost=+{}\nRestart=always\nRestartSec=2s\nUMask=0077\n\
                     RuntimeDirectory=canaveral-mesh\nRuntimeDirectoryMode=0700\n\
                     AmbientCapabilities=CAP_NET_ADMIN CAP_BPF\nCapabilityBoundingSet=CAP_NET_ADMIN CAP_BPF\n\
                     NoNewPrivileges=yes\nProtectSystem=strict\nReadWritePaths={} /run/canaveral-network/bpf\n\
                     ProtectHome=yes\nPrivateTmp=yes\nPrivateDevices=yes\nProtectKernelTunables=yes\n\
                     ProtectKernelModules=yes\nProtectControlGroups=yes\nInaccessiblePaths=/sys/fs/cgroup\nRestrictSUIDSGID=yes\n\
                     RestrictNamespaces=yes\nLimitCORE=0\n\
                     RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK\n\n\
                     [Install]\nWantedBy=multi-user.target\n",
                    self.account,
                    self.binary,
                    self.state,
                    network("close"),
                    self.state,
                ),
            ),
        ]
    }

    pub(crate) fn supervisor_definition(self) -> String {
        format!(
            "[Unit]\nDescription=Canaveral VM supervisor\nWants=dbus.socket\nAfter=dbus.socket\nBefore={UNIT}\n\n\
             [Service]\nType=notify\nUser={}\nNotifyAccess=main\n\
             ExecStart=+{} --vm-supervisor-service\nExecStopPost=+{} --vm-supervisor-fence\n\
             Restart=on-failure\nRestartSec=1s\nTimeoutStartSec=15s\nSlice=system.slice\nKillMode=control-group\nDelegate=no\n\
             UMask=0077\nLimitCORE=0\nStateDirectory=canaveral-supervisor\nStateDirectoryMode=0700\n\
             RuntimeDirectory=canaveral-supervisor\nRuntimeDirectoryMode=0711\n\n\
             [Install]\nWantedBy=multi-user.target\n",
            self.account, self.binary, self.binary,
        )
    }

    pub(crate) fn serve_args(self, default_network: bool) -> Vec<&'static str> {
        let mut args = vec![self.binary, "serve", "--system", "--config", self.config];
        if default_network {
            args.extend(["--bind", BIND]);
        }
        args.extend(["--state-dir", self.state, "--runtime-dir", self.runtime]);
        if default_network {
            args.extend(["--origin", "http://127.0.0.1:8080"]);
        }
        args
    }

    #[cfg(test)]
    pub(crate) fn definition(self, default_network: bool) -> String {
        self.definition_with(default_network, &Deployment::default())
    }

    /// The exact service definition. A lab deployment that opts into Raft
    /// message cuts, or a host with an executor, adds one fixed environment
    /// line to the Linux unit.
    pub(crate) fn definition_with(self, default_network: bool, deployment: &Deployment) -> String {
        match self.platform {
            Platform::Linux => {
                let network = if default_network {
                    "After=network.target"
                } else {
                    "Wants=network-online.target\nAfter=network-online.target"
                };
                let environment = if deployment.lab_raft_cuts() {
                    "Environment=CANAVERAL_LAB_RAFT_CUTS=1\n".to_owned()
                } else if deployment.runtime == Some(Runtime::Containers) {
                    format!(
                        "Environment=CANAVERAL_HOST_EXECUTOR_SOCKET={EXECUTOR_RUNTIME}/executor.sock\n"
                    )
                } else {
                    String::new()
                };
                let tmpfiles = if deployment.runtime == Some(Runtime::Containers) {
                    "After=systemd-tmpfiles-setup.service\n"
                } else {
                    ""
                };
                format!(
                    "[Unit]\nDescription=Canaveral Core\n{network}\n{tmpfiles}\n\
                 [Service]\nType=exec\nUser={}\n{environment}ExecStart={}\nRestart=on-failure\nRestartSec=2s\n\
                 UMask=0077\nStateDirectory=canaveral-core\nStateDirectoryMode=0700\n\
                 RuntimeDirectory=canaveral-core\nRuntimeDirectoryMode=0700\nReadWritePaths=-/run/canaveral-tunnel/origin\n\
                 NoNewPrivileges=yes\nProtectSystem=strict\nProtectHome=yes\nPrivateTmp=yes\n\
                 PrivateDevices=yes\nProtectKernelTunables=yes\nProtectKernelModules=yes\n\
                 ProtectControlGroups=yes\nRestrictSUIDSGID=yes\nRestrictNamespaces=yes\nLimitCORE=0\nMemorySwapMax=0\n\
                 RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6\n\
                 CapabilityBoundingSet=\nAmbientCapabilities=\n\n\
                 [Install]\nWantedBy=multi-user.target\n",
                    self.account,
                    self.serve_args(default_network).join(" "),
                )
            }
            Platform::MacOs => {
                let args: String = self
                    .serve_args(default_network)
                    .iter()
                    .map(|arg| format!("        <string>{arg}</string>\n"))
                    .collect();
                let logs = self.logs.expect("macOS log directory");
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                     <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                     <plist version=\"1.0\">\n<dict>\n\
                     \x20   <key>Label</key><string>{LABEL}</string>\n\
                     \x20   <key>ProgramArguments</key>\n\
                     \x20   <array>\n{args}\x20   </array>\n\
                     \x20   <key>UserName</key><string>{}</string>\n\
                     \x20   <key>Umask</key><integer>63</integer>\n\
                     \x20   <key>StandardOutPath</key><string>{logs}/stdout.log</string>\n\
                     \x20   <key>StandardErrorPath</key><string>{logs}/stderr.log</string>\n\
                     \x20   <key>RunAtLoad</key><true/>\n\
                     \x20   <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n\
                     \x20   <key>AbandonProcessGroup</key><false/>\n\
                     \x20   <key>HardResourceLimits</key><dict><key>Core</key><integer>0</integer></dict>\n\
                     </dict>\n</plist>\n",
                    self.account,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_core_starts_after_volatile_tunnel_directories_are_created() {
        let deployment = Deployment {
            runtime: Some(Runtime::Containers),
            ..Deployment::default()
        };
        let unit = Platform::Linux.layout().definition_with(false, &deployment);
        assert!(unit.contains("After=systemd-tmpfiles-setup.service\n"));
        assert!(unit.contains("ReadWritePaths=-/run/canaveral-tunnel/origin\n"));
    }
}
