use crate::{ErrorCode, KeyAction, OrganisationRole, ProjectRole};
use serde::{Deserialize, Serialize};

/// Effective grants for the exact resource scope being evaluated. Resolve these
/// from the same snapshot used for the operation, never from client claims.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Principal {
    Anonymous,
    LeaseKey,
    RevokedSession,
    Node,
    Internal,
    Setup {
        usable: bool,
    },
    Session {
        operator: bool,
        organisation: Option<OrganisationRole>,
        project: Option<ProjectRole>,
    },
    ProjectKey {
        in_project: bool,
        project_read: bool,
        ephemeral_use: bool,
        permanent_write: bool,
        secret_use: bool,
        secret_write: bool,
        client_connect: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    SignIn,
    RedeemSetup,
    ReadMe,
    ReadEphemeral,
    ReadPermanent,
    /// Connection history for all people and keys in a project.
    ReadClientHistory,
    /// Captured container output, which can carry application data.
    ReadServiceOutput,
    /// Reach a service port that is open to clients from outside the cluster.
    ConnectClient,
    /// See and use the screen of a virtual machine, and reach its SSH server.
    /// Whoever sits at the screen can do anything inside.
    OperateVm,
    ReadVolume,
    WriteVolume,
    ReadDatabase,
    WriteDatabase,
    /// The apps a project shows to its members, and nothing else about it.
    ReadApps,
    /// Choose favourites and tell the admins that an app does not work.
    UseApps,
    /// Choose which services members see, and as what.
    ManageApps,
    /// A secret's name and revision. No action reads a value back.
    ReadSecret,
    WriteSecret,
    /// Whoever can change a service that names a secret can read the value,
    /// through the image it runs.
    UseSecret,
    WritePermanent,
    PublishIngress,
    ConfigureIngress,
    ManagePermanent,
    UseEphemeral,
    InvokeCapability,
    ManageOrganisationEphemeral,
    ManageProjectEphemeral,
    EditMe,
    SignOut,
    ReadInstallation,
    ReadInstallationDiagnostics,
    EditInstallation,
    ReadNode,
    EditNode,
    ManageCluster,
    ManageOperators,
    ListOrganisations,
    ReadOrganisation,
    CreateOrganisation,
    EditOrganisation,
    ReadOrganisationMembers,
    ManageOrganisationMembers,
    ReadSetupAudit,
    IssueSetup,
    IssueFirstOwnerSetup,
    ListProjects,
    ReadProject,
    UseProject,
    ManageProjects,
    ReadProjectMembers,
    ManageProjectMembers,
    ReadGrantCandidates,
    ReadProjectKeys,
    ManageProjectKeys,
    ManageProjectSettings,
    WatchInstallation,
    WatchOrganisation,
    WatchProject,
    Internal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Visibility {
    /// A route without an existing tenant object, or an already-visible object.
    Visible,
    /// The target is inside a tenant scope the actor cannot discover.
    Hidden,
}

pub const OPERATOR_ORGANISATION_FIELDS: &[&str] = &[
    "id",
    "name",
    "state",
    "createdAt",
    "memberCount",
    "projectCount",
    "ownerSetup",
];

/// The decision for a caller who is only known as an operator or not, with
/// no organisation or project role, as a failure reads to a hidden route.
pub fn operator_decision(operator: bool, action: Action) -> Result<(), ErrorCode> {
    authorise(
        Principal::Session {
            operator,
            organisation: None,
            project: None,
        },
        action,
        Visibility::Hidden,
    )
}

/// Who may build in a project. A rule belongs to the command it decided, so a
/// command logged under the earlier rule keeps its result when it is replayed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectRules {
    /// Members build too. Only for log entries from before store schema 58.
    MembersBuild,
    /// Only admins build. Legacy viewers cannot borrow.
    OwnersBuild,
    /// Only admins build. Legacy viewers have member access.
    AdminsBuild,
}

impl ProjectRules {
    pub const CURRENT: Self = Self::AdminsBuild;

    pub fn effective_role(self, role: ProjectRole) -> ProjectRole {
        match self {
            Self::AdminsBuild => match role {
                ProjectRole::Viewer => ProjectRole::Member,
                ProjectRole::Admin | ProjectRole::Member => role,
            },
            Self::MembersBuild | Self::OwnersBuild => role,
        }
    }

    /// Whether the role builds in the project. Only who builds learns which
    /// services, volumes and databases there are.
    pub fn may_build(self, role: ProjectRole) -> bool {
        match self {
            Self::MembersBuild => role != ProjectRole::Viewer,
            Self::OwnersBuild | Self::AdminsBuild => role == ProjectRole::Admin,
        }
    }

    pub fn may_hold_publication(self, role: ProjectRole) -> bool {
        self.may_build(role)
    }

    fn members_build(self) -> bool {
        match self {
            Self::MembersBuild => true,
            Self::OwnersBuild | Self::AdminsBuild => false,
        }
    }
}

pub fn authorise(
    principal: Principal,
    action: Action,
    visibility: Visibility,
) -> Result<(), ErrorCode> {
    authorise_under(ProjectRules::CURRENT, principal, action, visibility)
}

/// [`authorise`] for a command that was logged under `rules`.
pub fn authorise_under(
    rules: ProjectRules,
    principal: Principal,
    action: Action,
    visibility: Visibility,
) -> Result<(), ErrorCode> {
    use Action::*;
    use Principal::*;

    if action == InvokeCapability || principal == LeaseKey {
        return if principal == LeaseKey && action == InvokeCapability {
            Ok(())
        } else {
            Err(ErrorCode::NotFound)
        };
    }

    if matches!(
        action,
        ManageCluster | ManageOperators | ReadNode | EditNode | ConfigureIngress
    ) {
        return match principal {
            Session { operator: true, .. } => Ok(()),
            Anonymous | RevokedSession | Setup { .. } => Err(ErrorCode::Unauthenticated),
            _ => Err(ErrorCode::NotFound),
        };
    }
    if action == ReadGrantCandidates {
        return match principal {
            Session {
                organisation: Some(OrganisationRole::Owner),
                ..
            }
            | Session {
                project: Some(ProjectRole::Admin),
                ..
            } => Ok(()),
            _ => Err(ErrorCode::NotFound),
        };
    }

    if action == ReadInstallationDiagnostics {
        return if matches!(principal, Session { operator: true, .. }) {
            Ok(())
        } else {
            Err(ErrorCode::NotFound)
        };
    }

    let principal = match principal {
        Session {
            operator,
            organisation,
            project,
        } => Session {
            operator,
            organisation,
            project: project.map(|role| rules.effective_role(role)),
        },
        _ => principal,
    };
    let allowed = match (principal, action) {
        (Anonymous, SignIn)
        | (Setup { usable: true } | Session { .. }, RedeemSetup)
        | (Principal::Internal, Action::Internal) => true,
        (_, SignIn | RedeemSetup) => return Err(ErrorCode::InvalidCredentials),
        (Anonymous | RevokedSession | Setup { .. } | Node, _) => {
            return Err(ErrorCode::Unauthenticated);
        }
        (Session { operator: true, .. }, IssueFirstOwnerSetup) => true,
        (_, IssueFirstOwnerSetup) => return Err(ErrorCode::NotFound),
        (Session { .. }, ReadMe | EditMe | SignOut | ListOrganisations) => true,
        (
            Session { operator: true, .. },
            ReadInstallation | EditInstallation | ReadNode | EditNode | ReadOrganisation
            | CreateOrganisation | EditOrganisation | WatchInstallation,
        ) => true,
        (
            Session {
                organisation: Some(_),
                ..
            },
            ReadOrganisation | WatchOrganisation | ListProjects,
        ) => true,
        (
            Session {
                organisation: Some(OrganisationRole::Owner),
                ..
            },
            ManageOrganisationEphemeral
            | ReadOrganisationMembers
            | ManageOrganisationMembers
            | ReadSetupAudit
            | IssueSetup
            | ReadProject
            | ManageProjects,
        ) => true,
        (
            Session {
                project: Some(_), ..
            },
            ReadProject | WatchProject | ReadEphemeral | ReadApps,
        ) => true,
        (
            Session {
                project: Some(ProjectRole::Admin | ProjectRole::Member),
                ..
            },
            UseProject | UseEphemeral | UseApps | ConnectClient,
        ) => true,
        (
            Session {
                project: Some(ProjectRole::Member),
                ..
            },
            WritePermanent | WriteVolume | WriteDatabase | PublishIngress,
        ) => rules.members_build(),
        (
            Session {
                project: Some(ProjectRole::Admin),
                ..
            },
            ReadPermanent
            | ReadClientHistory
            | ReadVolume
            | ReadDatabase
            | ManageApps
            | WritePermanent
            | WriteVolume
            | WriteDatabase
            | ReadSecret
            | WriteSecret
            | UseSecret
            | PublishIngress
            | ReadServiceOutput
            | OperateVm
            | ReadProjectMembers
            | ManageProjectMembers
            | ReadProjectKeys
            | ManageProjectKeys
            | ManageProjectSettings
            | ManageProjectEphemeral
            | ManagePermanent,
        ) => true,
        (
            ProjectKey {
                in_project: true,
                project_read: true,
                ..
            },
            ReadProject | WatchProject | ReadPermanent | ReadServiceOutput | ReadVolume,
        ) => true,
        (
            ProjectKey {
                in_project: true,
                ephemeral_use: true,
                ..
            },
            ReadEphemeral | UseEphemeral,
        ) => true,
        (
            ProjectKey {
                in_project: true,
                permanent_write: true,
                ..
            },
            WritePermanent | WriteVolume,
        ) => true,
        (
            ProjectKey {
                in_project: true,
                secret_write: true,
                ..
            },
            ReadSecret | WriteSecret,
        ) => true,
        (
            ProjectKey {
                in_project: true,
                secret_use: true,
                ..
            },
            UseSecret,
        ) => true,
        (
            ProjectKey {
                in_project: true,
                client_connect: true,
                ..
            },
            ConnectClient,
        ) => true,
        _ => false,
    };

    if allowed {
        Ok(())
    } else if visibility == Visibility::Hidden {
        Err(ErrorCode::NotFound)
    } else {
        Err(ErrorCode::Forbidden)
    }
}

impl KeyAction {
    pub fn allows(self, action: Action) -> bool {
        matches!(
            (self, action),
            (
                Self::ProjectRead,
                Action::ReadProject
                    | Action::WatchProject
                    | Action::ReadPermanent
                    | Action::ReadServiceOutput
                    | Action::ReadVolume
            ) | (
                Self::EphemeralUse,
                Action::ReadEphemeral | Action::UseEphemeral
            ) | (
                Self::PermanentWrite,
                Action::WritePermanent | Action::WriteVolume
            ) | (Self::SecretUse, Action::UseSecret)
                | (Self::SecretWrite, Action::ReadSecret | Action::WriteSecret)
                | (Self::ClientConnect, Action::ConnectClient)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_decision_is_the_hidden_session_decision() {
        for operator in [true, false] {
            for action in [Action::ManageCluster, Action::ReadInstallation] {
                assert_eq!(
                    operator_decision(operator, action),
                    authorise(
                        Principal::Session {
                            operator,
                            organisation: None,
                            project: None,
                        },
                        action,
                        Visibility::Hidden,
                    ),
                    "operator {operator}, {action:?}"
                );
            }
        }
    }

    /// The table of CVRL-308, written out so that a slip made in both the
    /// contract and the policy still fails.
    #[test]
    fn project_owners_build_and_members_use() {
        let session = |project| Principal::Session {
            operator: false,
            organisation: Some(OrganisationRole::Member),
            project,
        };
        let use_actions = [
            Action::ReadProject,
            Action::UseProject,
            Action::WatchProject,
            Action::ReadApps,
            Action::UseApps,
            Action::ReadEphemeral,
            Action::UseEphemeral,
            Action::ConnectClient,
        ];
        let build_actions = [
            Action::ReadPermanent,
            Action::ReadVolume,
            Action::ReadDatabase,
            Action::ManageApps,
            Action::WritePermanent,
            Action::WriteVolume,
            Action::WriteDatabase,
            Action::ReadSecret,
            Action::WriteSecret,
            Action::UseSecret,
            Action::PublishIngress,
            Action::ManagePermanent,
            Action::ReadServiceOutput,
            Action::OperateVm,
            Action::ReadProjectMembers,
            Action::ManageProjectMembers,
            Action::ReadProjectKeys,
            Action::ManageProjectKeys,
            Action::ManageProjectEphemeral,
        ];
        let decide = |project, action| authorise(session(project), action, Visibility::Visible);
        for action in use_actions {
            for role in [ProjectRole::Admin, ProjectRole::Member, ProjectRole::Viewer] {
                assert_eq!(decide(Some(role), action), Ok(()), "{role:?} {action:?}");
            }
        }
        for action in build_actions {
            assert_eq!(decide(Some(ProjectRole::Admin), action), Ok(()));
            for role in [Some(ProjectRole::Member), Some(ProjectRole::Viewer), None] {
                assert_eq!(
                    decide(role, action),
                    Err(ErrorCode::Forbidden),
                    "{role:?} {action:?}"
                );
            }
        }
        // Older entries preserve viewers' restrictions. Before schema 58
        // members could also build.
        for action in use_actions.into_iter().chain(build_actions) {
            for role in [
                Some(ProjectRole::Admin),
                Some(ProjectRole::Member),
                Some(ProjectRole::Viewer),
                None,
            ] {
                let earlier = authorise_under(
                    ProjectRules::MembersBuild,
                    session(role),
                    action,
                    Visibility::Visible,
                );
                let built = role == Some(ProjectRole::Member)
                    && matches!(
                        action,
                        Action::WritePermanent
                            | Action::WriteVolume
                            | Action::WriteDatabase
                            | Action::PublishIngress
                    );
                let expected = if built {
                    Ok(())
                } else if role == Some(ProjectRole::Viewer)
                    && matches!(
                        action,
                        Action::UseProject
                            | Action::UseEphemeral
                            | Action::UseApps
                            | Action::ConnectClient
                    )
                {
                    Err(ErrorCode::Forbidden)
                } else {
                    decide(role, action)
                };
                assert_eq!(earlier, expected, "{role:?} {action:?}");
            }
        }
    }

    /// Keys issued before secrets existed must not reach one: neither
    /// `project:read` nor `permanent:write` implies any use of them.
    #[test]
    fn only_the_secret_actions_reach_secrets() {
        let none = Principal::ProjectKey {
            in_project: true,
            project_read: true,
            ephemeral_use: true,
            permanent_write: true,
            secret_use: false,
            secret_write: false,
            client_connect: true,
        };
        let user = Principal::ProjectKey {
            in_project: true,
            project_read: false,
            ephemeral_use: false,
            permanent_write: false,
            secret_use: true,
            secret_write: false,
            client_connect: false,
        };
        let writer = Principal::ProjectKey {
            in_project: true,
            project_read: false,
            ephemeral_use: false,
            permanent_write: false,
            secret_use: false,
            secret_write: true,
            client_connect: false,
        };
        let outsider = Principal::ProjectKey {
            in_project: false,
            project_read: true,
            ephemeral_use: true,
            permanent_write: true,
            secret_use: true,
            secret_write: true,
            client_connect: true,
        };
        let allowed = |principal, action| authorise(principal, action, Visibility::Hidden).is_ok();
        for (action, by_user, by_writer) in [
            (Action::ReadSecret, false, true),
            (Action::WriteSecret, false, true),
            (Action::UseSecret, true, false),
            (Action::ReadProject, false, false),
            (Action::WatchProject, false, false),
            (Action::WritePermanent, false, false),
            (Action::ReadServiceOutput, false, false),
            (Action::OperateVm, false, false),
            (Action::ConnectClient, false, false),
        ] {
            assert_eq!(allowed(user, action), by_user, "{action:?}");
            assert_eq!(allowed(writer, action), by_writer, "{action:?}");
            assert_eq!(KeyAction::SecretUse.allows(action), by_user, "{action:?}");
            assert_eq!(
                KeyAction::SecretWrite.allows(action),
                by_writer,
                "{action:?}"
            );
            assert!(!allowed(outsider, action), "{action:?}");
        }
        for action in [
            Action::ReadSecret,
            Action::WriteSecret,
            Action::UseSecret,
            Action::OperateVm,
        ] {
            assert!(!allowed(none, action), "{action:?}");
        }
    }

    #[test]
    fn operator_decision_admits_only_operators_to_cluster_actions() {
        assert_eq!(operator_decision(true, Action::ManageCluster), Ok(()));
        assert_eq!(
            operator_decision(false, Action::ManageCluster),
            Err(ErrorCode::NotFound)
        );
        assert_eq!(operator_decision(true, Action::ReadInstallation), Ok(()));
        assert_eq!(
            operator_decision(false, Action::ReadInstallation),
            Err(ErrorCode::NotFound)
        );
    }
}
