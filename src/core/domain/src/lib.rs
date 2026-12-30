#![forbid(unsafe_code)]

//! Phase 0 types and deterministic state machine.

mod apply;
mod apps;
mod backup_key;
#[cfg(doctest)]
mod boundary_fixtures;
mod cluster_records;
mod container;
mod mesh_authority;
mod model;
pub mod network;
pub use canaveral_domain_network::tunnel;
mod operation;
mod permanent;
pub mod persistence;
mod recovery_approval;
mod recovery_key;
mod remote_service;
mod service_history;
mod stack_release;
mod store;
mod wire;

pub use apply::{
    apply, apply_under, apply_under_with_executor_slots, ingress_limits, read_view, scan_changes,
    validate_setup_note, CommandRules, LeaseCredential, Maintenance, ReceiptQueue, PRUNE_LIMIT,
    RECEIPT_QUOTA, RECEIPT_REPLAY_WINDOW,
};
// The record layout is public only as `canaveral_domain::persistence::*`.
// Domain modules keep their crate-root paths.
pub(crate) use apply::{Reader, Record, RecordKey, Transaction};
pub(crate) use canaveral_domain_cluster::*;
// Cluster's crate, at the module path domain code names it by.
pub use apps::{
    AppHistory, AppIcon, AppReport, AppState, AppTarget, AppTile, AppView, ShownApp, ShownApps,
    APP_REPORT_SECONDS, APP_START_SECONDS, MAX_SHOWN_APPS,
};
pub(crate) use canaveral_domain_cluster as cluster;
pub use canaveral_domain_cluster::settings;
mod client_devices;
mod client_history;
pub use canaveral_domain_compute::{VmBoot, VmSpec, LINUX_VM_FEATURE};
pub(crate) use canaveral_domain_environment::*;
pub(crate) use canaveral_domain_network::{hostname::*, hostname_order::*, ingress::*};
pub(crate) use canaveral_domain_storage::*;
pub use client_devices::{ClientDevice, ClientDeviceProof, ClientDeviceRecord, MAX_CLIENT_DEVICES};
pub use client_history::{
    ClientHistoryIndex, ClientHistoryPage, ClientHistoryPosition, ClientHistoryPrincipal,
    ClientHistoryRow, CLIENT_HISTORY_BATCH, CLIENT_HISTORY_CAP, CLIENT_HISTORY_DAYS,
};
pub(crate) use cluster_records::*;
pub(crate) use container::*;
pub(crate) use store::*;
pub use wire::{WatchMessage, WatchRefusal};
// The coordinator surface. Owner items stay reachable at the crate root through
// the crate-private globs above; only the items named below are public, at the
// `canaveral_domain::X` paths callers already use.
pub use apply::compose::StatelessReplacement;
pub use backup_key::{
    encode_backup_unlock, parse_backup_unlock, BackupKeyRequest, BACKUP_KEY_CONTEXT,
};
pub use canaveral_domain_cluster::{
    control_authority_lost, eligible_control_learner, member_write_needs_membership,
    permanent_assignment, valid_mesh_endpoint, Ability, Bucket, CapacityLedger, ControlCaIssuer,
    ControlSetConfirmation, DiskInventory, GivesWay, HostPlatform, HostRole, Installation,
    JoinMaterial, JoinToken, JoinTokenState, LeaseAdmission, LeaseBinding, LeasePosition,
    LeaseRenewal, LevelEdit, LevelId, LevelKind, Node, NodeActor, NodeBudgets, NodeCluster,
    NodeDefaults, NodeHealth, NodeInventory, NodeRoles, NodeSoftware, NodeState, NodeTenancy,
    PermanentProtection, PermanentWork, PlacementDecision, PlacementHold, PlacementRequest,
    PriorityLevels, PriorityLevelsEdit, ProjectPriority, ProtectedExecution, PublicControlCa,
    PublicNodeIdentity, Replaced, ReportPermit, ReservationRequest, Resources, RunningProgram,
    VirtualisationInventory, WaitingSlot, WorkloadKind, CONTROL_ROLE_EFFECT_VERSION, INITIAL_EPOCH,
    LEASE_DURATION_NS, LEASE_EPOCH, MAX_API_INTEGER, MAX_MAINTENANCE_DURATION_NS,
    MAX_NODE_RESERVATIONS, MESH_ENDPOINT_PREFIX,
};
pub use canaveral_domain_container::HOST_EXECUTION_SLOTS;
pub use canaveral_domain_environment::{
    BulkLeaseRefusal, EphemeralAdmission, EphemeralChoice, EphemeralHoldGrant, EphemeralImage,
    EphemeralKind, EphemeralLease, EphemeralNotice, EphemeralOffer, EphemeralPolicy,
    EphemeralPreemption, EphemeralRequest, EphemeralScope, EphemeralSpec, EphemeralState,
    ImageSource, LeaseScope, LeaseTarget, NetworkAccess, PauseProblem, SIMULATOR_RESOURCES,
};
pub use canaveral_domain_identity::{
    authorise, authorise_under, operator_decision, Account, Action, Actor, CanvasKind, CanvasPlace,
    CredentialKind, KeyAction, Operator, OperatorState, Organisation, OrganisationMember,
    OrganisationProjection, OrganisationRole, OrganisationState, OwnerSetup, PasswordHash,
    Principal, Project, ProjectCanvas, ProjectKey, ProjectMember, ProjectRole, ProjectRules,
    Session, SetupAudit, SetupGrant, Verifier, Visibility, CANVAS_EDGE, MAX_CANVAS_PLACES,
    MAX_PASSWORD_BYTES, MAX_SESSION_LIFETIME, MAX_SETUP_LIFETIME, OPERATOR_ORGANISATION_FIELDS,
};
pub use canaveral_domain_network::{
    canonical_hostname, projected_hostname, replay_canonical_hostname, AcmeEnvironment,
    HostnameAcmeAccount, HostnameAcmeAccountUpdate, HostnameCertificate,
    HostnameCertificateLifetime, HostnameCertificateMaterial, HostnameCertificateState,
    HostnameCertificateStatus, HostnameChallengeGrant, HostnameChallengeResponse, HostnameClaim,
    HostnameHttpGrant, HostnameHttpsGrant, HostnameLimits, HostnameOrder, HostnameOrderFailure,
    HostnameOrderState, HostnameOrderUpdate, HostnameProofResult, HostnameQuery, HostnameState,
    HostnameStatus, HostnameVerification, HostnameWrappingKeyCheck, HostnameWrappingKeyIssue,
    HostnameWrappingKeyStatus, IngressBackend, IngressBind, IngressLimits, IngressObservations,
    IngressPortRange, IngressPreparation, IngressProjection, IngressPublication, IngressQuery,
    IngressReason, IngressRetirement, IngressRuntimeState, IngressState, IngressStatus,
    SharedWebListeners, WrappedHostnameKey, EARLIEST_CERTIFICATE_DATE,
    HOSTNAME_CHALLENGE_FRESH_SECONDS, HOSTNAME_FAILED_PROOF_INTERVAL, HOSTNAME_ORDER_RETRY_SECONDS,
    HOSTNAME_PROOF_MAX_AGE, INGRESS_ACK_BUDGET_MILLIS, INGRESS_ACTIVATION_MARGIN_SECONDS,
    INGRESS_FASTEST_REFRESH_MILLIS, INGRESS_GRANT_SECONDS, INGRESS_PROJECTION_VERSION,
    INGRESS_REFRESH_WINDOW_MILLIS, MAX_HOSTNAME_CHAIN_BYTES, MAX_HOSTNAME_ORDERS_PER_DAY,
    MAX_HOSTNAME_PRIVATE_KEY_BYTES, MAX_INGRESS_BINDS, MAX_INGRESS_LISTENERS_PER_NODE,
};
pub use canaveral_domain_storage::{
    database_object, database_service_id, default_volume_name, moved_volume_engine_id,
    own_image_object, secret_object, volume_consumer_id, volume_detach_proof_id, volume_engine_id,
    volume_move_copy_id, volume_object, volume_snapshot_engine_id, volume_snapshot_object,
    Database, DatabaseDisk, DatabasePhase, DatabaseRuntime, DatabaseServer, DatabaseSpec,
    DatabaseState, DatabaseStatus, Model, ModelCopy, ModelFile, ModelProgress, ModelRefusal,
    ModelReport, ModelSpec, OldSecretValue, OwnImage, OwnImageFormat, OwnImageSpec, SealedSecret,
    SealedServiceSecret, Secret, SecretDeliveries, SecretReentry, SecretsKeyChange, SecretsKeyId,
    SecretsKeyState, SecretsKeyStep, SecretsRotation, SecretsRotationNode, SecretsRotationProblem,
    SecretsRotationReason, SecretsRotationStatus, ServiceSecrets, Volume, VolumeAccess,
    VolumeCondition, VolumeCopy, VolumeDispatch, VolumeEngineFloor, VolumeEngineState, VolumeEvent,
    VolumeExposure, VolumeMove, VolumeMoveBlock, VolumeMoveFailure, VolumeMoveFirstCopy,
    VolumeMoveJob, VolumeMovePass, VolumeMovePhase, VolumeMovePreview, VolumeMoveProof,
    VolumeMoveReport, VolumeMoveSide, VolumeMoveStatus, VolumeMoveStep, VolumeObservation,
    VolumeOperation, VolumePlacement, VolumeRecoveryAction, VolumeRefusal, VolumeReport,
    VolumeRequirements, VolumeSnapshot, VolumeSnapshotBlock, VolumeSnapshotData,
    VolumeSnapshotFailure, VolumeSnapshotJob, VolumeSnapshotPreview, VolumeSnapshotProblem,
    VolumeSnapshotReport, VolumeSnapshotResult, VolumeSnapshotSchedule, VolumeSnapshotSource,
    VolumeSnapshotState, VolumeSnapshotTask, VolumeSnapshotTimes, VolumeSpec, VolumeState,
    VolumeUsage, MAX_MODEL_FILES, MAX_MODEL_NODES, MAX_OWN_IMAGES, MAX_PROJECT_SECRETS,
    MAX_SECRET_VALUE_BYTES, MAX_SERVED_DATABASE_NAME, MAX_SNAPSHOT_PAUSE_SECONDS,
    MAX_SNAPSHOT_RESTORES, MAX_VOLUME_MOVE_KEEP_SECONDS, MIN_DATABASE_BYTES, SECRET_PADDING_BYTES,
    VOLUME_MOVE_FEATURE, VOLUME_MOVE_KEEP_SECONDS, VOLUME_SNAPSHOT_FEATURE,
    VOLUME_SNAPSHOT_FOLLOW_FEATURE,
};
pub use canaveral_plugin::PluginName;
pub use cluster_records::{
    check_lease_renewal, control_relay_allows, loss_detector_operation, may_retire_vm,
    relay_authority, remove_control_authority, retired_container_execution, terminal_remote_work,
    ExecutionLossBounds, LossTimingProfile, LossTimingProvenance, MeshDrainBounds,
    ProtectedHostLiveness, ProtectedHostLoss, RelayAuthority,
};
pub use container::{
    absolute_guest_path, container_launch_digest, environment_name_valid, environment_value_valid,
    folders_valid, plan_lost, plan_visit, process_items_valid, service_volume_destination_valid,
    slot_withdrawing, start_arguments_valid, ClientDoor, ClientPrincipal, ClientTarget,
    DatabaseLaunch, EnvironmentVariable, HealthCheck, ImageName, LostAction, LostPermit,
    ProjectImage, RegistryBlob, RegistryImageDescriptor, RegistryImageRef, RegistryPlatform,
    RegistryRepository, RestartPolicy, ServiceContainer, ServiceEndpoint, ServiceEndpointCursor,
    ServiceEndpointPage, ServiceImage, ServiceImages, ServiceModelRef, ServicePort,
    ServiceProbeReport, ServiceSecretRef, ServiceSpec, ServiceVolumeRef, VisitAction,
    VisitPlacement, INTERNET_READY_FEATURE, MAX_ENVIRONMENT_BYTES, MAX_ENVIRONMENT_VARIABLES,
    MAX_PROJECT_IMAGES, MAX_SERVICE_CONTAINERS, MAX_SERVICE_REPLICAS, MAX_TEMPORARY_FOLDERS,
    SERVICE_ENDPOINT_CONSUMER_MARGIN_SECONDS, SERVICE_ENVIRONMENT_FEATURE, SERVICE_FEATURES,
    SERVICE_FOLDERS_FEATURE, SERVICE_IMAGE_FEATURE, SERVICE_INTERNET_FEATURE,
    SERVICE_OBSERVATION_STALE_SECONDS, SERVICE_SECRETS_FEATURE, SERVICE_SECRET_ENVIRONMENT_FEATURE,
    TEMPORARY_FOLDER_BYTES,
};
pub use container::{EXECUTOR_CONTROL_CHANGE_FEATURE, EXECUTOR_VOLUMES_FEATURE};
pub use mesh_authority::{MeshFences, MeshReadBack, MeshRevision, MeshRevocation};
pub use model::{
    committed_seconds, issuer_deadline, Applied, Collection, Command, CommandV2, DatabaseStart,
    ErrorCode, Fingerprint, Mutation, Object, Operation, Outcome, Problem, ProjectRoleChange,
    ProjectRoleChangeActor, ProjectScope, Resource, Timestamp, Version, CLOCK_TICK_CAP,
};
pub use permanent::{
    ClusterVmOffer, ImageRef, PermanentCondition, PermanentConditionType, PermanentConfig,
    PermanentExecution, PermanentExit, PermanentHold, PermanentKind, PermanentManager,
    PermanentObservation, PermanentObservationState, PermanentReconcileItem, PermanentReservation,
    PermanentResolution, PermanentResource, PermanentRun, PermanentRunUpdate, PermanentSlot,
    PermanentSpec, PermanentState, PlacementBlockReason, RemotePlacementStep, ReplicaReport,
    ReplicaState, ReplicaSteps, RouteAudience, RouteBackend, RouteListener, RouteSpec, SecretRef,
    StopEvidence, VmDoor, VolumeRef,
};
pub use recovery_approval::{
    approval_message, verify_approval, ApprovalFormatError, ApprovalWindow, RecoveryApproval,
    RecoveryLogPosition, SignedRecoveryApproval, MAX_RECOVERY_APPROVAL_BYTES,
    MAX_RECOVERY_APPROVAL_LIFETIME_SECS, RECOVERY_APPROVAL_CLOCK_SKEW_SECS,
    RECOVERY_APPROVAL_CONTEXT,
};
pub use recovery_key::{
    recovery_key_fingerprint, rotation_message, valid_recovery_public_key, verify_rotation,
    RecoveryKey, RecoveryKeyStatus, MAX_RECOVERY_ROTATIONS, RECOVERY_ROTATION_CONTEXT,
};
pub use remote_service::{
    EarlierSettings, HomeTrial, HomeTrialPhase, MoveReason, PlacementTime, RemoteDispatch,
    RemotePlacement, RemoteProgress, RemoteRefusal, RemoteResult, RemoteVolumeWork, RolloutFailure,
    ServiceMove, ServiceMoves, ServiceRollout, ServiceVolumeCopy, SettlingCopy, StandIn,
    StartupTrial, WithdrawnSlot, YieldedCopy,
};
pub use service_history::{
    KeptServiceVersion, ServiceChange, ServiceChangeActor, ServiceHistory, ServiceVersion,
    ServiceVersions, MAX_SERVICE_VERSIONS,
};
pub use stack_release::*;
pub use store::LocalVolumeCursor;
pub use store::MAX_OPEN_PERMITS;
pub use store::{
    Batch, Change, ChangeRecord, Cursor, EphemeralExpiryCursor, EphemeralExpiryPage,
    EphemeralExpiryTarget, GrantCandidate, Me, MemoryStore, PasswordChange, Query, QueryKind,
    ReadResult, Scope, StorageResult, Store, StoreError, Subject, Versioned, View, WatchGrant,
    WatchScope, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, PHASE_ZERO_CHANGE_RETENTION,
};

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub mod container_output;

/// A host executor names a runtime it lacks, or one that is there and does
/// not work. An earlier executor names neither.
pub const CONTAINER_RUNTIME_ABSENT: &str = "container_runtime_absent";
pub const CONTAINER_RUNTIME_BROKEN: &str = "container_runtime_broken";
pub const VM_RUNTIME_ABSENT: &str = "vm_runtime_absent";
pub const VM_RUNTIME_BROKEN: &str = "vm_runtime_broken";
