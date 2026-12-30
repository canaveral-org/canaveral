use crate::{NodeActor, PermanentKind};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;

pub type Timestamp = u64;

/// Maximum elapsed seconds represented by one committed clock tick.
pub const CLOCK_TICK_CAP: u8 = 5;

/// The clock may charge one in-flight tick and one accumulating interval
/// measured before issuance. Allow for both at every relative deadline.
pub const fn issuer_deadline(at: Timestamp, duration: u64) -> Option<Timestamp> {
    match at.checked_add(duration) {
        Some(nominal) => nominal.checked_add(2 * CLOCK_TICK_CAP as u64),
        None => None,
    }
}

/// The shortest that `seconds` of the committed clock last on the clock of
/// another machine. The control leader counts them on its own clock, and
/// either clock may be off by 0.1%. A machine that holds something until a
/// moment on the committed clock waits this long, so it never outlasts it.
pub const fn committed_seconds(seconds: u64) -> Duration {
    Duration::from_millis(seconds.saturating_mul(998))
}
pub type Version = u64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectScope {
    pub organisation_id: Uuid,
    pub project_id: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Collection {
    Nodes,
    JoinTokens,
    /// The AI models an operator added to the installation.
    Models,
    Permanent {
        project: ProjectScope,
        resource_kind: PermanentKind,
    },
    Volumes {
        project: ProjectScope,
    },
    Databases {
        project: ProjectScope,
    },
    Secrets {
        project: ProjectScope,
    },
    /// The system images a project added itself.
    OwnImages {
        project: ProjectScope,
    },
    LiveVolumes {
        project: ProjectScope,
    },
    VolumeReferences {
        project: ProjectScope,
        volume_id: Uuid,
    },
    VolumeEngineFloors {
        node_id: Uuid,
    },
    /// Moves that still hold a second copy, by the volume's engine ID.
    VolumeMoves,
    VolumeSnapshots {
        project: ProjectScope,
    },
    /// The snapshots of a project that are not deleted yet.
    LiveVolumeSnapshots {
        project: ProjectScope,
    },
    /// The snapshots that a node still has to make or remove.
    VolumeSnapshotWork {
        node_id: Uuid,
    },
    PermanentReconcile,
    ActiveStackReleases,
    ProjectStackReleases {
        project: ProjectScope,
    },
    HostnameReconcile,
    PermanentRuns {
        node: NodeActor,
    },
    PermanentLive {
        project: ProjectScope,
        resource_kind: PermanentKind,
    },
    Ephemeral {
        project: ProjectScope,
    },
    EphemeralWaiting,
    EphemeralTerminal,
    EphemeralHoldDeadline,
    EphemeralNoticeDeadline,
    EphemeralRank {
        organisation_id: Option<Uuid>,
    },
    EphemeralShapes {
        project: ProjectScope,
    },
    EphemeralShapeQueue {
        project: ProjectScope,
        shape: Uuid,
    },
    EphemeralPriority {
        project: ProjectScope,
        priority: u16,
    },
    /// The accounts that run the installation, one row per invitation.
    Operators,
    Organisations,
    OrganisationMembers {
        organisation_id: Uuid,
    },
    Projects {
        organisation_id: Uuid,
    },
    ProjectMembers {
        project: ProjectScope,
    },
    ProjectRoleChanges {
        project: ProjectScope,
    },
    ProjectKeys {
        project: ProjectScope,
    },
    /// The apps a project shows to its members, under the ID of each service.
    ShownApps {
        project: ProjectScope,
    },
    SetupCredentials {
        organisation_id: Uuid,
    },
    /// Of one project, or of the cluster and its machines.
    SettingChanges {
        project: Option<ProjectScope>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Object {
    pub collection: Collection,
    pub id: Uuid,
}

impl Collection {
    pub fn organisation(self) -> Option<Uuid> {
        match self {
            Self::Nodes
            | Self::VolumeEngineFloors { .. }
            | Self::VolumeMoves
            | Self::VolumeSnapshotWork { .. }
            | Self::ActiveStackReleases
            | Self::PermanentReconcile
            | Self::HostnameReconcile
            | Self::PermanentRuns { .. }
            | Self::Organisations
            | Self::Operators
            | Self::JoinTokens
            | Self::Models
            | Self::EphemeralWaiting
            | Self::EphemeralHoldDeadline
            | Self::EphemeralNoticeDeadline
            | Self::EphemeralTerminal
            | Self::EphemeralRank { .. }
            | Self::EphemeralShapes { .. }
            | Self::EphemeralShapeQueue { .. }
            | Self::EphemeralPriority { .. } => None,
            Self::OrganisationMembers { organisation_id }
            | Self::Projects { organisation_id }
            | Self::SetupCredentials { organisation_id } => Some(organisation_id),
            Self::SettingChanges { project } => project.map(|project| project.organisation_id),
            Self::ProjectMembers { project }
            | Self::ProjectRoleChanges { project }
            | Self::ProjectKeys { project }
            | Self::ShownApps { project }
            | Self::Permanent { project, .. }
            | Self::PermanentLive { project, .. }
            | Self::Volumes { project }
            | Self::Databases { project }
            | Self::VolumeSnapshots { project }
            | Self::LiveVolumeSnapshots { project }
            | Self::Secrets { project }
            | Self::OwnImages { project }
            | Self::LiveVolumes { project }
            | Self::VolumeReferences { project, .. }
            | Self::ProjectStackReleases { project }
            | Self::Ephemeral { project } => Some(project.organisation_id),
        }
    }

    pub fn project(self) -> Option<ProjectScope> {
        match self {
            Self::ProjectMembers { project }
            | Self::ProjectRoleChanges { project }
            | Self::ProjectKeys { project }
            | Self::ShownApps { project }
            | Self::Permanent { project, .. }
            | Self::PermanentLive { project, .. }
            | Self::Volumes { project }
            | Self::Databases { project }
            | Self::VolumeSnapshots { project }
            | Self::LiveVolumeSnapshots { project }
            | Self::Secrets { project }
            | Self::OwnImages { project }
            | Self::LiveVolumes { project }
            | Self::VolumeReferences { project, .. }
            | Self::ProjectStackReleases { project }
            | Self::Ephemeral { project } => Some(project),
            Self::SettingChanges { project } => project,
            _ => None,
        }
    }
}

macro_rules! errors {
    ($($name:ident => ($code:literal, $status:literal, $title:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
        pub enum ErrorCode { $( #[serde(rename = $code)] $name, )+ }
        impl ErrorCode {
            pub const ALL: &'static [Self] = &[$(Self::$name,)+];
            pub const fn code(self) -> &'static str { match self { $(Self::$name => $code,)+ } }
            pub const fn status(self) -> u16 { match self { $(Self::$name => $status,)+ } }
            pub const fn title(self) -> &'static str { match self { $(Self::$name => $title,)+ } }
        }
    };
}

errors! {
    VolumeSizeInvalid => ("volume_size_invalid", 400, "Invalid logical volume size"),
    VolumeShrink => ("volume_shrink", 409, "A volume cannot shrink"),
    VolumeTopologyUnsupported => ("volume_topology_unsupported", 409, "Volume placement class is unsupported"),
    VolumeNameTaken => ("volume_name_taken", 409, "Volume name is in use or reserved"),
    VolumeQuota => ("volume_quota", 409, "Volume logical quota exceeded"),
    VolumeContribution => ("volume_contribution", 409, "Node volume contribution exceeded"),
    VolumeReferenced => ("volume_referenced", 409, "Volume is referenced by a workload"),
    VolumeNotReady => ("volume_not_ready", 409, "A required volume is unready"),
    VolumeWriterBusy => ("volume_writer_busy", 409, "The volume already has a writer"),
    VolumeDetachHeld => ("volume_detach_held", 409, "Volume detach is unconfirmed"),
    VolumeMoving => ("volume_moving", 409, "The volume still has a second copy from a move"),
    VolumeMoveRefused => ("volume_move_refused", 409, "The volume cannot move to this node now"),
    VolumeMoveFinished => ("volume_move_finished", 409, "The volume has already moved"),
    VolumeSnapshotInProgress => ("volume_snapshot_in_progress", 409, "A snapshot of the volume is being made"),
    VolumeSnapshotNotReady => ("volume_snapshot_not_ready", 409, "The snapshot is not complete"),
    VolumeSnapshotInUse => ("volume_snapshot_in_use", 409, "Volumes are being filled from the snapshot"),
    VolumeSnapshotUnsupported => ("volume_snapshot_unsupported", 409, "The volume's node cannot make snapshots"),
    VolumeReportStale => ("volume_report_stale", 409, "Stale volume report"),
    VolumeReportAuthority => ("volume_report_authority", 403, "Volume report authority refused"),
    SystemImageQuota => ("system_image_quota", 409, "Project system image limit reached"),
    SystemImageInUse => ("system_image_in_use", 409, "A virtual machine still uses this system image"),
    SecretQuota => ("secret_quota", 409, "Project secret limit reached"),
    SecretInUse => ("secret_in_use", 409, "A service still names this secret"),
    SecretUnresolved => ("secret_unresolved", 409, "The project has no secret with an ID the service names"),
    SecretsSingleControl => ("secrets_single_control", 409, "Most control nodes must have the secrets key before the first secret"),
    SecretsKeyUnavailable => ("secrets_key_unavailable", 409, "A control node does not have the project secrets key. Restore it on proposed voters or remove the absent voters in one membership change."),
    SettingUnknown => ("setting_unknown", 404, "There is no setting with this key"),
    SettingLevel => ("setting_level", 409, "This setting cannot be changed at this level"),
    SettingType => ("setting_type", 422, "This is not a value of the type of the setting"),
    SettingOutOfRange => ("setting_out_of_range", 422, "Value is outside the allowed range of the setting"),
    SettingOutsideLimits => ("setting_outside_limits", 422, "Value is outside the limits that the cluster allows"),
    SecretsKeyChanging => ("secrets_key_changing", 409, "The secrets key is changing. Try again."),
    InvalidRequest => ("invalid_request", 400, "Invalid request"),
    Unauthenticated => ("unauthenticated", 401, "Authentication required"),
    InvalidCredentials => ("invalid_credentials", 401, "Invalid credentials"),
    Forbidden => ("forbidden", 403, "Forbidden"),
    OriginRejected => ("origin_rejected", 403, "Origin rejected"),
    NotFound => ("not_found", 404, "Not found"),
    MethodNotAllowed => ("method_not_allowed", 405, "Method not allowed"),
    RequestTimeout => ("request_timeout", 408, "Request timeout"),
    OperationConflict => ("operation_conflict", 409, "Operation ID already used for different intent"),
    ControlMembershipRequired => ("control_membership_required", 409, "Change control authority through membership"),
    ControlCheckpointRequired => ("control_checkpoint_required", 409, "Archive the required control checkpoint before applying"),
    RenewalLeaderOff => ("renewal_leader_off", 409, "Enable sealed renewal on the leader or turn it off on the voter that requires seals"),
    RenewalVoterModeUnknown => ("renewal_voter_mode_unknown", 503, "Verify the control voters are online and upgraded before changing the voter set"),
    RenewalPromisesDraining => ("renewal_promises_draining", 409, "Existing renewal promises must expire before changing control voters"),
    ControlLeafKeyInactive => ("control_leaf_key_inactive", 409, "The replacement control key is inactive"),
    AlreadyExists => ("already_exists", 409, "Resource already exists"),
    FirstOwnerSetupComplete => ("first_owner_setup_complete", 409, "First owner setup is complete"),
    ParentNotEmpty => ("parent_not_empty", 409, "Parent has remaining children"),
    MembershipFanoutExceeded => ("membership_fanout_exceeded", 409, "Too many member rows to rename in one operation"),
    LastAdmin => ("last_admin", 409, "At least one project admin is required"),
    AppLimit => ("app_limit", 409, "The project already shows as many apps as it can"),
    AppTargetInvalid => ("app_target_invalid", 409, "The service has no such port or public address"),
    LastOperator => ("last_operator", 409, "At least one operator is required"),
    LastOwner => ("last_owner", 409, "At least one owner is required"),
    CursorExpired => ("cursor_expired", 410, "Cursor expired"),
    VersionConflict => ("version_conflict", 412, "Resource version changed"),
    PayloadTooLarge => ("payload_too_large", 413, "Request body too large"),
    UnsupportedMediaType => ("unsupported_media_type", 415, "Unsupported media type"),
    ImageNameInvalid => ("image_name_invalid", 400, "Not an image name"),
    ImageNotFound => ("image_not_found", 404, "The registry has no such image"),
    ImageAccessDenied => ("image_access_denied", 409, "The image does not exist or needs a login"),
    ImageUnsupported => ("image_unsupported", 409, "The image has no version that Canaveral runs"),
    ImageRegistryUnavailable => ("image_registry_unavailable", 503, "The image registry could not be reached"),
    UpgradeRequired => ("upgrade_required", 426, "WebSocket upgrade required"),
    PreconditionRequired => ("precondition_required", 428, "If-Match required"),
    ReceiptQuotaExceeded => ("receipt_quota_exceeded", 429, "Operation receipt quota reached"),
    RateLimited => ("rate_limited", 429, "Too many requests"),
    CertificateChangeForbidden => ("certificate_change_forbidden", 403, "Certificate changes require a control node"),
    RecoveryKeySignatureInvalid => ("recovery_key_signature_invalid", 403, "Recovery key signature does not verify"),
    RecoveryKeyNonceUsed => ("recovery_key_nonce_used", 409, "Recovery key rotation nonce already used"),
    UntrustedCertificateIssuer => ("untrusted_certificate_issuer", 409, "Issuing control node CA is not in the trust bundle"),
    NodeIdentityInUse => ("node_identity_in_use", 409, "Public identity already used by another node"),
    RoleHasReservations => ("role_has_reservations", 409, "Host role still has reservations"),
    ReservationLimitExceeded => ("reservation_limit_exceeded", 409, "Node reservation limit reached"),
    AssignmentAlreadyReserved => ("assignment_already_reserved", 409, "Assignment is reserved on another node"),
    StaleIncarnation => ("stale_incarnation", 409, "Node incarnation changed"),
    LastControlNode => ("last_control_node", 409, "At least one control node is required"),
    NodeHasReservations => ("node_has_reservations", 409, "Node still has reservations"),
    NodeHasDirectReservations => ("node_has_direct_reservations", 409, "Node still runs containers outside an organisation VM"),
    NodeNotActive => ("node_not_active", 409, "Node is not active"),
    NoRole => ("no_role", 409, "Node lacks the requested role"),
    ArchitectureMismatch => ("architecture_mismatch", 409, "Node architecture does not match"),
    InsufficientCpu => ("insufficient_cpu", 409, "Insufficient CPU"),
    InsufficientMemory => ("insufficient_memory", 409, "Insufficient memory"),
    InsufficientDisk => ("insufficient_disk", 409, "Insufficient disk"),
    InsufficientGpuMemory => ("insufficient_gpu_memory", 409, "Insufficient GPU memory"),
    NoEligibleNode => ("no_eligible_node", 409, "No node is available for placement"),
    NodeAffinityMismatch => ("node_affinity_mismatch", 409, "Node does not match required affinity"),
    NodeExcluded => ("node_excluded", 409, "Node is excluded from placement"),
    NodeFenced => ("node_fenced", 409, "Node is fenced"),
    NodeOverCommitted => ("node_over_committed", 409, "Node usage exceeds current capacity or budgets"),
    NodeTenancyMismatch => ("node_tenancy_mismatch", 409, "Node does not serve this organisation or workload kind"),
    PlatformMismatch => ("platform_mismatch", 409, "Node platform does not support this workload"),
    MacosGuestLimit => ("macos_guest_limit", 409, "Mac already has two macOS guests reserved"),
    PreemptionRequired => ("preemption_required", 409, "Placement requires preempting ephemeral reservations"),
    NodeDraining => ("node_draining", 409, "Node is draining"),
    InsufficientFailoverReserve => ("insufficient_failover_reserve", 409, "Insufficient failover reserve"),
    FailoverReserveOccupied => ("failover_reserve_occupied", 409, "Non-preemptible usage would occupy the failover reserve"),
    BudgetCpuExceeded => ("budget_cpu_exceeded", 422, "Budget and headroom exceed node CPU"),
    BudgetMemoryExceeded => ("budget_memory_exceeded", 422, "Budget and headroom exceed node memory"),
    BudgetDiskExceeded => ("budget_disk_exceeded", 422, "Budget and headroom exceed node disk"),
    BudgetGpuMemoryExceeded => ("budget_gpu_memory_exceeded", 422, "Budget and headroom exceed node GPU memory"),
    InvalidFailoverReserve => ("invalid_failover_reserve", 422, "Failover reserve exceeds the ephemeral budget"),
    PermanentQuota => ("permanent_quota", 409, "Permanent capacity exceeds policy"),
    PermanentBusy => ("permanent_busy", 409, "Outstanding execution must be cleared first"),
    PermanentManagementConflict => ("permanent_management_conflict", 409, "Resource management must be resolved first"),
    PermanentReportAuthority => ("permanent_report_authority", 409, "Node has no current observation authority"),
    PermanentReportStale => ("permanent_report_stale", 409, "Observation is outside the current generation or order"),
    PermanentPlacementStale => ("permanent_placement_stale", 409, "Placement no longer matches the live slot, generation or spec"),
    ServiceVersionNotKept => ("service_version_not_kept", 409, "This version of the service is not kept"),
    StackHistoryFull => ("stack_history_full", 409, "This project has no room for another stack because every recorded stack is still in use"),
    VolumeSwapUnsupported => ("volume_swap_unsupported", 409, "Two services cannot swap their volume writers in one release"),
    ReleaseNoProgress => ("release_no_progress", 409, "The release stopped after ten minutes without progress"),
    ReleaseNoRoom => ("release_no_room", 409, "The release stopped because no node had room for an extra copy"),
    ServiceReleaseRequiresStop => ("service_release_requires_stop", 409, "This release needs confirmation before stopping or removing services"),
    ServiceVersionVolumeMissing => ("service_version_volume_missing", 409, "A volume of this version no longer exists"),
    ServiceClockUnavailable => ("service_clock_unavailable", 503, "Service clock unavailable"),
    ClientPortClosed => ("client_port_closed", 403, "This port is not open to clients"),
    ClientHistoryUnavailable => ("client_history_unavailable", 503, "Connection history is unavailable on this control node"),
    ClientDeviceRequired => ("client_device_required", 426, "Update this client to connect with an enrolled device"),
    ClientDeviceLimit => ("client_device_limit", 409, "Remove a device first"),
    ClientDeviceSignIn => ("client_device_sign_in", 401, "Sign in again before using this device"),
    ClientDeviceRevoked => ("client_device_revoked", 401, "Sign in again to enrol this device"),
    ClientNoHealthyCopy => ("client_no_healthy_copy", 503, "No healthy copy is running"),
    ReleaseServiceUnready => ("release_service_unready", 503, "The new service copies did not become ready"),
    ClientHostUnreachable => ("client_host_unreachable", 503, "The machine it runs on did not answer"),
    ClientCopyLost => ("client_copy_lost", 503, "The connection was lost"),
    ClientConnectionRefused => ("client_connection_refused", 502, "The connection was not accepted"),
    ClientConnectionLimit => ("client_connection_limit", 429, "Too many open client connections"),
    EphemeralIntentConflict => ("ephemeral_intent_conflict", 409, "Request ID already has a different intent"),
    EphemeralTransition => ("ephemeral_transition", 409, "Request or lease transition is invalid"),
    EphemeralQuota => ("ephemeral_quota", 409, "Ephemeral quota exceeded"),
    EphemeralPauseUnsupported => ("ephemeral_pause_unsupported", 409, "This kind of environment cannot be paused"),
    EphemeralPausedDiskFull => ("ephemeral_paused_disk_full", 409, "Paused environments use all the disk they may use on this machine"),
    EphemeralClockUnavailable => ("ephemeral_clock_unavailable", 503, "Ephemeral clock unavailable"),
    PriorityLevelNotAllowed => ("priority_level_not_allowed", 403, "Project may not choose this priority level"),
    EphemeralPolicyDenied => ("ephemeral_policy_denied", 409, "Request is outside ephemeral policy"),
    EphemeralUnsatisfiable => ("ephemeral_unsatisfiable", 409, "No configured node can fit an empty placement"),
    EphemeralAdmissionChanged => ("ephemeral_admission_changed", 409, "Fair admission candidate or revision changed"),
    LeaseKeyClaimRaced => ("lease_key_claim_raced", 503, "Lease key claim raced with another proposal"),
    LeaseKeyAlreadyIssued => ("lease_key_already_issued", 409, "Lease key already issued"),
    CapabilityNotFound => ("capability_not_found", 404, "Capability resource not found"),
    CapabilityUnsupported => ("capability_unsupported", 422, "Capability operation unsupported"),
    CapabilityUnavailable => ("capability_unavailable", 503, "Target capability session unavailable"),
    CapabilityRemote => ("capability_remote", 503, "Target is on another node"),
    CapabilityBusy => ("capability_busy", 429, "Target capability session at capacity"),
    CapabilityLeaseEnded => ("capability_lease_ended", 410, "Capability lease ended"),
    CapabilityChannelLost => ("capability_channel_lost", 503, "Target capability channel lost"),
    CapabilityPublishUncertain => ("capability_publish_uncertain", 503, "Capability upload publication is uncertain"),
    CapabilityInvalidPath => ("invalid_path", 400, "Invalid capability path"),
    CapabilityPermissionDenied => ("permission_denied", 403, "Capability permission denied"),
    CapabilityConflict => ("conflict", 409, "Capability state conflict"),
    CapabilityLimitExceeded => ("limit_exceeded", 422, "Capability limit exceeded"),
    CapabilityDisplaySizeExceeded => ("display_size_exceeded", 422, "Display dimensions exceed the view limit"),
    CapabilityIntegrityMismatch => ("integrity_mismatch", 422, "Capability transfer integrity mismatch"),
    CapabilityCancelled => ("cancelled", 409, "Capability operation cancelled"),
    CapabilityDeadlineExceeded => ("deadline_exceeded", 504, "Capability deadline exceeded"),
    CapabilityIo => ("io", 502, "Target capability I/O failed"),
    CapabilitySshHostKeyChanged => ("ssh_host_key_changed", 502, "SSH host key changed"),
    IngressRefreshRateTooLow => ("ingress_refresh_rate_too_low", 400, "Ingress requires at least four refreshes per node per five seconds"),
    IngressAlreadyPublished => ("ingress_already_published", 409, "The route already has a TCP publication"),
    IngressInvalid => ("ingress_invalid", 400, "Invalid TCP publication"),
    IngressWildcardAddress => ("ingress_wildcard_address", 400, "A wildcard cannot be a listener address"),
    IngressLoopbackAddress => ("ingress_loopback_address", 400, "A loopback address cannot be a listener address"),
    IngressMeshAddress => ("ingress_mesh_address", 400, "A mesh address cannot be a listener address"),
    IngressProjectAddress => ("ingress_project_address", 400, "A project address cannot be a listener address"),
    IngressAddressDenied => ("ingress_address_denied", 400, "Listener address is not allowed"),
    IngressPortNotDelegated => ("ingress_port_not_delegated", 403, "Port is outside the project delegation"),
    IngressPortTaken => ("ingress_port_taken", 409, "Port is already reserved"),
    IngressRouteLimit => ("ingress_route_limit", 409, "Project publication limit reached"),
    IngressListenerLimit => ("ingress_listener_limit", 409, "Ingress node listener limit reached"),
    HostProjectNetworkLimit => ("host_project_network_limit", 409, "The node has reached its project slice limit"),
    ProjectHostAddressesExhausted => ("project_host_addresses_exhausted", 409, "The project slice has no free addresses"),
    ProjectHostSlicesExhausted => ("project_host_slices_exhausted", 409, "The project has no free host slices"),
    ProjectNetworkPoolExhausted => ("project_network_pool_exhausted", 409, "The installation has no free project networks"),
    ProjectNetworkCleanupPending => ("project_network_cleanup_pending", 409, "Project network cleanup is still pending"),
    IngressAttachmentUnavailable => ("ingress_attachment_unavailable", 409, "Ingress attachment could not be reserved"),
    IngressPlatformUnavailable => ("ingress_platform_unavailable", 409, "The ingress node has no live forwarding platform"),
    IngressNodeUnavailable => ("ingress_node_unavailable", 409, "Ingress node is unavailable"),
    IngressWithdrawalPending => ("ingress_withdrawal_pending", 409, "Listener withdrawal has not been proved"),
    HostnameInvalid => ("hostname_invalid", 400, "Invalid ingress hostname or web listener configuration"),
    HostnameReserved => ("hostname_reserved", 400, "The hostname belongs to a reserved DNS zone"),
    HostnameVerificationLimited => ("hostname_verification_limited", 429, "Hostname verification is temporarily rate limited"),
    HostnameAlreadyClaimed => ("hostname_already_claimed", 409, "The route or project already has a claim for this hostname"),
    TunnelProviderKeyDenied => ("tunnel_provider_key_denied", 403, "Use an active provider token with tunnel edit, DNS edit and zone read access"),
    TunnelProviderConfigurationInvalid => ("tunnel_provider_configuration_invalid", 400, "Check the account and zone of this provider token"),
    TunnelProviderMissing => ("tunnel_provider_missing", 409, "Ask an installation operator to configure a tunnel provider"),
    TunnelProviderInUse => ("tunnel_provider_in_use", 409, "Withdraw the hostnames using the provider before removing it"),
    TunnelScopeChanged => ("tunnel_scope_changed", 409, "Use a replacement key for the same provider account and zone"),
    TunnelHostnameNotDelegated => ("tunnel_hostname_not_delegated", 403, "Ask an installation operator to delegate this hostname to the project"),
    TunnelDelegationConflict => ("tunnel_delegation_conflict", 409, "Another project already publishes this hostname or holds its exact delegation"),
    TunnelOrganisationInactive => ("tunnel_organisation_inactive", 409, "The project's organisation is inactive. Ask an installation operator to reactivate it"),
    TunnelNoEligibleNode => ("tunnel_no_eligible_node", 409, "No eligible Linux ingress node can serve this organisation"),
    TunnelConnectorConflict => ("tunnel_connector_conflict", 409, "The connector nodes cannot serve this project alongside the published hostnames"),
    HostnameUnavailable => ("hostname_unavailable", 409, "The hostname is unavailable"),
    HostnameProofStale => ("hostname_proof_stale", 409, "Fresh DNS proof for this hostname generation is required"),
    HostnameLimit => ("hostname_limit", 409, "Project hostname limit reached"),
    HostnameConnectionLimit => ("hostname_connection_limit", 409, "Hostname connection limit exceeds the project or node connection limit"),
    HostnameProjectOrderLimit => ("hostname_project_order_limit", 409, "Project hostname order limit reached"),
    HostnameInstallationOrderLimit => ("hostname_installation_order_limit", 409, "Installation hostname order limit reached"),
    HostnameOrderNotDue => ("hostname_order_not_due", 409, "Hostname certificate order is not due"),
    HostnameOrderTransition => ("hostname_order_transition", 409, "Hostname certificate order cannot apply this transition"),
    HostnameOrderPending => ("hostname_order_pending", 409, "A hostname order attempt is unresolved"),
    HostnameWrappingKeyUnavailable => ("hostname_wrapping_key_unavailable", 503, "Hostname wrapping key is unavailable"),
    SharedWebListenerRequired => ("shared_web_listener_required", 409, "The node needs a shared HTTPS listener reservation"),
    SharedWebListenerInUse => ("shared_web_listener_in_use", 409, "The shared web listener reservation is in use"),
    HostnameAddressSourceUnconfirmed => ("hostname_address_source_unconfirmed", 409, "Remove the source node before moving its HTTPS address"),
    HostnameAddressSourceMismatch => ("hostname_address_source_mismatch", 409, "The move needs the hostname and its original reservation for this single address on ports 80 and 443. If the reservation changed, withdraw the hostname, then claim it on the replacement"),
    HostnameAddressTargetUnavailable => ("hostname_address_target_unavailable", 409, "The replacement must be an active Linux ingress node that accepts this organisation and can reserve ports 80 and 443 for this address"),
    HostnameAddressTunnel => ("hostname_address_tunnel", 409, "A tunnel hostname has no host address to move"),
    HostnameAddressInUse => ("hostname_address_in_use", 409, "A third node already holds or uses this address"),
    IngressClaimStale => ("ingress_claim_stale", 409, "Publication generation changed"),
    ModelInUse => ("model_in_use", 409, "A node still uses this model"),
    ModelRemoving => ("model_removing", 409, "This model is being removed"),
    ModelUnresolved => ("model_unresolved", 409, "The installation has no model with the ID the service names"),
    ModelNotFound => ("model_not_found", 404, "The publisher does not offer this model and revision"),
    ModelPublisherUnavailable => ("model_publisher_unavailable", 503, "The model publisher gave no usable answer"),
    Internal => ("internal", 500, "Internal error"),
    Unavailable => ("unavailable", 503, "Store unavailable"),
    VoterRequired => ("voter_required", 503, "Send the request to a control voter"),
    MeshFenceCapacity => ("mesh_fence_capacity", 503, "Mesh fencing capacity reached"),
    LossRetentionFull => ("loss_retention_full", 503, "Loss retention limit reached"),
    ControlQuorumUnavailable => ("control_quorum_unavailable", 503, "Control quorum unavailable"),
    ControlLeaderRequired => ("control_leader_required", 503, "Retry on the control leader"),
    ControlLeaderAddressUnavailable => ("control_leader_address_unavailable", 503, "Control leader address unavailable"),
    EnrolmentUnavailable => ("enrolment_unavailable", 503, "No advertised enrolment endpoint"),
}

/// Safe RFC 9457 body. Adapters return the same representation for all 404s.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Problem {
    #[serde(rename = "type")]
    pub type_uri: String,
    pub title: &'static str,
    pub status: u16,
    pub code: ErrorCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<&'static str>,
}

impl From<ErrorCode> for Problem {
    fn from(code: ErrorCode) -> Self {
        Self {
            type_uri: format!("urn:canaveral:problem:{}", code.code()),
            title: code.title(),
            status: code.status(),
            code,
            field: match code {
                ErrorCode::BudgetCpuExceeded
                | ErrorCode::BudgetMemoryExceeded
                | ErrorCode::BudgetDiskExceeded
                | ErrorCode::BudgetGpuMemoryExceeded => Some("/budgets"),
                ErrorCode::InvalidFailoverReserve => Some("/budgets/failoverReserve"),
                _ => None,
            },
        }
    }
}
