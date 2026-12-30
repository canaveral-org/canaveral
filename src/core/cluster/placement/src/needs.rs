//! What work asks of a machine besides room, and what a machine provides.
//! Placement compares the two and never asks what kind of work it is.
//!
//! Voters decide a placement from this, so an entry only changes together with
//! a command that names the new rule. A new kind of work adds its own entry.

use crate::{Bucket, ErrorCode, HostPlatform, HostRole, Node, WorkloadKind};

/// Something that a machine can do because of its hardware, its operating
/// system or its roles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ability {
    /// Runs software that Apple allows only on its own machines.
    AppleSoftware,
    /// Runs virtual machines with the help of its processor.
    VirtualMachines,
    /// Has the firmware and the security chip that a Windows guest wants.
    WindowsFirmware,
    /// An operator lets it host virtual machines.
    VmRole,
    /// Carries out by itself what the cluster assigns to it, and reports it.
    Assignments,
    /// Runs containers without a virtual machine around them.
    Containers,
    /// Takes traffic from outside on its own addresses.
    PublicAddresses,
    /// Measures what it uses.
    Readings,
}

#[derive(Debug)]
pub struct Needs {
    /// Every one of these.
    pub abilities: &'static [Ability],
    /// The only role that can carry it out. `None` when any can.
    pub role: Option<HostRole>,
    /// The only bucket that can pay for it. `None` when any can.
    pub bucket: Option<Bucket>,
    /// It runs only on a machine that one organisation has for itself.
    pub dedicated: bool,
    /// It has a virtual machine around it wherever it runs.
    pub isolated: bool,
    /// How many of its kind one machine may hold, and the refusal after that.
    pub most: Option<(usize, ErrorCode)>,
}

const PLAIN: Needs = Needs {
    abilities: &[],
    role: None,
    bucket: None,
    dedicated: false,
    isolated: false,
    most: None,
};

impl WorkloadKind {
    pub fn needs(self) -> &'static Needs {
        match self {
            Self::General => &PLAIN,
            Self::MacosGuest => &Needs {
                abilities: &[Ability::AppleSoftware],
                role: Some(HostRole::Vm),
                isolated: true,
                // Apple's licence allows two on one Mac.
                most: Some((2, ErrorCode::MacosGuestLimit)),
                ..PLAIN
            },
            Self::IosSimulator => &Needs {
                abilities: &[Ability::AppleSoftware],
                role: Some(HostRole::MobileDevice),
                dedicated: true,
                isolated: true,
                ..PLAIN
            },
            Self::WindowsGuest => &Needs {
                abilities: &[Ability::VirtualMachines, Ability::WindowsFirmware],
                role: Some(HostRole::Vm),
                bucket: Some(Bucket::Permanent),
                isolated: true,
                ..PLAIN
            },
            Self::IsolatedService => &Needs {
                abilities: &[Ability::VmRole, Ability::VirtualMachines],
                role: Some(HostRole::Container),
                bucket: Some(Bucket::Permanent),
                isolated: true,
                ..PLAIN
            },
        }
    }
}

impl Needs {
    /// Whether a request with this role and bucket makes sense.
    pub(crate) fn allows(&self, role: HostRole, bucket: Bucket) -> bool {
        self.role.is_none_or(|only| only == role) && self.bucket.is_none_or(|only| only == bucket)
    }

    pub(crate) fn met_by(&self, node: &Node) -> bool {
        self.abilities.iter().all(|ability| node.provides(*ability))
    }
}

impl Node {
    /// Whether this machine provides `ability`. This is the one place that
    /// knows what an operating system can do, so a new one only answers here.
    pub fn provides(&self, ability: Ability) -> bool {
        let platform = self.inventory.platform;
        let reported = self.inventory.virtualisation.as_ref();
        match ability {
            Ability::AppleSoftware => platform == HostPlatform::Macos,
            Ability::VirtualMachines => {
                let able = reported.and_then(|reported| match platform {
                    HostPlatform::Macos => reported.apple_virtualization,
                    HostPlatform::Linux => reported.kvm,
                });
                able == Some(true)
            }
            Ability::WindowsFirmware => {
                platform == HostPlatform::Linux
                    && reported.is_some_and(|reported| {
                        reported.windows_uefi == Some(true) && reported.windows_vtpm == Some(true)
                    })
            }
            Ability::Assignments
            | Ability::Containers
            | Ability::PublicAddresses
            | Ability::Readings => platform == HostPlatform::Linux,
            Ability::VmRole => self.cluster.roles.host.contains(&HostRole::Vm),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{runs_direct, NodeInventory, NodeTenancy, VirtualisationInventory};
    use uuid::Uuid;

    const KINDS: [WorkloadKind; 5] = [
        WorkloadKind::General,
        WorkloadKind::MacosGuest,
        WorkloadKind::IosSimulator,
        WorkloadKind::WindowsGuest,
        WorkloadKind::IsolatedService,
    ];
    const ROLES: [HostRole; 11] = [
        HostRole::Vm,
        HostRole::Container,
        HostRole::MobileDevice,
        HostRole::Browser,
        HostRole::Model,
        HostRole::Volume,
        HostRole::Bucket,
        HostRole::Database,
        HostRole::Share,
        HostRole::Ingress,
        HostRole::Relay,
    ];

    fn node(platform: HostPlatform, reported: Option<VirtualisationInventory>, vm: bool) -> Node {
        let mut node = Node {
            id: Uuid::from_u128(1),
            name: "host".into(),
            created_at: 1,
            version: 1,
            inventory: NodeInventory {
                features: Default::default(),
                platform,
                architecture: "aarch64".into(),
                logical_cpus: 4,
                memory_bytes: 1 << 30,
                gpu_memory_bytes: None,
                disk: None,
                os_name: None,
                os_version: None,
                virtualisation: reported,
                health: None,
                reported_at: 1,
            },
            cluster: Box::default(),
        };
        if vm {
            node.cluster.roles.host = [HostRole::Vm].into();
        }
        node
    }

    /// The rule of every version before this list, word for word. Voters of
    /// both versions decide on one log, so the answers have to be the same.
    fn before(kind: WorkloadKind, node: &Node) -> bool {
        let kvm = node
            .inventory
            .virtualisation
            .as_ref()
            .is_some_and(|capability| capability.kvm == Some(true));
        match kind {
            WorkloadKind::General => true,
            WorkloadKind::MacosGuest | WorkloadKind::IosSimulator => {
                node.inventory.platform == HostPlatform::Macos
            }
            WorkloadKind::WindowsGuest => {
                node.inventory.platform == HostPlatform::Linux
                    && kvm
                    && node.inventory.virtualisation.as_ref().is_some_and(|caps| {
                        caps.windows_uefi == Some(true) && caps.windows_vtpm == Some(true)
                    })
            }
            WorkloadKind::IsolatedService => {
                node.cluster.roles.host.contains(&HostRole::Vm)
                    && match node.inventory.platform {
                        HostPlatform::Macos => node
                            .inventory
                            .virtualisation
                            .as_ref()
                            .is_some_and(|caps| caps.apple_virtualization == Some(true)),
                        HostPlatform::Linux => kvm,
                    }
            }
        }
    }

    #[test]
    fn every_machine_takes_exactly_what_it_took_before() {
        let answers = [None, Some(false), Some(true)];
        let mut reports = vec![None];
        for kvm in answers {
            for apple_virtualization in answers {
                for windows_uefi in answers {
                    for windows_vtpm in answers {
                        reports.push(Some(VirtualisationInventory {
                            kvm,
                            apple_virtualization,
                            nested: None,
                            windows_uefi,
                            windows_vtpm,
                        }));
                    }
                }
            }
        }
        for report in reports {
            for platform in [HostPlatform::Macos, HostPlatform::Linux] {
                for vm in [false, true] {
                    let node = node(platform, report.clone(), vm);
                    for kind in KINDS {
                        assert_eq!(
                            kind.needs().met_by(&node),
                            before(kind, &node),
                            "{kind:?} on {node:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_request_makes_sense_exactly_when_it_did_before() {
        for kind in KINDS {
            for role in ROLES {
                for bucket in [Bucket::Permanent, Bucket::Ephemeral] {
                    let refused = (kind == WorkloadKind::MacosGuest && role != HostRole::Vm)
                        || (matches!(
                            kind,
                            WorkloadKind::WindowsGuest | WorkloadKind::IsolatedService
                        ) && bucket != Bucket::Permanent)
                        || (kind == WorkloadKind::WindowsGuest && role != HostRole::Vm)
                        || (kind == WorkloadKind::IsolatedService && role != HostRole::Container)
                        || (kind == WorkloadKind::IosSimulator && role != HostRole::MobileDevice);
                    assert_eq!(
                        kind.needs().allows(role, bucket),
                        !refused,
                        "{kind:?} {role:?}"
                    );
                }
                assert_eq!(
                    runs_direct(role, kind),
                    role == HostRole::Container && kind == WorkloadKind::General
                );
            }
            assert_eq!(
                NodeTenancy::Shared.permits(None, kind),
                kind != WorkloadKind::IosSimulator
            );
        }
    }

    #[test]
    fn a_mac_leaves_to_linux_what_only_linux_can_do() {
        for ability in [
            Ability::Assignments,
            Ability::Containers,
            Ability::PublicAddresses,
            Ability::Readings,
        ] {
            assert!(node(HostPlatform::Linux, None, false).provides(ability));
            assert!(!node(HostPlatform::Macos, None, true).provides(ability));
        }
    }

    #[test]
    fn only_macos_guests_are_counted() {
        for kind in KINDS {
            let most = (kind == WorkloadKind::MacosGuest).then_some(2);
            assert_eq!(kind.needs().most.map(|(most, _)| most), most);
        }
    }
}
