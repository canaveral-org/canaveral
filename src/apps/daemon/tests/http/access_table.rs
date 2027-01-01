//! Who gets which answer from every operation of the contract.
//!
//! `tenant_matrix` sends each operation as every caller and compares the
//! answers with this table. The table is written out by hand and not taken from
//! the contract's `x-authorization`, so that a slip there does not go
//! unnoticed. A new operation needs a row before the tests pass.

use super::*;

/// The callers: the heading in the table and the fixture's name.
const CALLERS: &[(&str, &str)] = &[
    // Without a credential, signed out, and with a deleted project key.
    ("none", "unauthenticated"),
    ("out", "revoked_session"),
    ("xkey", "removed_key"),
    // The owner and a project key of another organisation.
    ("fown", "foreign_organisation_owner"),
    ("fkey", "foreign_project_key"),
    // Removed from the organisation, and from the project only. Both had the
    // project's highest role and still use the session of that time.
    ("gone", "removed_member"),
    ("left", "left_project"),
    // The people of the project and its organisation, and the operator.
    ("memb", "member"),
    ("admin", "project_admin"),
    ("owner", "organisation_owner"),
    ("oper", "operator"),
    // A project key without an action, and one for each action.
    ("k0", "key_lacking_action"),
    ("kread", "read_key"),
    ("kuse", "ephemeral_key"),
    ("kbld", "permanent_key"),
    ("kref", "secret_reference_key"),
    ("ksec", "secret_key"),
    ("kcon", "client_key"),
];

/// `ok` is an accepted request. 401 asks for a credential, 403 refuses what
/// the caller may see, and 404 does not tell whether it exists. An operation
/// with more than one rule has a row for each action. `deleteProject` is about an
/// empty project, which the people and keys of the other project cannot see.
const ANSWERS: &str = "
operation                         none  out   xkey  fown  fkey  gone  left  memb  admin owner oper  k0    kread kuse  kbld  kref  ksec  kcon
addSystemImage                    401   401   401   404   404   404   404   403   ok    403   404   404   403   404   ok    404   404   404
addModel                          401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
bindClientDevice                  401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
bindDatabase                      401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
cancelEphemeral                   401   401   401   404   404   404   404   ok    ok    403   404   404   403   ok    404   404   404   404
cancelVolumeMove                  401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
changeNodeSetting                 404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
changePassword                    401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
changeProjectSetting              401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
changeSetting                     404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
claimHostname                     401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
publishTunneledHostname           401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
clearAppReport                    401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
clearVolumeHold                   401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
connectService                    401   401   401   404   404   404   404   ok    ok    404   404   404   404   404   404   404   404   ok
createDatabase                    401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
createJoinToken                   404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
createOrganisation                401   401   401   403   403   403   403   403   403   403   ok    403   403   403   403   403   403   403
createOrganisationMember          401   401   401   404   404   404   403   403   403   ok    403   404   404   404   404   404   404   404
createProject                     401   401   401   404   404   404   403   403   403   ok    403   404   404   404   404   404   404   404
createProjectKey                  401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
createProjectMember               401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
createRoute                       401   401   401   404   404   404   404   403   ok    403   404   404   403   404   ok    404   404   404
createSecret                      401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   ok    404
createService                     401   401   401   404   404   404   404   403   ok    403   404   404   403   404   ok    404   404   404
createVm                          401   401   401   404   404   404   404   403   ok    403   404   404   403   404   ok    404   404   404
createVolume                      401   401   401   404   404   404   404   403   ok    403   404   404   403   404   ok    404   404   404
createVolumeSnapshot              401   401   401   404   404   404   404   403   ok    403   404   404   403   404   ok    404   404   404
deleteDatabase                    401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
deleteOrganisationMember          401   401   401   404   404   404   404   404   404   ok    404   404   404   404   404   404   404   404
deleteProject                     401   401   401   404   404   404   404   404   404   ok    404   404   404   404   404   404   404   404
deleteProjectKey                  401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
deleteProjectMember               401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
deleteRoute                       401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
deleteSecret                      401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   ok    404
deleteService                     401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
deleteVm                          401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
deleteVolume                      401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
deleteVolumeSnapshot              401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
discardVolumeCopy                 401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
editInstallation                  401   401   401   403   403   403   403   403   403   403   ok    403   403   403   403   403   403   403
editMe                            401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
editNode                          401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
editOrganisation                  401   401   401   404   404   404   403   403   403   403   ok    404   404   404   404   404   404   404
editOrganisationMember            401   401   401   404   404   404   404   404   404   ok    404   404   404   404   404   404   404   404
editProject                       401   401   401   404   404   404   404   403   403   ok    404   404   403   404   404   404   404   404
editProjectMember                 401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
editRoute                         401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
editService                       401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
editVm                            401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
editVolume                        401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
explainEphemeral                  401   401   401   404   404   404   404   ok    ok    404   404   404   404   ok    404   404   404   404
explainPlacement                  401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getCapabilities                   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404
getControlSet                     404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listClientDevices                 401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
listOwnClientHistory              401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
listProjectClientHistory          401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
getDatabase                       401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
getEphemeral                      401   401   401   404   404   404   404   ok    ok    404   404   404   404   ok    404   404   404   404
getEphemeralQueue                 401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getHostname                       401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getTunneledHostname               401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getHostnameLimits                 401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getIngressAddresses               401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getIngressDelegation              401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getIngressLimits                  401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getTunnel                         401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getIngressPermission              401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
getIngressPublication             401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getInstallation                   401   401   401   403   403   403   403   403   403   403   ok    403   403   403   403   403   403   403
getInstallationDiagnostics        404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getJoinMaterial                   404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getMe                             401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
getModel                          401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getNode                           401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getNodeDefaults                   404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getNodeHardware                   404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getNodeMaintenance                401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getNodeMetrics                    404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getNodeNetwork                    404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getNodeSystem                     404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getNodeUsage                      404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getOpenApi                        401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
getOperator                       401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getOrganisation                   401   401   401   404   404   404   ok    ok    ok    ok    ok    404   404   404   404   404   404   404
getOrganisationEphemeralCeiling   401   401   401   404   404   404   403   403   403   403   ok    404   404   404   404   404   404   404
getOrganisationEphemeralPolicy    401   401   401   404   404   404   403   403   403   ok    403   404   404   404   404   404   404   404
getOrganisationMember             401   401   401   404   404   404   404   404   404   ok    404   404   404   404   404   404   404   404
getPriorityLevels                 401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getProject                        401   401   401   404   404   404   404   ok    ok    ok    404   404   ok    404   404   404   404   404
getProjectCanvas                  401   401   401   404   404   404   404   403   ok    403   404   404   ok    404   404   404   404   404
getProjectEphemeralPolicy         401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
getProjectKey                     401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
getProjectMember                  401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
getProjectPriority                401   401   401   404   404   404   404   403   ok    403   404   404   ok    404   404   404   404   404
getProjectWorkQueue               401   401   401   404   404   404   404   403   ok    403   404   404   ok    404   404   404   404   404
getRecoveryKey                    401   401   401   403   403   403   403   403   403   403   ok    403   403   403   403   403   403   403
getRoute                          401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getSecret                         401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   ok    404
getSecretsKey                     401   401   401   403   403   403   403   403   403   403   ok    403   403   403   403   403   403   403
replaceSecretsKey                 401   401   401   403   403   403   403   403   403   403   ok    403   403   403   403   403   403   403
getVolumeSnapshot                 401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
listNodeServices                  404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listServiceVersions               401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
listStackReleases                 401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
installStackRelease               401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
previewVolumeMove                 401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
listVolumeSnapshots               401   401   401   404   404   404   404   403   ok    403   404   404   ok    404   404   404   404   404
previewVolumeSnapshot             401   401   401   404   404   404   404   403   ok    403   404   404   403   404   ok    404   404   404
readNodeLog                       404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
removeVolumeMoveCopy              401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
restartNodeService                404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
rollBackService                   401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
shutDownNode                      404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setNodeNetwork                    404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
keepNodeNetwork                   404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getService/read_permanent         401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getService/read_service_output    401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getServiceLogs                    401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getServiceMetrics                 401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getSetupAudit                     401   401   401   404   404   404   404   404   404   ok    404   404   404   404   404   404   404   404
getSharedWebListeners             401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getVm                             401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getVolume                         401   401   401   404   404   404   404   404   ok    404   404   404   ok    404   404   404   404   404
getVolumeRecovery                 401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
getWorkQueue                      401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
goBackNodeSystem                  404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
hideApp                           401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
inviteOperator                    401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
invokeCapability                  404   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404
issueFirstOwnerSetup              401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
issueLeaseKey                     401   401   401   404   404   404   404   404   ok    403   404   404   403   404   404   404   404   404
issueSetupCredential              401   401   401   404   404   404   404   404   404   ok    404   404   404   404   404   404   404   404
listDatabases                     401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
listEphemeral                     401   401   401   404   404   404   404   ok    ok    403   404   404   403   ok    404   404   404   404
listEphemeralChoices              401   401   401   404   404   404   404   ok    ok    403   404   404   403   ok    404   404   404   404
listGrantCandidates               404   404   404   404   404   404   404   404   ok    ok    404   404   404   404   404   404   404   404
listJoinTokens                    404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listModels                        401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listNodeMetrics                   404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listNodes                         401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listNodeSettings                  404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listOperators                     401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listOrganisationMembers           401   401   401   404   404   404   403   403   403   ok    403   404   404   404   404   404   404   404
listOrganisations                 401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
listProjectKeys                   401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
listProjectMembers                401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
listProjectRoleChanges            401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
listProjectSettingChanges         401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
listProjectSettings               401   401   401   404   404   404   404   ok    ok    ok    404   404   ok    404   404   404   404   404
listPlugins                       401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
listProjects                      401   401   401   404   404   404   ok    ok    ok    ok    403   404   404   404   404   404   404   404
listRoutes                        401   401   401   404   404   404   404   403   ok    403   404   404   ok    404   404   404   404   404
listSecrets                       401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   ok    404
listServices                      401   401   401   404   404   404   404   403   ok    403   404   404   ok    404   404   404   404   404
listSettingChanges                404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listSettings                      404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
listSetupAudit                    401   401   401   404   404   404   403   403   403   ok    403   404   404   404   404   404   404   404
listSystemImages                  401   401   401   404   404   404   404   403   ok    403   404   404   ok    404   404   404   404   404
listVms                           401   401   401   404   404   404   404   403   ok    403   404   404   ok    404   404   404   404   404
listVolumes                       401   401   401   404   404   404   404   403   ok    403   404   404   ok    404   404   404   404   404
lookUpModel                       404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
lookupImage                       401   401   401   404   404   404   404   403   ok    403   404   404   403   404   ok    404   404   404
manageControlMembership           404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
manageRoute                       401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
manageService                     401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
manageVolume                      401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
manageVm                          401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
listShownApps                     401   401   401   404   404   404   404   ok    ok    403   404   404   403   404   404   404   404   404
openVmScreen                      401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
openVmSsh                         401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
pauseEphemeral                    401   401   401   404   404   404   404   ok    ok    403   404   404   403   ok    404   404   404   404
placeCanvasBlocks                 401   401   401   404   404   404   404   403   ok    403   404   404   403   404   ok    404   404   404
publishIngress                    401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
redeemSetup                       401   401   401   ok    401   ok    ok    ok    ok    ok    ok    401   401   401   401   401   401   401
registerRecoveryKey               401   401   401   403   403   403   403   403   403   403   ok    403   403   403   403   403   403   403
releaseEphemeral                  401   401   401   404   404   404   404   ok    ok    403   404   404   403   ok    404   404   404   404
removeModel                       401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
removeNode                        404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
removeOperator                    401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
removeSystemImage                 401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
removeVolumeSnapshotSchedule      401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
renewEphemeral                    401   401   401   404   404   404   404   ok    ok    403   404   404   403   ok    404   404   404   404
replaceSecret                     401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   ok    404
restartNode                       404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
restartService                    401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
reportApp                         401   401   401   404   404   404   404   ok    ok    403   404   404   403   404   404   404   404   404
resumeEphemeral                   401   401   401   404   404   404   404   ok    ok    403   404   404   403   ok    404   404   404   404
revokeJoinToken                   404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
rotateNodeIdentity                404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
rotateRecoveryKey                 401   401   401   403   403   403   403   403   403   403   ok    403   403   403   403   403   403   403
setAppFavourite                   401   401   401   404   404   404   404   ok    ok    403   404   404   403   404   404   404   404   404
setDatabaseRunning                401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
setHostnameLimits                 401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setIngressAddresses               401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setIngressDelegation              401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setIngressLimits                  401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setTunnelDelegation               401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
removeTunnelProvider              401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
configureTunnel                   401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setIngressPermission              401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
setModelNodes                     401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setNodeDefaults                   404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setNodePlacement                  404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setNodeRuntimes                   404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setNodeUpdateSettings             404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setOrganisationEphemeralCeiling   401   401   401   404   404   404   403   403   403   403   ok    404   404   404   404   404   404   404
setOrganisationEphemeralPolicy    401   401   401   404   404   404   403   403   403   ok    403   404   404   404   404   404   404   404
setPriorityLevels                 401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setProjectEphemeralPolicy         401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
setProjectPriorityMaximum         401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
moveHostnameAddress               401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setSharedWebListeners             401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
setWorkPriority                   401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
showApp                           401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
signIn                            ok    401   401   401   401   401   401   401   401   401   401   401   401   401   401   401   401   401
setVolumeSnapshotSchedule         401   401   401   404   404   404   404   404   ok    404   404   404   404   404   404   404   404   404
removeClientDevice                401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
removeAccountClientDevice         401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
signOut                           401   401   401   ok    403   ok    ok    ok    ok    ok    ok    403   403   403   403   403   403   403
startVolumeMove                   401   401   401   404   404   404   404   404   ok    404   404   404   404   404   ok    404   404   404
streamCapabilities                404   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404   404
submitEphemeral                   401   401   401   404   404   404   404   ok    ok    403   404   404   403   ok    404   404   404   404
updateNodeSystem                  404   404   404   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
verifyHostname                    401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
watchResources/watch_installation 401   401   401   404   404   404   404   404   404   404   ok    404   404   404   404   404   404   404
watchResources/watch_organisation 401   401   401   404   404   404   ok    ok    ok    ok    404   404   404   404   404   404   404   404
watchResources/watch_project      401   401   401   404   404   404   404   ok    ok    404   404   404   ok    404   404   404   404   404
withdrawHostname                  401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
withdrawTunneledHostname          401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
withdrawIngress                   401   401   401   404   404   404   404   403   ok    403   404   404   403   404   404   404   404   404
";

/// Operations that need a lease or a recovery key and are sent by
/// `lease_and_recovery_key_answers`.
pub(super) const SEPARATE: &[&str] = &[
    "registerRecoveryKey",
    "getRecoveryKey",
    "rotateRecoveryKey",
    "issueLeaseKey",
    "getCapabilities",
    "invokeCapability",
    "streamCapabilities",
];

/// The row name of one rule of an operation.
fn row_name(operation: &Value, policy: &Value) -> String {
    let name = operation["operationId"].as_str().unwrap();
    if operation["x-authorization"].as_array().unwrap().len() == 1 {
        name.to_owned()
    } else {
        format!("{name}/{}", policy["action"].as_str().unwrap())
    }
}

/// The expected answers by row and fixture name, and what differed.
pub(super) struct Answers {
    expected: BTreeMap<&'static str, HashMap<&'static str, &'static str>>,
    differences: Vec<String>,
}

impl Answers {
    pub(super) fn new() -> Self {
        let mut lines = ANSWERS.trim().lines().map(str::split_whitespace);
        let headings: Vec<_> = lines.next().unwrap().skip(1).collect();
        assert_eq!(
            headings,
            CALLERS
                .iter()
                .map(|(heading, _)| *heading)
                .collect::<Vec<_>>()
        );
        let mut expected = BTreeMap::new();
        for mut line in lines {
            let name = line.next().unwrap();
            let answers: Vec<_> = line.collect();
            assert_eq!(answers.len(), CALLERS.len(), "{name}");
            assert!(
                answers
                    .iter()
                    .all(|answer| ["ok", "401", "403", "404"].contains(answer)),
                "{name}"
            );
            let row = CALLERS
                .iter()
                .map(|(_, actor)| *actor)
                .zip(answers)
                .collect();
            assert!(expected.insert(name, row).is_none(), "{name} has two rows");
        }
        Self {
            expected,
            differences: Vec::new(),
        }
    }

    /// Whether the table accepts `actor`, for a caller that only the table
    /// knows. `None` for the callers that the contract names.
    pub(super) fn accepts(&self, operation: &Value, policy: &Value, actor: &str) -> Option<bool> {
        added(actor).then(|| self.answer(operation, policy, actor) == Some("ok"))
    }

    fn answer(&self, operation: &Value, policy: &Value, actor: &str) -> Option<&'static str> {
        let name = row_name(operation, policy);
        let row = self
            .expected
            .get(name.as_str())
            .unwrap_or_else(|| panic!("{name} needs a row in http/access_table.rs"));
        row.get(actor).copied()
    }

    pub(super) fn check(&mut self, operation: &Value, policy: &Value, actor: &str, status: u16) {
        let Some(expected) = self.answer(operation, policy, actor) else {
            return;
        };
        let answered = match status {
            200..=299 => "ok".to_owned(),
            status => status.to_string(),
        };
        if answered != expected {
            let name = row_name(operation, policy);
            self.differences
                .push(format!("{name}: {actor} got {answered}, not {expected}"));
        }
    }

    pub(super) fn finish(self) {
        assert!(self.differences.is_empty(), "{:#?}", self.differences);
    }
}

/// The callers of the table that the contract's `x-authorization` does not
/// name.
pub(super) fn added(actor: &str) -> bool {
    matches!(
        actor,
        "removed_key" | "removed_member" | "left_project" | "read_key" | "ephemeral_key"
    )
}

/// Adds the table's own callers to the fixture.
pub(super) async fn add_callers(f: &mut Fixture) {
    let organisation_owner = session_actor(f.auth("organisation_owner"));
    let project_admin = session_actor(f.auth("project_admin"));
    let organisation_members = Collection::OrganisationMembers {
        organisation_id: f.org,
    };
    for (n, name) in [(1400, "removed_member"), (1401, "left_project")] {
        let setup = seat(&f.s, organisation_owner, f.org, n, time() + 1800, time()).await;
        f.auth.insert(name, person(&f.s, &setup).await.auth);
        project_member(&f.s, project_admin, f.project, n, ProjectRole::Admin).await;
    }
    let project_members = Collection::ProjectMembers { project: f.project };
    delete(f, project_admin, project_members, 1450).await;
    delete(f, project_admin, project_members, 1451).await;
    delete(f, organisation_owner, organisation_members, 1400).await;

    let every = [
        KeyAction::ProjectRead,
        KeyAction::EphemeralUse,
        KeyAction::PermanentWrite,
        KeyAction::ClientConnect,
        KeyAction::SecretUse,
        KeyAction::SecretWrite,
    ];
    for (n, name, actions) in [
        (1470, "read_key", &every[..1]),
        (1471, "ephemeral_key", &every[1..2]),
        (1472, "permanent_key", &every[2..3]),
        (1474, "client_key", &every[3..4]),
        (1475, "secret_reference_key", &every[4..5]),
        (1476, "secret_key", &every[5..]),
        (1473, "removed_key", &every[..]),
    ] {
        // Some operations bring their own key for this.
        if !f.auth.contains_key(name) {
            let token = key(&f.s, project_admin, f.project, n, actions.to_vec()).await;
            f.auth.insert(name, Auth::key(&token));
        }
    }
    let keys = Collection::ProjectKeys { project: f.project };
    delete(f, project_admin, keys, 1473).await;
    assert!(CALLERS.iter().all(|(_, actor)| f.auth.contains_key(actor)));
}

async fn delete(f: &Fixture, actor: Actor, collection: Collection, n: u128) {
    let object = Object {
        collection,
        id: id(n),
    };
    let current = f.s.read(Query {
        actor,
        at: time(),
        kind: QueryKind::Get(Subject::Object(object)),
    });
    let View::Resource(resource) = current.await.unwrap().unwrap().value else {
        panic!("{object:?} is missing")
    };
    let version = Some(resource.version());
    proposal(&f.s, actor, Mutation::Delete { object }, version, time()).await;
}

#[test]
fn every_operation_has_an_answer_for_every_caller() {
    let answers = Answers::new();
    let rows: BTreeSet<_> = answers
        .expected
        .keys()
        .map(|name| (*name).to_owned())
        .collect();
    let mut rules = BTreeSet::new();
    for (_, _, operation) in operations() {
        if !uncovered_operations().contains(operation["operationId"].as_str().unwrap()) {
            for policy in operation["x-authorization"].as_array().unwrap() {
                rules.insert(row_name(operation, policy));
            }
        }
    }
    assert_eq!(
        rows, rules,
        "http/access_table.rs needs one row for each rule"
    );
}

/// `deleteProject` in the table is about an empty project, in which the people
/// of this one have no role. Here they have, and still only the owner may.
#[tokio::test]
async fn only_the_owner_deletes_a_project_in_use() {
    let mut f = Fixture::build().await;
    add_callers(&mut f).await;
    let server = f.serve().await;
    let answers = Answers::new();
    let mut differences = Vec::new();
    for (_, actor) in CALLERS {
        // Editing a project is the owner's too, and is about this project.
        let expected = answers.expected["editProject"][actor];
        if expected == "ok" {
            continue;
        }
        let status = server
            .send(
                Method::DELETE,
                &f.project_path(),
                f.auth(actor),
                None,
                Some(1),
            )
            .await
            .status;
        if status.to_string() != expected {
            differences.push(format!("{actor} got {status}, not {expected}"));
        }
    }
    assert!(differences.is_empty(), "{differences:#?}");
    server
        .send(
            Method::GET,
            &f.project_path(),
            f.auth("organisation_owner"),
            None,
            None,
        )
        .await
        .assert_status(200);
    server.stop().await;
}

/// The table sends `redeemSetup` with a credential that nobody issued. Here it
/// is a valid one, and the caller's own credential has to be a person's.
#[tokio::test]
async fn only_people_accept_an_invitation() {
    let mut f = Fixture::build().await;
    add_callers(&mut f).await;
    let owner = session_actor(f.auth("organisation_owner"));
    let token = seat(&f.s, owner, f.org, 1480, time() + 1800, time()).await;
    let server = f.serve().await;
    let accept = |actor| {
        let body = Some(json!({"token": token}));
        server.send(Method::PUT, "/auth/setup", f.auth(actor), body, None)
    };
    let answers = Answers::new();
    let mut differences = Vec::new();
    for (_, actor) in CALLERS {
        if answers.expected["redeemSetup"][actor] == "ok" {
            continue;
        }
        let status = accept(*actor).await.status;
        if !matches!(status, 401 | 403) {
            differences.push(format!("{actor} got {status}"));
        }
    }
    assert!(differences.is_empty(), "{differences:#?}");
    // The invitation was valid all the time.
    let accepted = accept("foreign_organisation_owner").await.status;
    assert!(accepted < 300, "{accepted}");
    server.stop().await;
}

/// The lease belongs to the project admin. Another person of the project gets
/// no key for it, and nothing but that key reaches the lease itself.
#[tokio::test]
async fn lease_and_recovery_key_answers() {
    let mut f = Fixture::build().await;
    seed_ephemeral_matrix(&f, "renewEphemeral").await;
    add_callers(&mut f).await;
    let request_id = ephemeral_request_id("project_admin");
    let request = f.s.read(Query {
        actor: session_actor(f.auth("project_admin")),
        at: time(),
        kind: QueryKind::Get(Subject::Object(Object {
            collection: Collection::Ephemeral { project: f.project },
            id: request_id,
        })),
    });
    let View::Resource(Resource::Ephemeral(request)) = request.await.unwrap().unwrap().value else {
        panic!("fixture request is missing")
    };
    let lease = format!(
        "{}/ephemeral-requests/{request_id}/leases/{}",
        f.project_path(),
        request.lease.unwrap().id
    );
    let server = capability_routes::keep_clock(f.serve().await, f.s.clone()).await;
    let installation = server
        .send(Method::GET, "/installation", f.auth("operator"), None, None)
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let register = recovery_key_routes::registration(21);
    let rotate = recovery_key_routes::next_rotation(21, installation, 22);
    let contract: HashMap<_, _> = operations()
        .map(|(method, template, operation)| {
            let name = operation["operationId"].as_str().unwrap().to_owned();
            (name, (method, template, operation))
        })
        .collect();
    let mut answers = Answers::new();
    for name in SEPARATE {
        let (method, template, operation) = &contract[*name];
        let method = Method::from_bytes(method.to_ascii_uppercase().as_bytes()).unwrap();
        let path = template.split_once("/leases/{leaseId}").map_or_else(
            || (*template).to_owned(),
            |(_, rest)| {
                format!(
                    "{lease}{}",
                    rest.replace("{capabilityOperation}", "files.list")
                )
            },
        );
        let (body, version) = match *name {
            "registerRecoveryKey" => (Some(register.clone()), None),
            "rotateRecoveryKey" => (Some(rotate.clone()), Some(1)),
            "issueLeaseKey" => (Some(json!({"generation": request.generation})), None),
            "invokeCapability" => (Some(json!({})), None),
            _ => (None, None),
        };
        let policy = &operation["x-authorization"][0];
        let mut actors: Vec<_> = CALLERS.iter().map(|(_, actor)| *actor).collect();
        // Refusals come before the accepted change.
        actors.sort_by_key(|actor| answers.answer(operation, policy, actor) == Some("ok"));
        // A server that just started issues no lease key before it has seen the
        // clock move. It tells that to someone signed in who gets no key.
        let deadline = Instant::now() + Duration::from_secs(20);
        while *name == "issueLeaseKey"
            && server
                .send(method.clone(), &path, f.auth("member"), body.clone(), None)
                .await
                .status
                == ErrorCode::EphemeralClockUnavailable.status()
        {
            assert!(Instant::now() < deadline, "the clock stands still");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for actor in actors {
            let reply = server
                .send(method.clone(), &path, f.auth(actor), body.clone(), version)
                .await;
            answers.check(operation, policy, actor, reply.status);
        }
    }
    server.stop().await;
    answers.finish();
}
