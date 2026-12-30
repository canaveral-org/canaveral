use crate::{
    Account, Actor, CanvasPlace, ControlCaIssuer, EphemeralAdmission, EphemeralOffer,
    EphemeralPolicy, EphemeralPreemption, EphemeralRequest, EphemeralScope, EphemeralSpec,
    Installation, JoinToken, KeyAction, LeaseScope, LevelId, LevelKind, Node, NodeActor,
    NodeBudgets, NodeDefaults, NodeInventory, NodeRoles, NodeTenancy, Operator, Organisation,
    OrganisationMember, OrganisationRole, OrganisationState, PasswordHash, PermanentManager,
    PermanentResource, PermanentSpec, PlacementHold, PlacementRequest, PriorityLevels,
    PriorityLevelsEdit, Project, ProjectKey, ProjectMember, ProjectRole, PublicControlCa,
    PublicNodeIdentity, ReplicaReport, Session, SetupAudit, SetupGrant, Verifier,
};
pub use canaveral_domain_foundation::{
    committed_seconds, issuer_deadline, Collection, ErrorCode, Fingerprint, Object, Problem,
    ProjectScope, Timestamp, Version, CLOCK_TICK_CAP,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// What a start of a database commits: its settings when it had none, and
/// the server to run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatabaseStart {
    pub server: crate::DatabaseServer,
    pub launch: crate::DatabaseLaunch,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Resource {
    Installation(Installation),
    Node(Node),
    NodeDefaults(NodeDefaults),
    PriorityLevels(Box<PriorityLevels>),
    SettingChange(Box<crate::settings::SettingChange>),
    JoinToken(JoinToken),
    Ephemeral(Box<EphemeralRequest>),
    Permanent(Box<PermanentResource>),
    Volume(Box<crate::Volume>),
    Database(Box<crate::Database>),
    VolumeSnapshot(Box<crate::VolumeSnapshot>),
    Model(Box<crate::Model>),
    Secret(Box<crate::Secret>),
    OwnImage(Box<crate::OwnImage>),
    Organisation(Organisation),
    OrganisationMember(OrganisationMember),
    Project(Project),
    ProjectMember(ProjectMember),
    ProjectRoleChange(ProjectRoleChange),
    ProjectKey(ProjectKey),
    SetupAudit(SetupAudit),
    Operator(Operator),
    Account(Account),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRoleChange {
    pub id: Uuid,
    pub project: ProjectScope,
    pub project_member_id: Uuid,
    pub organisation_member_id: Uuid,
    pub account_id: Uuid,
    pub changed_by: ProjectRoleChangeActor,
    pub from: Option<ProjectRole>,
    pub to: Option<ProjectRole>,
    pub changed_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRoleChangeActor {
    pub organisation_member_id: Uuid,
    pub account_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

impl Resource {
    pub fn version(&self) -> Version {
        match self {
            Self::Installation(value) => value.version,
            Self::Node(value) => value.version,
            Self::NodeDefaults(value) => value.version,
            Self::PriorityLevels(value) => value.version,
            Self::SettingChange(_) => 1,
            Self::JoinToken(value) => value.version,
            Self::Permanent(value) => value.version,
            Self::Volume(value) => value.version,
            Self::Database(value) => value.version,
            Self::VolumeSnapshot(value) => value.version,
            Self::Model(value) => value.version,
            Self::Secret(value) => value.version,
            Self::OwnImage(value) => value.version,
            Self::Ephemeral(value) => value.version,
            Self::Organisation(value) => value.version,
            Self::OrganisationMember(value) => value.version,
            Self::Project(value) => value.version,
            Self::ProjectMember(value) => value.version,
            Self::ProjectRoleChange(_) => 1,
            Self::ProjectKey(value) => value.version,
            Self::SetupAudit(value) => value.version,
            Self::Operator(value) => value.version,
            Self::Account(value) => value.version,
        }
    }

    pub(crate) fn set_version(&mut self, version: Version) {
        match self {
            Self::Installation(value) => value.version = version,
            Self::Node(value) => value.version = version,
            Self::NodeDefaults(value) => value.version = version,
            Self::PriorityLevels(value) => value.version = version,
            Self::SettingChange(_) => unreachable!("setting changes are append-only"),
            Self::JoinToken(value) => value.version = version,
            Self::Permanent(value) => value.version = version,
            Self::Volume(value) => value.version = version,
            Self::Database(value) => value.version = version,
            Self::VolumeSnapshot(value) => value.version = version,
            Self::Model(value) => value.version = version,
            Self::Secret(value) => value.version = version,
            Self::OwnImage(value) => value.version = version,
            Self::Ephemeral(value) => value.version = version,
            Self::Organisation(value) => value.version = version,
            Self::OrganisationMember(value) => value.version = version,
            Self::Project(value) => value.version = version,
            Self::ProjectMember(value) => value.version = version,
            Self::ProjectRoleChange(_) => unreachable!("role changes are append-only"),
            Self::ProjectKey(value) => value.version = version,
            Self::SetupAudit(value) => value.version = version,
            Self::Operator(value) => value.version = version,
            Self::Account(value) => value.version = version,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Mutation {
    Tunnel {
        command: crate::tunnel::TunnelMutation,
    },
    AddModel {
        id: Uuid,
        spec: Box<crate::ModelSpec>,
        nodes: Vec<Uuid>,
    },
    SetModelNodes {
        id: Uuid,
        nodes: Vec<Uuid>,
    },
    RemoveModel {
        id: Uuid,
    },
    /// A node says what it holds of one model.
    ReportModel {
        node: NodeActor,
        id: Uuid,
        report: crate::ModelReport,
    },
    SetHostnameLimits {
        limits: crate::HostnameLimits,
    },
    SetSharedWebListeners {
        node_id: Uuid,
        listeners: crate::SharedWebListeners,
    },
    MoveHostnameAddress {
        route: Object,
        source_node_id: Uuid,
        target_node_id: Uuid,
        address: std::net::IpAddr,
    },
    ClaimHostname {
        route: Object,
        route_generation: Version,
        nodes: Vec<Uuid>,
    },
    VerifyHostname {
        route: Object,
        verification: Option<crate::HostnameVerification>,
        ownership_epoch: Version,
    },
    RefreshHostnameProof {
        route: Object,
        verification: crate::HostnameVerification,
        ownership_epoch: Version,
    },
    WithdrawHostname {
        route: Object,
    },
    AuthorizeHostnameServing {
        route: Object,
        generation: Version,
        node: NodeActor,
        deadline: Timestamp,
    },
    ObserveHostnameNode {
        route: Object,
        generation: Version,
        node: NodeActor,
        identity_revision: Option<Version>,
        withdrawn: bool,
    },
    /// The leader's time of day. Certificate dates are compared with it: the
    /// service clock stands still while control is off.
    SetCertificateClock {
        time_of_day: Timestamp,
    },
    CheckHostnameWrappingKey {
        check: crate::HostnameWrappingKeyCheck,
    },
    UpdateHostnameAcmeAccount {
        environment: crate::AcmeEnvironment,
        expected_revision: Version,
        update: crate::HostnameAcmeAccountUpdate,
    },
    BeginHostnameOrder {
        route: Object,
        generation: Version,
        attempt_id: Uuid,
    },
    UpdateHostnameOrder {
        route: Object,
        generation: Version,
        attempt_id: Uuid,
        expected_revision: Version,
        update: crate::HostnameOrderUpdate,
    },
    FinishHostnameOrder {
        route: Object,
        generation: Version,
        attempt_id: Uuid,
    },
    IssueIngressProjection {
        node: NodeActor,
        identity_revision: Version,
        observations: crate::IngressObservations,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        challenge_ack: Option<Version>,
        /// The node serves HTTPS, so its hostnames get backend access. The
        /// entry decides: without it, apply gives the result it gave before
        /// schema 66.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        serves_https: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connector_ready: Option<bool>,
    },
    SetIngressLimits {
        limits: crate::IngressLimits,
    },
    SetIngressAddresses {
        node_id: Uuid,
        addresses: Vec<std::net::IpAddr>,
    },
    SetIngressDelegation {
        project: ProjectScope,
        ranges: Vec<crate::IngressPortRange>,
    },
    SetIngressPermission {
        member: Object,
        allowed: bool,
    },
    PublishIngress {
        route: Object,
        binds: Vec<crate::IngressBind>,
        route_generation: Version,
    },
    WithdrawIngress {
        route: Object,
    },
    /// A node reports a durable retirement floor after closing the listener
    /// and all its streams. Control may instead apply a confirmed fence.
    ConfirmIngressWithdrawal {
        route: Object,
        node: NodeActor,
        identity_revision: Option<Version>,
        generation: Version,
    },
    RemotePlacement {
        controller: NodeActor,
        time: crate::PlacementTime,
        action: Box<crate::RemotePlacement>,
        /// Control places a service that names a secret only on a host that
        /// delivers it. A command from before hosts did leaves this out.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        secret_files: bool,
        /// Revalidate the move with the one-at-a-time rollout rules.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        service_steps: bool,
    },
    /// Create or replace the tile of a service on the members' dashboard.
    ShowApp {
        project: ProjectScope,
        service_id: Uuid,
        tile: crate::AppTile,
    },
    HideApp {
        project: ProjectScope,
        service_id: Uuid,
    },
    /// The caller's own choice.
    SetAppFavourite {
        project: ProjectScope,
        service_id: Uuid,
        favourite: bool,
    },
    /// Tell the project's admins that an app does not work.
    ReportApp {
        project: ProjectScope,
        service_id: Uuid,
    },
    ClearAppReport {
        project: ProjectScope,
        service_id: Uuid,
    },
    CreateDatabase {
        object: Object,
        spec: crate::DatabaseSpec,
        /// The server to run. An entry without one only declares.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch: Option<Box<crate::DatabaseLaunch>>,
    },
    /// Starts the server of a database, or stops it when `start` is absent.
    SetDatabaseRunning {
        object: Object,
        start: Option<Box<crate::DatabaseStart>>,
    },
    DeleteDatabase {
        object: Object,
    },
    BindDatabase {
        object: Object,
        service_id: Option<Uuid>,
    },
    /// The control leader names the key that seals every secret. The first
    /// key stays: a different one is refused.
    RegisterSecretsKey {
        key_id: crate::SecretsKeyId,
    },
    /// An operator wants another key. The leader makes it and takes the steps.
    ReplaceSecretsKey,
    ChangeSecretsKey {
        step: crate::SecretsKeyStep,
    },
    CreateSecret {
        object: Object,
        name: String,
        sealed: crate::SealedSecret,
    },
    /// `revision` is the one `sealed` was bound to. Only the next one is
    /// accepted, or the value could never be opened again.
    ReplaceSecret {
        object: Object,
        revision: Version,
        sealed: crate::SealedSecret,
    },
    DeleteSecret {
        object: Object,
    },
    AddOwnImage {
        object: Object,
        spec: Box<crate::OwnImageSpec>,
    },
    RemoveOwnImage {
        object: Object,
    },
    CreateVolume {
        object: Object,
        spec: crate::VolumeSpec,
        #[serde(default, skip_serializing_if = "crate::PermanentManager::is_direct")]
        manager: crate::PermanentManager,
        /// Fill the volume from this snapshot before anything uses it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot_id: Option<Uuid>,
    },
    /// Before schema 65, the only change to a volume. Kept so that a log
    /// from then gives the same results: it never grows a volume in use.
    GrowVolume {
        object: Object,
        size_bytes: u64,
    },
    EditVolume {
        object: Object,
        name: Option<String>,
        size_bytes: Option<u64>,
        manager: crate::PermanentManager,
    },
    ManageVolume {
        object: Object,
        manager: crate::PermanentManager,
    },
    /// How full the filesystem of an attached volume is, from its host.
    ReportVolumeUsage {
        object: Object,
        copy_id: Uuid,
        epoch: Version,
        usage: crate::VolumeUsage,
    },
    DeleteVolume {
        object: Object,
    },
    CreateVolumeSnapshot {
        object: Object,
        volume_id: Uuid,
    },
    DeleteVolumeSnapshot {
        object: Object,
    },
    /// What the node made of its work on a snapshot.
    ReportVolumeSnapshot {
        object: Object,
        report: crate::VolumeSnapshotReport,
    },
    /// Turn the volume's own snapshots on, change them or turn them off.
    SetVolumeSnapshotSchedule {
        object: Object,
        times: Option<crate::VolumeSnapshotTimes>,
    },
    /// Make the snapshot that is due, for the node that has the volume.
    RunVolumeSnapshotSchedule {
        object: Object,
        snapshot_id: Uuid,
    },
    AllocateVolume {
        object: Object,
        copy_id: Uuid,
        node: NodeActor,
        expected_ledger: Version,
    },
    GrantVolumeAttachments {
        work: crate::PermanentWork,
    },
    RefreshPermanentVolumes {
        object: Object,
        replica: u16,
    },
    BeginVolumeOperation {
        object: Object,
        copy_id: Uuid,
        generation: Version,
        epoch: Version,
        operation: crate::VolumeOperation,
    },
    ReportVolume {
        object: Object,
        report: crate::VolumeReport,
    },
    DiscardVolumeCopy {
        object: Object,
        copy_id: Uuid,
        epoch: Version,
    },
    ClearVolumeHold {
        object: Object,
        copy_id: Uuid,
        epoch: Version,
    },
    StartVolumeMove {
        object: Object,
        id: Uuid,
        copy_id: Uuid,
        node_id: Uuid,
        keep_seconds: u64,
    },
    CancelVolumeMove {
        object: Object,
        id: Uuid,
    },
    /// Remove the second copy before its time.
    RemoveVolumeMoveCopy {
        object: Object,
        id: Uuid,
        /// Also while the volume itself is lost or its node is away.
        even_if_last: bool,
    },
    ReportVolumeMove {
        object: Object,
        id: Uuid,
        report: crate::VolumeMoveReport,
    },
    /// The step that control finds due.
    AdvanceVolumeMove {
        object: Object,
        id: Uuid,
        give_up: bool,
    },

    CreatePermanent {
        object: Object,
        spec: Box<PermanentSpec>,
        manager: PermanentManager,
    },
    CreateClusterVm {
        object: Object,
        spec: Box<PermanentSpec>,
        manager: PermanentManager,
    },
    EditPermanent {
        object: Object,
        patch: serde_json::Value,
        manager: PermanentManager,
    },
    /// Records or advances an installation of a stack's services.
    StackRelease {
        project: ProjectScope,
        name: String,
        action: crate::StackReleaseAction,
    },
    /// Gives a service the settings and images of an earlier generation.
    RollBackService {
        object: Object,
        generation: Version,
        manager: PermanentManager,
    },
    DeletePermanent {
        object: Object,
    },
    ManagePermanent {
        object: Object,
        manager: PermanentManager,
    },
    PermitPermanentReport {
        object: Object,
        replica: u16,
        generation: Version,
        node: NodeActor,
    },
    ReportPermanent {
        object: Object,
        report: ReplicaReport,
    },
    SetPermanentProtection {
        object: Object,
        protection: crate::PermanentProtection,
    },
    UpdatePermanentRun {
        work: crate::PermanentWork,
        update: crate::PermanentRunUpdate,
    },
    FencePermanentExecution {
        object: Object,
        replica: u16,
        permit_id: Version,
    },
    ReportServiceProbe {
        work: crate::PermanentWork,
        report: crate::ServiceProbeReport,
    },
    RefreshServiceReadiness {
        work: crate::PermanentWork,
    },
    FinishServiceScaleDown {
        object: Object,
        replica: u16,
    },
    ConfirmPermanentRemoval {
        object: Object,
    },
    RelativeTime {
        seconds: Option<u32>,
        mutation: Box<Mutation>,
    },
    AdvanceClock {
        expected_at: Timestamp,
        elapsed_seconds: u8,
    },
    Initialise {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        control_only: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lab_loss_timing: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        protected_host_failover: bool,
        installation_id: Uuid,
        node_id: Uuid,
        installation_name: String,
        node_name: String,
        inventory: NodeInventory,
        operator_setup: SetupGrant,
    },
    RefreshOperatorSetup {
        setup: SetupGrant,
    },
    ObserveHost {
        node: NodeActor,
        received_at: Timestamp,
        previous_revision: Version,
        inventory: NodeInventory,
    },
    ReportInventory {
        node_id: Uuid,
        incarnation: u64,
        inventory: NodeInventory,
    },
    ConfigureNode {
        node: NodeActor,
        name: Option<String>,
        roles: Option<NodeRoles>,
        budgets: Option<NodeBudgets>,
        tenancy: Option<NodeTenancy>,
    },
    SetNodeDefaults {
        roles: NodeRoles,
        budgets: NodeBudgets,
    },
    ChangeJoinDefaults {
        roles: NodeRoles,
        budgets: NodeBudgets,
    },
    ChangeSetting {
        place: crate::settings::SettingsPlace,
        key: String,
        edit: crate::settings::SettingEdit,
    },
    SetPriorityLevels {
        edit: Box<PriorityLevelsEdit>,
    },
    /// The highest level a project may choose. `None` follows the cluster.
    SetProjectPriorityMaximum {
        project: ProjectScope,
        maximum: Option<LevelId>,
    },
    /// The level of one app, virtual machine or database. `None` takes the
    /// default of its kind again.
    SetWorkPriority {
        project: ProjectScope,
        work_kind: LevelKind,
        id: Uuid,
        level: Option<LevelId>,
    },
    /// The copies of apps and virtual machines that wait for room now, in
    /// order. Sent by the leader's scheduler when they change.
    NoteWaiting {
        node: NodeActor,
        slots: Vec<(Object, u16)>,
    },
    CreateJoinToken {
        id: Uuid,
        verifier: Verifier,
        ttl_seconds: Option<u32>,
        name: Option<String>,
        roles: Option<NodeRoles>,
    },
    RevokeJoinToken {
        id: Uuid,
    },
    EnrolNode {
        node_id: Uuid,
        previous_incarnation: Option<u64>,
        name: String,
        inventory: NodeInventory,
        mesh_public_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enrolment_public_key: Option<String>,
        endpoints: Vec<String>,
    },
    ActivateNode {
        node: NodeActor,
        certificate_fingerprint: String,
        certificate_issuer: ControlCaIssuer,
        control_ca: Option<PublicControlCa>,
    },
    PublishControlCa {
        node: NodeActor,
        ca: PublicControlCa,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enrolment_public_key: Option<String>,
    },
    ReplaceNodeEnrolmentKey {
        node: NodeActor,
        previous_key: String,
        replacement_key: String,
    },
    ConfirmControlSet {
        node: NodeActor,
        confirmation: crate::ControlSetConfirmation,
    },
    RemoveNode {
        node: NodeActor,
        force: bool,
    },
    RotateNodeIdentity {
        node: NodeActor,
        identity: PublicNodeIdentity,
    },
    AssignPermanent {
        object: Object,
        replica: u16,
        generation: Version,
        node: NodeActor,
        expected_revision: Version,
    },
    Assign {
        node: NodeActor,
        expected_revision: Version,
        workload_id: Uuid,
        request: PlacementRequest,
        /// The permanent slot this placement is for. Required exactly when
        /// `workload_id` is a permanent slot identity.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<crate::PermanentSlot>,
    },
    SetPlacementHold {
        node: NodeActor,
        expected_revision: Version,
        hold: PlacementHold,
    },
    /// An operator drains or undrains a node for planned moves. It sets only
    /// the draining flag of the committed placement hold, through the same
    /// transition as `SetPlacementHold`, at the ledger revision current when
    /// it applies. The command's `if_match` is the node's version. It never
    /// changes the fence, and phase 1 refuses any node that is not an active,
    /// unfenced node whose only role is the VM host role.
    SetNodeDraining {
        node: NodeActor,
        draining: bool,
    },
    WithdrawUnadmittedVm {
        work: crate::PermanentWork,
    },
    Unassign {
        node: NodeActor,
        expected_revision: Version,
        workload_id: Uuid,
    },
    EditInstallation {
        name: String,
    },
    /// Register the first installation recovery public key (D124).
    RegisterRecoveryKey {
        public_key: [u8; 32],
    },
    /// Replace the recovery public key. `signature` is the current key's
    /// Ed25519 signature over `rotation_message`.
    RotateRecoveryKey {
        public_key: [u8; 32],
        nonce: Uuid,
        #[serde(with = "crate::recovery_key::signature_bytes")]
        signature: [u8; 64],
    },
    EditNode {
        node_id: Uuid,
        incarnation: u64,
        name: String,
    },
    CreateOrganisation {
        organisation_id: Uuid,
        name: String,
        first_owner_id: Uuid,
        setup: Option<SetupGrant>,
    },
    EditOrganisation {
        organisation_id: Uuid,
        state: OrganisationState,
    },
    CreateOrganisationMember {
        organisation_id: Uuid,
        member_id: Uuid,
        role: OrganisationRole,
        setup: SetupGrant,
    },
    EditOrganisationMember {
        organisation_id: Uuid,
        member_id: Uuid,
        role: OrganisationRole,
    },
    IssueSetup {
        organisation_id: Uuid,
        member_id: Uuid,
        setup: SetupGrant,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    IssueFirstOwnerSetup {
        organisation_id: Uuid,
        setup: SetupGrant,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Invites an operator with a one-time setup credential.
    InviteOperator {
        operator_id: Uuid,
        setup: SetupGrant,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Takes the operator role away, or cancels an open invitation.
    RemoveOperator {
        operator_id: Uuid,
    },
    /// Replaces the caller's password. A control voter checked the current
    /// one against `checked_version` of the account.
    ChangePassword {
        checked_version: Version,
        password: PasswordHash,
    },
    CreateProject {
        project: ProjectScope,
        name: String,
        first_owner_id: Uuid,
    },
    EditProject {
        project: ProjectScope,
        name: String,
    },
    CreateProjectMember {
        project: ProjectScope,
        member_id: Uuid,
        organisation_member_id: Uuid,
        role: ProjectRole,
    },
    EditProjectMember {
        project: ProjectScope,
        member_id: Uuid,
        role: ProjectRole,
    },
    CreateProjectKey {
        project: ProjectScope,
        key_id: Uuid,
        name: String,
        actions: Vec<KeyAction>,
        verifier: Verifier,
    },
    Delete {
        object: Object,
    },
    EditMe {
        display_name: String,
    },
    RedeemSetup {
        account_id: Uuid,
        display_name: String,
        password: PasswordHash,
    },
    AcceptSetup {
        verifier: Verifier,
    },
    SignIn {
        account_id: Uuid,
        checked_version: Version,
        session_id: Uuid,
        verifier: Verifier,
        expires_at: Timestamp,
    },
    SignOut,
    BindClientDevice {
        proof: crate::ClientDeviceProof,
        name: String,
        platform: String,
        new_registration: bool,
    },
    UseClientDevice {
        proof: crate::ClientDeviceProof,
    },
    RemoveClientDevice {
        account_id: Option<Uuid>,
        device_id: Uuid,
    },
    RecordClientHistory {
        rows: Vec<crate::ClientHistoryRow>,
    },
    SetEphemeralCeiling {
        organisation_id: Uuid,
        policy: EphemeralPolicy,
    },
    SetEphemeralPolicy {
        scope: EphemeralScope,
        policy: EphemeralPolicy,
    },
    /// Moves blocks on a project's canvas; the others stay where they are.
    PlaceCanvasBlocks {
        project: ProjectScope,
        places: Vec<CanvasPlace>,
    },
    SubmitEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        spec: EphemeralSpec,
    },
    CancelEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
    },
    /// Admits the head of the queue as planned from committed state alone.
    AdmitEphemeral {
        expected: EphemeralAdmission,
        lease_id: Uuid,
    },
    /// Admits the request the scheduler planned from the nodes' current
    /// offers. Offers are not committed, so this checks that the plan still
    /// holds instead of planning again.
    AdmitOfferedEphemeral {
        expected: EphemeralAdmission,
        lease_id: Uuid,
    },
    ReadyEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        lease_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        startup_millis: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        admitted_at: Option<Timestamp>,
    },
    RenewEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        deadline: Timestamp,
    },
    ReleaseEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
    },
    /// Stops the environment and keeps its disk on its node.
    PauseEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
    },
    /// Starts a paused environment again, once its node has room.
    ResumeEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
    },
    /// Its node stopped the environment, and only its disk is left there.
    PausedEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        lease_id: Uuid,
        /// The node does not find that disk now.
        files_missing: bool,
    },
    /// Gives a resuming environment its room back on the node of its disk.
    AdmitResumedEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        /// The other work its node can admit during a priority resumption.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        offers: Vec<EphemeralOffer>,
    },
    /// Claims the lease key of `scope`. Like the other client lifecycle
    /// commands it names the request generation it acts on.
    IssueLeaseKey {
        scope: LeaseScope,
        generation: u64,
        previous: Option<Fingerprint>,
        verifier: Verifier,
    },
    ExpireEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
    },
    /// Makes room for the first eligible waiting request on the offered nodes.
    SchedulePriorityPreemption {
        offers: Vec<EphemeralOffer>,
    },
    SchedulePermanentPreemption {
        object: Object,
        replica: u16,
        generation: Version,
        time: crate::PlacementTime,
        observed_at: Timestamp,
    },
    NoticeEphemeralPreemption {
        trigger: EphemeralPreemption,
    },
    /// Withdraws the failover hold `hold_id` on `node`. A hold that has
    /// already gone leaves the node alone, even if a later hold for the same
    /// workload stands there.
    CancelEphemeralPreemption {
        node: NodeActor,
        workload_id: Uuid,
        hold_id: Uuid,
    },
    /// Ends the lease under the notice that hold `hold_id` issued, and only
    /// while that notice is still the current one.
    FinishEphemeralPreemption {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        lease_id: Uuid,
        hold_id: Uuid,
    },
    FailEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        lease_id: Uuid,
    },
    DestroyEphemeral {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
        lease_id: Uuid,
    },
    AdmitProtectedExecution {
        admission: crate::LeaseAdmission,
    },
    ObserveProtectedHostSilence {
        node: NodeActor,
        execution: Uuid,
        expected: crate::ProtectedHostLiveness,
    },
    DeclareProtectedHostLost {
        node: NodeActor,
        execution: Uuid,
        expected: crate::ProtectedHostLiveness,
        profile_version: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        close_authority: bool,
    },
    SetLossTimingProfile {
        profile: Box<crate::LossTimingProfile>,
    },
    RenewProtectedExecution {
        renewal: crate::LeaseRenewal,
        committing_term: u64,
    },
    RetireProtectedExecution {
        execution_generation: Uuid,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub id: Uuid,
    pub fingerprint: Fingerprint,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandV2 {
    pub actor: Actor,
    pub at: Timestamp,
    pub operation: Option<Operation>,
    pub if_match: Option<Version>,
    pub mutation: Mutation,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "version", content = "command")]
pub enum Command {
    #[serde(rename = "2")]
    V2(CommandV2),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Applied {
    StackRelease(Box<crate::StackRelease>),
    StackReleaseRefused {
        reason: ErrorCode,
        detail: String,
    },
    IngressProjection(Box<crate::IngressProjection>),
    IngressStatus(crate::IngressStatus),
    HostnameStatus(Box<crate::HostnameStatus>),
    AbandonedTunnel(Box<crate::tunnel::AbandonedTunnel>),
    Resource(Resource),
    Session(Session),
    /// The hold a preemption command took or found for its trigger, or none
    /// when the trigger fits without one or no node can be freed for it.
    EphemeralHold(Option<crate::EphemeralHoldGrant>),
    PermanentPermit(crate::ReportPermit),
    StatelessReplacement(crate::StatelessReplacement),
    VolumeDispatch(crate::VolumeDispatch),
    PermanentReceipt {
        version: Version,
    },
    PermanentVersionConflict {
        version: Version,
    },
    /// A terminal command's fixed-size outcome: the version of the resource
    /// its write produced, or the current version when the fact was already
    /// recorded.
    Recorded {
        version: Version,
    },
    Timed {
        outcome: Box<Applied>,
        expires_at: Timestamp,
    },
    /// The node is fenced. These reservations still need exact release evidence.
    ProtectedReservationsHeld {
        held: u32,
    },
    EphemeralPolicyChanged {
        waiting: u32,
        held: u32,
    },
    Empty,
    Rejected(#[serde(with = "applied_error")] ErrorCode),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "version", content = "outcome")]
pub enum Outcome {
    #[serde(rename = "1")]
    V1(Applied),
}

// Admission errors raised before append are API responses, not Raft outcomes.
mod applied_error {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::ErrorCode;

    pub(super) fn serialize<S: Serializer>(
        code: &ErrorCode,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        if *code == ErrorCode::LossRetentionFull {
            return Err(serde::ser::Error::custom(
                "loss retention refusal is not an applied outcome",
            ));
        }
        code.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ErrorCode, D::Error> {
        let code = ErrorCode::deserialize(deserializer)?;
        if code == ErrorCode::LossRetentionFull {
            return Err(serde::de::Error::custom(
                "loss retention refusal is not an applied outcome",
            ));
        }
        Ok(code)
    }
}
