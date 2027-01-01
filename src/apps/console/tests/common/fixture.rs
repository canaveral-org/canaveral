//! A fake installation and profiles of its own, shared by the tests and by
//! `examples/snapshot`. The people and organisations are made up.

use std::{fs::Permissions, os::unix::fs::PermissionsExt as _};

use canaveral_console::api::Connection;
use canaveral_sdk::{
    ApiOrigin, CredentialKind, generate_credential,
    stored::{Profile, ProfileName, ProfileStore, SessionStore},
    testing::{FakeApi, FakeResponse, FakeStream},
};
use serde_json::{Map, Value, json};
use tempfile::TempDir;

/// The contract of an installation with these operations.
pub(crate) fn contract(operations: impl IntoIterator<Item = String>) -> Value {
    let paths: Map<_, _> = operations
        .into_iter()
        .map(|id| (format!("/{id}"), json!({ "get": { "operationId": id } })))
        .collect();
    json!({ "openapi": "3.1.0", "paths": paths })
}

/// Every operation of this Console but `without`.
pub(crate) fn known(without: &str) -> impl Iterator<Item = String> + '_ {
    canaveral_sdk::routes()
        .map(|route| route.operation_id.to_owned())
        .filter(move |operation| operation != without)
}

/// A fake installation and profiles in a folder of their own. `store` is the
/// session of the profile `default`.
pub(crate) struct Fixture {
    pub api: FakeApi,
    pub profiles: ProfileStore,
    pub store: SessionStore,
    folder: TempDir,
}

/// A folder that only its owner can change, as the profile store and the
/// daemon require. By default, others in the group can on Ubuntu.
pub(crate) fn private_folder() -> TempDir {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

impl Fixture {
    /// Nobody has signed in.
    pub(crate) fn signed_out() -> Self {
        let folder = private_folder();
        let profiles = ProfileStore::new(folder.path().join("profiles"));
        let api = FakeApi::new();
        api.reply_by("bindClientDevice", |_| FakeResponse::new(204, Value::Null));
        api.reply_by("watchResources", |_| {
            FakeResponse::problem(404, "not_found")
        });
        api.reply_by("listPlugins", |_| FakeResponse::new(200, plugins()));
        Self {
            api,
            store: profiles.session(&ProfileName::default_profile()),
            profiles,
            folder,
        }
    }

    /// The command line tool has signed in to this installation.
    pub(crate) fn signed_in() -> Self {
        let fixture = Self::signed_out();
        fixture.save_session_for(fixture.api.client().origin());
        fixture
    }

    pub(crate) fn save_session_for(&self, origin: &ApiOrigin) {
        let token = generate_credential(CredentialKind::Session).unwrap();
        self.store.save(origin, token.expose()).unwrap();
    }

    /// The fake installation and the profile `default`, which the Console
    /// follows. A profile that the person switches to reaches the fake
    /// installation too, whatever its address.
    pub(crate) fn connection(&self) -> Connection {
        let api = self.api.clone();
        Connection::profile(
            self.api.client(),
            self.profiles.clone(),
            ProfileName::default_profile(),
        )
        .with_clients(move |options| Ok(api.client_with(options)))
    }

    /// Saves a profile without a session.
    pub(crate) fn save_profile(&self, name: &str, origin: &str) -> ApiOrigin {
        let origin = ApiOrigin::new(origin.parse().unwrap()).unwrap();
        self.profiles
            .save(&Profile::new(
                ProfileName::new(name).unwrap(),
                origin.clone(),
            ))
            .unwrap();
        origin
    }

    /// Saves a session for the profile `name` and its address.
    pub(crate) fn sign_in_profile(&self, name: &str, origin: &ApiOrigin) {
        let token = generate_credential(CredentialKind::Session).unwrap();
        self.profiles
            .session(&ProfileName::new(name).unwrap())
            .save(origin, token.expose())
            .unwrap();
    }

    /// The fixture's own folder, for files of a test's own.
    pub(crate) fn folder(&self) -> &std::path::Path {
        self.folder.path()
    }

    /// The API knows Ada Example, a member of two organisations.
    pub(crate) fn answer_me(&self) {
        self.api.reply("getMe", FakeResponse::new(200, me()));
        self.answer_organisations();
    }

    /// The organisations, once.
    pub(crate) fn answer_organisations(&self) {
        self.api
            .reply("listOrganisations", FakeResponse::new(200, organisations()));
    }
}

/// The account ID of Ada Example.
pub(crate) const ADA: &str = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5";

impl Fixture {
    /// The API accepts the next sign-in, as Ada Example, and answers with a
    /// new session, which this returns.
    pub(crate) fn answer_sign_in(&self) -> String {
        let token = generate_credential(CredentialKind::Session).unwrap();
        let token = token.expose().to_owned();
        self.api.reply(
            "signIn",
            FakeResponse::new(
                201,
                json!({
                    "delivery": "bearer",
                    "token": token,
                    "session": {
                        "id": "5e000000-0000-4000-8000-000000000001", "accountId": ADA,
                        "createdAt": 1_765_756_800, "expiresAt": 1_765_843_200,
                    },
                }),
            ),
        );
        token
    }
}

pub(crate) fn me() -> Value {
    json!({
        "account": {
            "id": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5", "createdAt": 1_765_756_800,
            "version": 4, "displayName": "Ada Example", "operator": false,
        },
        "memberships": [
            { "id": "6a1b2c3d-0000-4000-8000-000000000001", "createdAt": 1_765_756_800,
              "version": 1, "organisationId": "7e000000-0000-4000-8000-000000000002",
              "accountId": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5",
              "displayName": "Ada Example", "role": "member" },
            { "id": "6a1b2c3d-0000-4000-8000-000000000003", "createdAt": 1_765_756_800,
              "version": 1, "organisationId": "7e000000-0000-4000-8000-000000000001",
              "accountId": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5",
              "displayName": "Ada Example", "role": "owner" },
        ],
    })
}

pub(crate) fn organisations() -> Value {
    json!({
        "items": [
            { "id": "7e000000-0000-4000-8000-000000000001", "name": "Example Lab",
              "state": "active", "createdAt": 1, "version": 1, "ownerSetup": "complete",
              "memberCount": 3, "projectCount": 2 },
            { "id": "7e000000-0000-4000-8000-000000000002", "name": "Example Works",
              "state": "active", "createdAt": 1, "version": 1, "ownerSetup": "complete",
              "memberCount": 9, "projectCount": 4 },
        ],
        "nextCursor": null,
        "watchCursor": "c1",
    })
}

/// The ID of Example Lab, the first organisation of [`organisations`].
pub(crate) const LAB: &str = "7e000000-0000-4000-8000-000000000001";

impl Fixture {
    /// The API knows Ada Example as an operator, and answers each read of the
    /// Installation screen once.
    pub(crate) fn answer_operator(&self) {
        self.api.reply("getMe", FakeResponse::new(200, operator()));
        self.api
            .reply("listOrganisations", FakeResponse::new(200, organisations()));
        self.answer_installation();
    }

    /// The installation and its diagnostics, once each.
    pub(crate) fn answer_installation(&self) {
        self.api
            .reply("getInstallation", FakeResponse::new(200, installation()));
        self.api.reply(
            "getInstallationDiagnostics",
            FakeResponse::new(200, diagnostics()),
        );
    }
}

/// Ada Example, as an operator of the installation.
pub(crate) fn operator() -> Value {
    let mut me = me();
    me["account"]["operator"] = json!(true);
    me
}

pub(crate) fn installation() -> Value {
    json!({
        "id": "1a000000-0000-4000-8000-000000000001", "name": "Example Installation",
        "createdAt": 1_765_756_800, "version": 3,
    })
}

pub(crate) fn diagnostics() -> Value {
    json!({
        "daemonVersion": "0.10.0", "nodeId": "4d000000-0000-4000-8000-000000000001",
        "roles": ["control", "host"], "uptimeSeconds": 93_784,
        "store": { "lastApplied": 412, "schemaVersion": 3, "sizeBytes": 2_097_152 },
    })
}

/// Example Lab, as `getOrganisation` answers.
pub(crate) fn organisation() -> Value {
    json!({
        "id": LAB, "name": "Example Lab", "state": "active", "createdAt": 1_765_756_800,
        "ownerSetup": "complete", "memberCount": 3, "projectCount": 2,
    })
}

/// A setup credential, made up for this run.
pub(crate) fn setup_credential() -> String {
    generate_credential(CredentialKind::Setup)
        .unwrap()
        .expose()
        .to_owned()
}

/// The ID of Node One, the control node of [`nodes`].
pub(crate) const NODE_ONE: &str = "4d000000-0000-4000-8000-000000000001";
/// The ID of Node Two, a host that joined later.
pub(crate) const NODE_TWO: &str = "4d000000-0000-4000-8000-000000000002";

fn amounts(cpu: u64, memory: u64, disk: u64) -> Value {
    json!({ "cpuMillicores": cpu, "memoryBytes": memory, "diskBytes": disk, "gpuMemoryBytes": 0 })
}

/// Budgets, made up: four CPUs and 8 GB permanent, two CPUs and 4 GB
/// ephemeral.
pub(crate) fn budgets() -> Value {
    json!({
        "permanent": amounts(4000, 8 << 30, 100 << 30),
        "ephemeral": amounts(2000, 4 << 30, 50 << 30),
        "headroom": amounts(500, 1 << 30, 10 << 30),
    })
}

/// A node as `getNode` answers, made up.
pub(crate) fn node(id: &str, name: &str, control: bool) -> Value {
    json!({
        "id": id, "name": name, "createdAt": 1_765_756_800, "version": 5,
        "inventory": {
            "architecture": "aarch64", "platform": "linux", "logicalCpus": 8,
            "memoryBytes": 17_179_869_184_u64, "reportedAt": 1_765_756_800,
            "osName": "Debian", "osVersion": "12",
            "disk": { "availableBytes": 107_374_182_400_u64, "totalBytes": 214_748_364_800_u64 },
            "health": { "healthy": true, "reportedAt": 1_765_756_800 },
        },
        "cluster": {
            "budgets": budgets(), "controlCa": null,
            "identity": {
                "certificateFingerprint": null, "endpoints": ["192.0.2.10:7000"],
                "meshPublicKey": "mesh-key-one", "revision": 2,
            },
            "incarnation": 1, "joinedAt": 1_765_756_800, "ledgerRevision": 12,
            "overCommitted": false, "placement": { "draining": false, "fenced": false },
            "reservationLimit": 1024,
            "roles": { "control": control, "host": ["vm", "container"] },
            "state": "active", "tenancy": { "kind": "shared" }, "updatedAt": 1_765_756_800,
        },
    })
}

pub(crate) fn nodes() -> Value {
    json!({
        "items": [node(NODE_ONE, "Node One", true), node(NODE_TWO, "Node Two", false)],
        "nextCursor": null,
        "watchCursor": "n1",
    })
}

/// What the budgets of Node One hold, made up.
pub(crate) fn node_usage() -> Value {
    json!({
        "permanent": {
            "configured": amounts(4000, 8 << 30, 100 << 30),
            "reserved": amounts(1500, 2 << 30, 20 << 30),
            "free": amounts(2500, 6 << 30, 80 << 30),
        },
        "ephemeral": {
            "configured": amounts(2000, 4 << 30, 50 << 30),
            "reserved": amounts(0, 0, 0),
            "free": amounts(2000, 4 << 30, 50 << 30),
        },
        "headroom": amounts(500, 1 << 30, 10 << 30),
        "ledgerRevision": 12,
    })
}

pub(crate) fn node_defaults() -> Value {
    json!({ "roles": { "control": false, "host": ["container"] }, "budgets": budgets(), "version": 2 })
}

/// The join material, with a made-up address and authority.
pub(crate) fn join_material() -> Value {
    json!({
        "installationId": "1a000000-0000-4000-8000-000000000001",
        "endpoints": ["192.0.2.10:7443"],
        "authorities": [{ "fingerprint": "ab".repeat(32), "certificate": "Q0VSVElGSUNBVEU=" }],
    })
}

/// The ID of the available join token of [`join_tokens`].
pub(crate) const RACK_TOKEN: &str = "3b000000-0000-4000-8000-000000000001";

pub(crate) fn join_tokens() -> Value {
    json!({
        "items": [
            { "id": RACK_TOKEN, "name": "Rack two", "createdAt": 1_765_756_800,
              "expiresAt": 1_765_843_200, "roles": { "control": false, "host": ["vm"] },
              "state": "available", "usedBy": null, "version": 1 },
            { "id": "3b000000-0000-4000-8000-000000000002", "name": null,
              "createdAt": 1_765_756_800, "expiresAt": 1_765_843_200, "roles": null,
              "state": "used", "usedBy": NODE_TWO, "version": 2 },
        ],
        "nextCursor": null,
        "watchCursor": null,
    })
}

/// A control set of Node One alone, with Node Two awaiting confirmation.
pub(crate) fn control_set(pending: Value) -> Value {
    json!({
        "current": { "epoch": 3, "index": 412, "term": 2, "leader": NODE_ONE,
                     "voterSets": [[NODE_ONE]] },
        "awaitingConfirmation": [{
            "nodeId": NODE_TWO,
            "lastConfirmed": { "epoch": 2, "index": 40, "term": 1, "leader": NODE_ONE,
                               "voterSets": [[NODE_ONE]] },
        }],
        "pending": pending,
        "progress": [],
    })
}

/// The ID of Ada Example's membership of Example Lab, as an owner.
pub(crate) const ADA_IN_LAB: &str = "6a1b2c3d-0000-4000-8000-000000000003";
/// Grace Example, a member of Example Lab.
pub(crate) const GRACE: &str = "6a1b2c3d-0000-4000-8000-000000000004";
/// A member of Example Lab whose setup is pending.
pub(crate) const PENDING: &str = "6a1b2c3d-0000-4000-8000-000000000005";
/// The setup credential of Grace Example in the audit.
pub(crate) const GRACE_SETUP: &str = "5a000000-0000-4000-8000-000000000001";

/// The members of Example Lab, as `listOrganisationMembers` answers.
pub(crate) fn members() -> Value {
    json!({
        "items": [
            { "id": ADA_IN_LAB, "createdAt": 1_765_756_800, "version": 1,
              "organisationId": LAB, "accountId": ADA, "displayName": "Ada Example",
              "role": "owner" },
            { "id": GRACE, "createdAt": 1_765_756_800, "version": 2,
              "organisationId": LAB, "accountId": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f6",
              "displayName": "Grace Example", "role": "member" },
            { "id": PENDING, "createdAt": 1_765_800_000, "version": 1,
              "organisationId": LAB, "accountId": null, "displayName": null,
              "role": "member" },
        ],
        "nextCursor": null,
        "watchCursor": "m1",
    })
}

/// The setup audit of Example Lab, as `listSetupAudit` answers.
pub(crate) fn setup_audit() -> Value {
    json!({
        "items": [
            { "id": GRACE_SETUP, "createdAt": 1_765_756_800, "version": 2,
              "organisationId": LAB, "memberId": GRACE, "createdBy": ADA,
              "redeemedBy": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f6",
              "expiresAt": 1_765_843_200, "redeemedAt": 1_765_760_400 },
            { "id": "5a000000-0000-4000-8000-000000000002", "createdAt": 1_765_800_000,
              "version": 1, "organisationId": LAB, "memberId": PENDING, "createdBy": ADA,
              "redeemedBy": null, "expiresAt": 1_765_886_400, "redeemedAt": null },
        ],
        "nextCursor": null,
        "watchCursor": "s1",
    })
}

impl Fixture {
    /// The reads of the Nodes screen, once each, with no change waiting in
    /// the control set.
    pub(crate) fn answer_nodes(&self) {
        self.answer_nodes_with(Value::Null);
    }

    /// The reads of the Nodes screen, once each, with `pending` as the change
    /// waiting in the control set.
    pub(crate) fn answer_nodes_with(&self, pending: Value) {
        self.answer_machines();
        // No project of the two organisations can be seen.
        for _ in 0..2 {
            let none = json!({ "items": [], "nextCursor": null });
            self.api.reply("listProjects", FakeResponse::new(200, none));
        }
        self.answer_joining(pending);
    }

    /// Node One, Node Two and what is reserved on each, once.
    pub(crate) fn answer_machines(&self) {
        self.api.reply("listNodes", FakeResponse::new(200, nodes()));
        for _ in 0..2 {
            self.api
                .reply("getNodeUsage", FakeResponse::new(200, node_usage()));
        }
        self.answer_metrics(Vec::new());
    }

    /// What the machines use now, for the map.
    pub(crate) fn answer_metrics(&self, nodes: Vec<Value>) {
        self.api.reply(
            "listNodeMetrics",
            FakeResponse::new(200, json!({ "nodes": nodes })),
        );
    }

    /// What the Nodes screen reads for its parts below the map, once each.
    fn answer_joining(&self, pending: Value) {
        self.api
            .reply("getNodeDefaults", FakeResponse::new(200, node_defaults()));
        self.api
            .reply("listJoinTokens", FakeResponse::new(200, join_tokens()));
        self.api
            .reply("getJoinMaterial", FakeResponse::new(200, join_material()));
        self.api.reply(
            "getControlSet",
            FakeResponse::new(200, control_set(pending)),
        );
    }

    /// The reads of the Node screen of Node One, once each.
    pub(crate) fn answer_node(&self) {
        self.api.reply(
            "getNode",
            FakeResponse::new(200, node(NODE_ONE, "Node One", true)),
        );
        self.api
            .reply("getNodeUsage", FakeResponse::new(200, node_usage()));
        self.answer_settings("listNodeSettings", None);
        self.answer_system(None);
        self.answer_unmeasured();
    }

    /// What the operating system of Node One reports, once. Only Canaveral OS
    /// does.
    pub(crate) fn answer_system(&self, system: Option<Value>) {
        let mut report = json!({ "nodeId": NODE_ONE, "now": 1_798_412_345, "state": "none" });
        if let Some(system) = system {
            report["state"] = json!("current");
            report["system"] = system;
        }
        self.api
            .reply("getNodeSystem", FakeResponse::new(200, report));
    }

    /// The last hour of Node One, which does not measure what it uses.
    pub(crate) fn answer_unmeasured(&self) {
        let none = json!({
            "nodeId": NODE_ONE, "now": 1_798_412_345, "state": "none", "reason": "not_measured",
            "capacity": { "cpuMillicores": 8000, "memoryBytes": 16_u64 << 30 },
        });
        self.api
            .reply("getNodeMetrics", FakeResponse::new(200, none));
    }

    /// What an owner of Example Lab reads on its screen, once each: its
    /// members and its setup audit.
    pub(crate) fn answer_owner_reads(&self) {
        self.api
            .reply("listOrganisationMembers", FakeResponse::new(200, members()));
        self.api
            .reply("listSetupAudit", FakeResponse::new(200, setup_audit()));
    }
}

/// The ID of Example Website, a project of Example Lab.
pub(crate) const PROJECT: &str = "9b000000-0000-4000-8000-000000000001";
/// Grace Example's access to Example Website.
pub(crate) const GRACE_IN_PROJECT: &str = "8c000000-0000-4000-8000-000000000002";
/// Lin Example, a member of Example Lab without access to Example Website.
pub(crate) const LIN: &str = "6a1b2c3d-0000-4000-8000-000000000008";
/// The ID of the deploy key of Example Website.
pub(crate) const KEY: &str = "4b000000-0000-4000-8000-000000000001";

/// Example Website, as `getProject` answers.
pub(crate) fn project() -> Value {
    json!({
        "id": PROJECT, "name": "Example Website", "createdAt": 1_765_756_800, "version": 3,
        "project": { "organisationId": LAB, "projectId": PROJECT },
    })
}

/// The projects of Example Lab, as `listProjects` answers.
pub(crate) fn projects() -> Value {
    json!({
        "items": [
            project(),
            { "id": "9b000000-0000-4000-8000-000000000002", "name": "Example Docs",
              "createdAt": 1_765_843_200, "version": 1,
              "project": { "organisationId": LAB,
                           "projectId": "9b000000-0000-4000-8000-000000000002" } },
        ],
        "nextCursor": null,
        "watchCursor": "p1",
    })
}

/// Who has access to Example Website, as `listProjectMembers` answers.
pub(crate) fn project_members() -> Value {
    let scope = json!({ "organisationId": LAB, "projectId": PROJECT });
    json!({
        "items": [
            { "id": "8c000000-0000-4000-8000-000000000001", "createdAt": 1_765_756_800,
              "version": 1, "displayName": "Ada Example", "organisationMemberId": ADA_IN_LAB,
              "project": scope, "role": "admin" },
            { "id": GRACE_IN_PROJECT, "createdAt": 1_765_756_800, "version": 4,
              "displayName": "Grace Example", "organisationMemberId": GRACE,
              "project": scope, "role": "member" },
        ],
        "nextCursor": null,
        "watchCursor": "g1",
    })
}

/// Who can get access to Example Website, as `listGrantCandidates` answers.
pub(crate) fn grant_candidates() -> Value {
    json!({
        "items": [ { "membershipId": LIN, "displayName": "Lin Example" } ],
        "nextCursor": null,
    })
}

/// The keys of Example Website, as `listProjectKeys` answers.
pub(crate) fn project_keys() -> Value {
    json!({
        "items": [
            { "id": KEY, "name": "Deploy", "createdAt": 1_765_756_800, "version": 2,
              "actions": ["project:read", "permanent:write"],
              "project": { "organisationId": LAB, "projectId": PROJECT } },
        ],
        "nextCursor": null,
        "watchCursor": "k1",
    })
}

impl Fixture {
    /// The projects of Example Lab, once.
    pub(crate) fn answer_projects(&self) {
        self.api
            .reply("listProjects", FakeResponse::new(200, projects()));
    }

    /// Nothing is in the projects of [`projects`], as their cards read it once.
    /// The health overview has nothing else to look through unless a test
    /// provides an organisation list.
    pub(crate) fn answer_empty_projects(&self) {
        self.answer_no_health_organisations();
        self.answer_empty_project_extras();
        let nothing = json!({ "items": [], "nextCursor": null, "watchCursor": "c1" });
        for list in ["listRoutes", "listServices", "listVms", "listVolumes"] {
            for _ in 0..2 {
                self.api
                    .reply(list, FakeResponse::new(200, nothing.clone()));
            }
        }
    }

    /// Projects with no databases or secrets in their preview.
    pub(crate) fn answer_empty_project_extras(&self) {
        for operation in ["listDatabases", "listSecrets"] {
            self.api.reply_by(operation, |_| {
                FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
            });
        }
    }

    /// What Home reads for someone who runs an organisation or the cluster, in
    /// which nothing runs: its own look at everything, and the cards of the
    /// projects. Their account says that they build, so no app is read for it.
    pub(crate) fn answer_home(&self) {
        self.answer_organisations();
        // The two reads can come in any order, so every organisation has the
        // same two projects.
        for _ in 0..3 {
            self.answer_projects();
        }
        for _ in 0..3 {
            self.answer_empty_projects();
        }
    }

    /// The extra overview read on Projects when a test scripts the project
    /// list itself through the queued replies.
    pub(crate) fn answer_quiet_health(&self) {
        self.answer_empty_project_extras();
        self.answer_no_health_organisations();
        self.api.reply_by("listProjects", |request| {
            let body = if request.path.contains(LAB) {
                projects()
            } else {
                json!({ "items": [], "nextCursor": null })
            };
            FakeResponse::new(200, body)
        });
        for list in ["listRoutes", "listServices", "listVms", "listVolumes"] {
            self.api.reply_by(list, |_| {
                FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
            });
        }
        self.api.reply_by("listNodes", |_| {
            FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
        });
        self.api.reply_by("listNodeMetrics", |_| {
            FakeResponse::new(200, json!({ "nodes": [] }))
        });
    }

    fn answer_no_health_organisations(&self) {
        self.api.reply_by("listOrganisations", |_| {
            FakeResponse::new(200, json!({ "items": [], "nextCursor": null }))
        });
    }

    /// What the screen of Example Website reads, once each.
    pub(crate) fn answer_project(&self) {
        self.api
            .reply("getProject", FakeResponse::new(200, project()));
        self.api.reply(
            "listProjectMembers",
            FakeResponse::new(200, project_members()),
        );
        self.api.reply(
            "listGrantCandidates",
            FakeResponse::new(200, grant_candidates()),
        );
        self.answer_role_history();
        self.api
            .reply("listProjectKeys", FakeResponse::new(200, project_keys()));
        let places = json!({ "places": [] });
        self.api
            .reply("getProjectCanvas", FakeResponse::new(200, places));
        self.answer_settings("listProjectSettings", Some("listProjectSettingChanges"));
    }

    /// The settings that `list` reads and who changed them, once each.
    pub(crate) fn answer_settings(&self, list: &'static str, changes: Option<&'static str>) {
        self.api.reply(list, FakeResponse::new(200, settings()));
        if let Some(changes) = changes {
            self.api
                .reply(changes, FakeResponse::new(200, setting_changes()));
        }
    }
}

impl Fixture {
    /// Who has access to Example Website and who can get it, once each, as a
    /// change to its access reads them again.
    pub(crate) fn answer_project_access(&self) {
        self.api.reply(
            "listProjectMembers",
            FakeResponse::new(200, project_members()),
        );
        self.api.reply(
            "listGrantCandidates",
            FakeResponse::new(200, grant_candidates()),
        );
        self.answer_role_history();
    }

    /// An empty page of project role history.
    pub(crate) fn answer_role_history(&self) {
        self.api.reply(
            "listProjectRoleChanges",
            FakeResponse::new(
                200,
                json!({
                    "items": [], "nextCursor": null, "watchCursor": null,
                }),
            ),
        );
    }
}

/// The ID of example-builder, a virtual machine of Example Website.
pub(crate) const BUILDER: &str = "5c000000-0000-4000-8000-000000000001";
/// The ID of Example Mac, a virtual machine of Example Website that cannot be
/// placed.
pub(crate) const MAC: &str = "5c000000-0000-4000-8000-000000000002";
/// The ID of the image both virtual machines boot.
pub(crate) const IMAGE: &str = "1b000000-0000-4000-8000-000000000001";

/// Where the permanent resources of Example Website live.
fn scope() -> Value {
    json!({ "organisationId": LAB, "projectId": PROJECT })
}

/// example-builder, as `getVm` answers, with a field this version does not
/// know in its spec.
pub(crate) fn builder() -> Value {
    json!({
        "id": BUILDER, "version": 4, "generation": 2, "state": "desired",
        "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
        "observed": [ { "replica": 0, "state": "ready", "restarts": 1, "exits": 0,
                        "generation": 2, "permitId": 1, "sequence": 7,
                        "stopEvidence": null } ],
        "project": scope(),
        "spec": {
            "name": "example-builder", "schemaVersion": 1, "future": "kept",
            "workload": { "kind": "vm", "config": {
                "architecture": "x86_64",
                "boot": { "platform": "linux", "image": { "id": IMAGE } },
                "resources": { "cpuMillicores": 2000, "memoryBytes": 4_294_967_296_u64,
                               "diskBytes": 42_949_672_960_u64, "gpuMemoryBytes": 0 },
                "secrets": [], "volumes": [],
            } },
        },
    })
}

/// Example Mac, which no node can take.
pub(crate) fn mac() -> Value {
    json!({
        "id": MAC, "version": 1, "generation": 1, "state": "desired",
        "managedBy": { "kind": "stack", "id": "3c000000-0000-4000-8000-000000000001" },
        "drift": null,
        "conditions": [ { "type": "placement_blocked", "reason": "architecture_mismatch" } ],
        "observed": [],
        "project": scope(),
        "spec": {
            "name": "Example Mac", "schemaVersion": 1,
            "workload": { "kind": "vm", "config": {
                "architecture": "aarch64",
                "boot": { "platform": "macos", "image": { "id": IMAGE } },
                "resources": { "cpuMillicores": 4000, "memoryBytes": 8_589_934_592_u64,
                               "diskBytes": 85_899_345_920_u64, "gpuMemoryBytes": 0 },
                "secrets": [], "volumes": [],
            } },
        },
    })
}

/// The virtual machines of Example Website, as `listVms` answers.
pub(crate) fn vms() -> Value {
    json!({ "items": [builder(), mac()], "nextCursor": null, "watchCursor": "v1" })
}

/// The ID of example-web, an HTTPS route of Example Website.
pub(crate) const WEB: &str = "6d000000-0000-4000-8000-000000000001";
/// The ID of Example Database, a TCP route of Example Website.
pub(crate) const DATABASE: &str = "6d000000-0000-4000-8000-000000000002";
/// The service and the ephemeral request the routes send to.
pub(crate) const SERVICE: &str = "2c000000-0000-4000-8000-000000000001";
pub(crate) const WAITING: &str = "2e000000-0000-4000-8000-000000000001";
pub(crate) const LEASED: &str = "2e000000-0000-4000-8000-000000000002";

/// example-web, as `getRoute` answers.
pub(crate) fn web() -> Value {
    json!({
        "id": WEB, "version": 2, "generation": 3, "state": "desired",
        "managedBy": { "kind": "direct" }, "drift": null, "conditions": [], "observed": [],
        "ingressRoutes": null, "project": scope(),
        "spec": {
            "name": "example-web", "schemaVersion": 1,
            "workload": { "kind": "route", "config": {
                "listener": { "kind": "https", "hostname": "app.example.com" },
                "backend": { "kind": "service", "serviceId": SERVICE, "port": "http" },
                "audience": "public",
            } },
        },
    })
}

/// Example Database, as `getRoute` answers.
pub(crate) fn database() -> Value {
    json!({
        "id": DATABASE, "version": 5, "generation": 2, "state": "desired",
        "managedBy": { "kind": "direct" }, "drift": null, "conditions": [], "observed": [],
        "ingressRoutes": [ { "routeId": DATABASE, "state": "serving", "reason": "serving",
                             "port": 5432, "claimGeneration": 6 } ],
        "project": scope(),
        "spec": {
            "name": "Example Database", "schemaVersion": 1,
            "workload": { "kind": "route", "config": {
                "listener": { "kind": "tcp", "port": 5432 },
                "backend": { "kind": "environment", "requestId": LEASED, "port": 5432 },
                "audience": "mesh_only",
            } },
        },
    })
}

/// The routes of Example Website, as `listRoutes` answers.
///
/// A list leaves out where a publication stands.
pub(crate) fn routes() -> Value {
    let mut database = database();
    database["ingressRoutes"] = Value::Null;
    json!({ "items": [web(), database], "nextCursor": null, "watchCursor": "r1" })
}

/// The claim of app.example.com, waiting for its proof.
pub(crate) fn hostname() -> Value {
    json!({
        "routeId": WEB, "hostname": "app.example.com", "generation": 4, "state": "pending",
        "txtName": "_canaveral.app.example.com", "txtValue": "proof-example-1",
        "nodes": [NODE_ONE], "readyNodes": [], "verification": null,
        "certificate": { "state": "not_requested", "expiresAt": null, "failureReason": null,
                         "lastAttemptAt": null, "wrappingKeyIssue": null },
    })
}

/// The publication of Example Database.
pub(crate) fn publication() -> Value {
    json!({ "routeId": DATABASE, "state": "serving", "reason": "serving", "port": 5432,
            "claimGeneration": 6 })
}

fn sizes(cpu: u64, memory: u64) -> Value {
    amounts(cpu, memory, 0)
}

fn ephemeral(id: &str, state: &str, image: &str, lease: Value) -> Value {
    json!({
        "id": id, "version": 3, "generation": 2, "createdAt": 1_765_756_800, "state": state,
        "refusal": null, "lease": lease, "project": scope(),
        "spec": {
            "kind": "linux_sandbox", "workloadKind": "general", "image": image,
            "imageSource": "installation", "architecture": "x86_64",
            "resources": sizes(1000, 2_147_483_648), "durationSeconds": 3600,
            "priority": 1, "preemptible": false, "access": ["internet"],
            "queueDeadline": 1_765_760_400,
        },
    })
}

/// A request of Example Website that waits.
pub(crate) fn waiting_request() -> Value {
    ephemeral(WAITING, "waiting", "example/ci", Value::Null)
}

/// A request of Example Website that holds a lease.
pub(crate) fn leased_request() -> Value {
    ephemeral(
        LEASED,
        "ready",
        "example/db",
        json!({
            "id": "2f000000-0000-4000-8000-000000000001", "admittedAt": 1_765_757_000,
            "deadline": 1_765_760_600, "maxDeadline": 1_765_771_400, "noticeDeadline": null,
            "fenced": false, "endedAs": null,
        }),
    )
}

/// A request of Example Website that holds a simulator.
pub(crate) fn borrowed_simulator() -> Value {
    let mut request = leased_request();
    request["spec"]["kind"] = json!("mobile_device");
    request["spec"]["workloadKind"] = json!("ios_simulator");
    request["spec"]["image"] = json!("iPhone-17e@iOS-27-3");
    request
}

/// Sends what a simulator shows to whoever watches it.
pub(crate) fn send_picture(stream: &FakeStream, sequence: u64, picture: &image::RgbImage) {
    let mut png = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let png = png.into_inner();
    let digest = ring::digest::digest(&ring::digest::SHA256, &png);
    let digest: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let (width, height) = picture.dimensions();
    stream.send(json!({ "type": "frame", "frame": {
        "sequence": sequence, "width": width, "height": height, "mime": "image/png",
        "manifest": { "bytes": png.len(), "sha256": digest } } }));
    stream.send_binary(png);
    stream.send(json!({ "type": "frame_end", "sequence": sequence }));
}

/// The ephemeral requests of Example Website, as `listEphemeral` answers.
pub(crate) fn ephemeral_requests() -> Value {
    json!({ "items": [waiting_request(), leased_request()], "nextCursor": null,
            "watchCursor": null })
}

/// An ephemeral policy, as each of the policy reads answers.
pub(crate) fn ephemeral_policy(waiting: u64) -> Value {
    json!({
        "waiting": { "count": waiting, "resources": sizes(8000, 17_179_869_184) },
        "held": { "count": 2, "resources": sizes(4000, 8_589_934_592) },
        "maxSize": sizes(2000, 4_294_967_296), "maxLifetimeSeconds": 7200,
        "maxQueueSeconds": 1800, "imageSources": ["installation"],
        "networkAccess": ["internet"],
    })
}

impl Fixture {
    /// The projects of Example Lab and the virtual machines of Example
    /// Website, once each.
    pub(crate) fn answer_vms(&self) {
        self.answer_projects();
        self.api.reply("listVms", FakeResponse::new(200, vms()));
    }

    /// The projects of Example Lab, and the routes of Example Website with
    /// the services they send to and what they publish, once each.
    pub(crate) fn answer_routes(&self) {
        self.answer_projects();
        self.api
            .reply("listRoutes", FakeResponse::new(200, routes()));
        self.api
            .reply("listServices", FakeResponse::new(200, services()));
        self.answer_published();
    }

    /// What the cards of the routes of Example Website ask for, once each.
    pub(crate) fn answer_published(&self) {
        self.api
            .reply("getHostname", FakeResponse::new(200, hostname()));
        self.api.reply(
            "getIngressPublication",
            FakeResponse::new(200, publication()),
        );
    }

    /// The key of the lease, which its borrower gets once.
    pub(crate) fn answer_lease_key(&self) {
        let key = generate_credential(CredentialKind::LeaseKey).unwrap();
        self.api.reply(
            "issueLeaseKey",
            FakeResponse::new(201, json!({ "leaseKey": key.expose() })),
        );
    }

    /// What a borrowed simulator answers when its screen opens on `channel`, and to
    /// `changes` after that.
    pub(crate) fn answer_screen(&self, channel: &str, reopened: bool, changes: usize) {
        let limits = [
            "list_entries",
            "list_bytes",
            "directory_scan_entries",
            "file_bytes",
            "transfer_bytes",
            "chunk_bytes",
            "concurrent_transfers",
            "concurrent_commands",
            "concurrent_terminals",
            "process_output_bytes",
            "terminal_replay_bytes",
            "timeout_ms",
            "idle_ms",
            "absolute_ms",
            "env_entries",
            "env_bytes",
            "stdin_bytes",
            "reconnect_ms",
            "receipts",
        ];
        let limits: serde_json::Map<_, _> = limits
            .map(|name| (name.to_owned(), json!(1)))
            .into_iter()
            .collect();
        let operations = [
            "display.open",
            "display.frames",
            "input.pointer",
            "device.press",
        ];
        self.api.reply(
            "getCapabilities",
            FakeResponse::new(
                200,
                json!({ "channel": channel, "advertisement": {
                    "version": 1, "operations": operations, "limits": limits } }),
            ),
        );
        let answers = reopened.then(|| json!({})).into_iter().chain([
            json!({ "view": 1 }),
            json!({ "buttons": ["home", "lock"], "settings": [], "permissions": [] }),
        ]);
        for answer in answers.chain((0..changes).map(|_| json!({}))) {
            self.api
                .reply("invokeCapability", FakeResponse::new(200, answer));
        }
    }

    /// What the Queue screen reads for Example Website, once each, for its
    /// owner Ada Example: the requests, the project's policy and the
    /// organisation's. An operator also reads the ceiling.
    pub(crate) fn answer_queue(&self, operator: bool) {
        self.answer_projects();
        if operator {
            self.api.reply(
                "getEphemeralQueue",
                FakeResponse::new(200, json!({ "waiting": 3 })),
            );
        }
        self.api.reply(
            "listEphemeral",
            FakeResponse::new(200, ephemeral_requests()),
        );
        self.api.reply(
            "getProjectEphemeralPolicy",
            FakeResponse::new(200, ephemeral_policy(4)),
        );
        self.api.reply(
            "getOrganisationEphemeralPolicy",
            FakeResponse::new(200, ephemeral_policy(6)),
        );
        if operator {
            self.api.reply(
                "getOrganisationEphemeralCeiling",
                FakeResponse::new(200, ephemeral_policy(9)),
            );
        }
    }
}

/// The ID of orders, a PostgreSQL database of Example Website, connected to
/// Example API.
pub(crate) const ORDERS: &str = "3d000000-0000-4000-8000-000000000001";
/// The ID of cache, an SQLite database of Example Website, not connected.
pub(crate) const CACHE: &str = "3d000000-0000-4000-8000-000000000002";
/// The services of Example Website that a database can be connected to.
/// [`SERVICE`] is Example API.
pub(crate) const WORKER: &str = "2c000000-0000-4000-8000-000000000002";

/// A database of Example Website, as `getDatabase` answers.
pub(crate) fn managed_database(id: &str, name: &str, engine: &str, service: Option<&str>) -> Value {
    json!({
        "id": id, "version": 4, "project": scope(),
        "spec": { "name": name, "engine": engine },
        "serviceId": service,
    })
}

pub(crate) fn orders() -> Value {
    managed_database(ORDERS, "orders", "postgresql", Some(SERVICE))
}

pub(crate) fn cache() -> Value {
    managed_database(CACHE, "cache", "sqlite", None)
}

/// The orders database with a server that was last asked to be `state` and
/// is in `phase`.
pub(crate) fn served_orders(state: &str, phase: &str, service: Option<&str>) -> Value {
    let mut database = managed_database(ORDERS, "orders", "postgresql", service);
    database["runtime"] = json!({
        "state": state, "engineVersion": "18.7",
        "nodeId": "1a000000-0000-4000-8000-0000000000d1",
        "serviceId": "2c000000-0000-4000-8000-0000000000d1",
    });
    database["status"] = json!({ "phase": phase });
    database
}

/// What can be plugged in, as `listPlugins` answers.
pub(crate) fn plugins() -> Value {
    let room = |cpu: u64, memory: u64, disk: u64| json!({ "cpuMillicores": cpu, "memoryBytes": memory << 20, "sizeBytes": disk << 20 });
    json!({ "items": [
        { "name": "postgresql", "title": "PostgreSQL", "group": "database", "version": "18.7",
          "summary": "A database server that several applications can share.",
          "longestName": 60, "actions": ["stop"], "cannot": [],
          "capacity": { "least": room(100, 256, 512), "usual": room(500, 512, 10_240) },
          "endpoints": [{ "name": "postgresql", "speaks": "postgresql", "port": 5432 }] },
        { "name": "sqlite", "title": "SQLite", "group": "database",
          "summary": "A small database in one file, for a single application.",
          "longestName": 63, "actions": [], "cannot": [], "endpoints": [] },
    ] })
}

/// The databases of Example Website, as `listDatabases` answers.
pub(crate) fn databases() -> Value {
    json!({ "items": [orders(), cache()], "nextCursor": null, "watchCursor": "d1" })
}

/// A service of Example Website, as `listServices` lists it. The Storage
/// screen reads only its state, ID, name and volumes, so the rest of its spec is
/// left out.
pub(crate) fn service(id: &str, name: &str) -> Value {
    json!({ "id": id, "version": 1, "state": "desired", "spec": { "name": name, "schemaVersion": 1 } })
}

/// The services of Example Website, as `listServices` answers. The API keeps
/// its uploads on a volume.
pub(crate) fn services() -> Value {
    let mut api = service(SERVICE, "Example API");
    api["spec"]["workload"] = json!({ "config": { "containers": [
        { "name": "api", "volumes": [{ "id": UPLOADS, "destination": "/var/lib/uploads" }] },
    ] } });
    json!({
        "items": [api, service(WORKER, "Example Worker")],
        "nextCursor": null, "watchCursor": null,
    })
}

impl Fixture {
    /// The secrets of Example Website, once: there are none.
    pub(crate) fn answer_secrets(&self) {
        let none = json!({ "items": [], "nextCursor": null, "watchCursor": "s1" });
        self.api.reply("listSecrets", FakeResponse::new(200, none));
    }

    /// The volumes of Example Website, once.
    pub(crate) fn answer_volumes(&self) {
        self.api
            .reply("listVolumes", FakeResponse::new(200, volumes()));
    }

    /// The projects of Example Lab, and the databases, volumes and services of
    /// Example Website, once each.
    pub(crate) fn answer_databases(&self) {
        self.answer_projects();
        self.api
            .reply("listDatabases", FakeResponse::new(200, databases()));
        self.answer_volumes();
        self.api
            .reply("listServices", FakeResponse::new(200, services()));
    }
}

/// The ID of example-queue, a service of Example Website that no node can
/// take.
pub(crate) const QUEUE_SERVICE: &str = "2c000000-0000-4000-8000-000000000003";

/// nginx:1.29 with these versions, as `lookupImage` answers.
pub(crate) fn found_image(platforms: Value) -> Value {
    json!({
        "image": { "registry": "docker.io", "repository": "library/nginx", "tag": "1.29",
                   "digest": format!("sha256:{}", "0123456789abcdef".repeat(4)) },
        "platforms": platforms,
    })
}

/// nginx:1.29 for two kinds of machine, which expects to run as root.
pub(crate) fn nginx() -> Value {
    let version = |architecture: &str, bytes: u64| {
        json!({ "architecture": architecture, "available": true, "downloadBytes": bytes,
                "command": ["/docker-entrypoint.sh"], "args": ["nginx", "-g", "daemon off;"],
                "ports": [80],
                "problems": [
                    { "code": "runs_as_root", "blocking": false, "detail": "This image expects to run as root. Canaveral runs it as an ordinary user, so it may stop right after it starts." },
                ] })
    };
    found_image(json!([
        version("x86_64", 72_351_632),
        version("aarch64", 69_206_016)
    ]))
}

/// What a node reports of one copy of a service of generation 3.
pub(crate) fn copy_report(replica: u64, state: &str, exits: u64, restarts: u64) -> Value {
    json!({ "replica": replica, "state": state, "exits": exits, "restarts": restarts,
            "generation": 3, "permitId": replica + 1, "sequence": 4, "stopEvidence": null })
}

/// Where one copy of a service is placed.
pub(crate) fn placed(replica: u64, node: &str) -> Value {
    json!({ "replica": replica, "remotePlacement": { "state": "placed", "nodeId": node } })
}

/// A copy of a service that no node can take.
pub(crate) fn blocked(replica: u64, reason: &str) -> Value {
    json!({ "replica": replica, "remotePlacement": { "state": "blocked", "reason": reason } })
}

/// A service of Example Website with one container, as `getService` answers.
/// Without `steps` it is as `listServices` lists it.
pub(crate) fn running_service(
    id: &str,
    name: &str,
    replicas: u64,
    observed: Vec<Value>,
    steps: Option<Vec<Value>>,
) -> Value {
    let mut service = json!({
        "id": id, "version": 6, "generation": 3, "state": "desired",
        "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
        "observed": observed, "project": scope(),
        "spec": {
            "name": name, "schemaVersion": 1, "future": "kept",
            "workload": { "kind": "service", "config": {
                "architecture": "x86_64", "replicas": replicas,
                "containers": [ {
                    "name": "web", "image": { "id": IMAGE },
                    "resources": { "cpuMillicores": 500, "memoryBytes": 536_870_912,
                                   "diskBytes": 1_073_741_824, "gpuMemoryBytes": 0 },
                    "ports": [ { "name": "http", "port": 8080 } ],
                    "healthCheck": { "port": "http", "intervalSeconds": 10,
                                     "timeoutSeconds": 2, "failureThreshold": 3 },
                    "restartPolicy": "always", "volumes": [], "secrets": [],
                } ],
            } },
        },
    });
    if let Some(steps) = steps {
        service["replicaSteps"] = json!(steps);
    }
    service
}

/// example-api with four copies: a healthy one, one that starts, one that
/// keeps stopping and one that no node can take.
pub(crate) fn api_service() -> Value {
    running_service(
        SERVICE,
        "example-api",
        4,
        vec![
            copy_report(0, "ready", 0, 0),
            // It keeps stopping. Each start is a new run, which counts anew.
            copy_report(2, "not_ready", 0, 0),
        ],
        Some(vec![
            placed(0, NODE_ONE),
            placed(1, NODE_TWO),
            placed(2, NODE_TWO),
            blocked(3, "insufficient_budget"),
        ]),
    )
}

/// example-api with what its broken copy wrote before it stopped, as
/// `getService` answers with `output=last_exit`.
pub(crate) fn api_service_output() -> Value {
    let mut service = api_service();
    let tail = |text: &str| json!({ "text": text, "truncated": false });
    service["replicaOutput"] = json!([
        { "replica": 0, "state": "running",
          "members": [ { "member": "web", "stdout": tail("ready"), "stderr": tail("") } ] },
        { "replica": 1, "state": "tail_gone" },
        { "replica": 2, "state": "exited",
          "members": [ { "member": "web", "stdout": tail("starting"),
                         "stderr": tail("error: DATABASE_URL is not set\n") } ] },
        { "replica": 3, "state": "tail_gone" },
    ]);
    service
}

/// A volume of Example Website, and one that its node still prepares.
pub(crate) const UPLOADS: &str = "7a000000-0000-4000-8000-000000000001";
pub(crate) const INDEX: &str = "7a000000-0000-4000-8000-000000000002";

fn volume_with(id: &str, bytes: u64, conditions: Value, observed: Value) -> Value {
    json!({
        "id": id, "version": 2, "generation": 1, "state": "desired", "conditions": conditions,
        "observed": observed, "project": scope(),
        "managedBy": { "kind": "direct" }, "drift": null, "usage": null,
        "spec": { "name": if id == INDEX { "index" } else { "uploads" }, "sizeBytes": bytes, "placement": { "kind": "local", "nodeId": NODE_ONE } },
    })
}

/// The volumes of Example Website, as `listVolumes` answers.
pub(crate) fn volumes() -> Value {
    let attached = json!({ "attached": true, "copyId": NODE_ONE, "sizeBytes": 10_737_418_240_u64 });
    json!({
        "items": [
            volume_with(UPLOADS, 10_737_418_240, json!([]), attached),
            volume_with(INDEX, 2_147_483_648, json!(["provision_pending"]), Value::Null),
        ],
        "nextCursor": null, "watchCursor": "v1",
    })
}

/// The same volumes, of which the first has `free` bytes left and the version
/// `version`.
pub(crate) fn filling_volumes(free: u64, version: u64) -> Value {
    let mut volumes = volumes();
    let filling = &mut volumes["items"][0];
    filling["version"] = json!(version);
    filling["conditions"] = json!(["nearly_full"]);
    let total = 10_464_022_528_u64;
    filling["usage"] = json!({ "totalBytes": total, "usedBytes": total - 536_870_912 - free,
                               "availableBytes": free });
    volumes
}

/// Secrets of Example Website: the one that example-api reads, and one that
/// Example Worker reads.
pub(crate) const DATABASE_PASSWORD: &str = "5e000000-0000-4000-8000-000000000001";
pub(crate) const MAIL_KEY: &str = "5e000000-0000-4000-8000-000000000002";

/// One secret as the API answers it, which is never with its value.
pub(crate) fn secret(id: &str, name: &str, version: u64) -> Value {
    json!({ "id": id, "name": name, "version": version, "project": scope() })
}

/// The secrets of Example Website, as `listSecrets` answers.
pub(crate) fn secrets(version: u64) -> Value {
    json!({
        "items": [
            secret(DATABASE_PASSWORD, "database-password", version),
            secret(MAIL_KEY, "mail-key", 1),
        ],
        "nextCursor": null, "watchCursor": "s1",
    })
}

/// The service with these secrets in its first container.
pub(crate) fn with_secrets(mut service: Value, secrets: &[&str]) -> Value {
    let secrets = secrets.iter().map(|id| json!({ "id": id }));
    service["spec"]["workload"]["config"]["containers"][0]["secrets"] = secrets.collect();
    service
}

fn with_volumes(mut service: Value) -> Value {
    service["spec"]["workload"]["config"]["containers"][0]["volumes"] = json!([
        { "id": UPLOADS, "destination": "/var/lib/uploads" },
        { "id": INDEX, "destination": "/var/lib/index" },
    ]);
    service
}

/// example-api with three healthy copies on two nodes, and two volumes.
pub(crate) fn healthy_service() -> Value {
    let copies = (0..3).map(|copy| copy_report(copy, "ready", 0, u64::from(copy == 1)));
    let steps = vec![
        placed(0, NODE_ONE),
        placed(1, NODE_TWO),
        placed(2, NODE_ONE),
    ];
    with_volumes(running_service(
        SERVICE,
        "example-api",
        3,
        copies.collect(),
        Some(steps),
    ))
}

/// example-api with one healthy copy on Node One, and these volumes.
pub(crate) fn single_service(volumes: Value) -> Value {
    let copies = vec![copy_report(0, "ready", 0, 0)];
    let steps = Some(vec![placed(0, NODE_ONE)]);
    let mut service = running_service(SERVICE, "example-api", 1, copies, steps);
    service["spec"]["workload"]["config"]["containers"][0]["volumes"] = volumes;
    service
}

/// example-api after someone stopped it, with a copy on a node that does not
/// answer.
pub(crate) fn stopping_service() -> Value {
    let mut service = healthy_service();
    service["spec"]["workload"]["config"]["stopped"] = json!(true);
    service.as_object_mut().unwrap().remove("replicaSteps");
    service["observed"] = json!([copy_report(0, "ready", 0, 0)]);
    service["conditions"] = json!([{ "type": "stopping", "reason": "host_unreachable",
        "since": 1_765_756_800,
        "message": "1 copy still has to stop. Waiting for contact with its node to confirm it." }]);
    service
}

/// example-api after its last copy stopped.
pub(crate) fn stopped_service() -> Value {
    let mut service = stopping_service();
    service["observed"] = json!([]);
    service["conditions"] = json!([{ "type": "stopped", "reason": "stopped_on_request",
        "since": 1_765_756_800,
        "message": "Stopped on request. Its settings and volumes are kept." }]);
    service
}

/// example-api just after it was created.
pub(crate) fn starting_service() -> Value {
    let copies = vec![copy_report(0, "starting", 0, 0)];
    let steps = vec![placed(0, NODE_ONE), placed(1, NODE_TWO)];
    with_volumes(running_service(
        SERVICE,
        "example-api",
        2,
        copies,
        Some(steps),
    ))
}

/// example-api with one copy, that stops as soon as it starts.
pub(crate) fn broken_service() -> Value {
    let copies = vec![copy_report(0, "not_ready", 0, 7)];
    running_service(
        SERVICE,
        "example-api",
        1,
        copies,
        Some(vec![placed(0, NODE_ONE)]),
    )
}

pub(crate) fn broken_service_output() -> Value {
    let mut service = broken_service();
    let tail = |text: &str| json!({ "text": text, "truncated": false });
    service["replicaOutput"] = json!([{ "replica": 0, "state": "exited", "members": [ {
        "member": "web", "stdout": tail("starting"),
        "stderr": tail("error: cannot reach the database at db:5432\nconnection refused\n"),
    } ] }]);
    service
}

/// example-api with copies that no node can take, for two reasons.
pub(crate) fn stuck_service() -> Value {
    let steps = vec![
        blocked(0, "insufficient_budget"),
        blocked(1, "insufficient_budget"),
        blocked(2, "host_draining"),
    ];
    running_service(SERVICE, "example-api", 3, Vec::new(), Some(steps))
}

/// The services of Example Website with all that `listServices` says of
/// them.
pub(crate) fn service_resources() -> Value {
    let mut listed = api_service();
    listed.as_object_mut().unwrap().remove("replicaSteps");
    let mut waiting = running_service(QUEUE_SERVICE, "example-queue", 1, Vec::new(), None);
    waiting["conditions"] = json!([
        { "type": "reference_unresolved", "reason": "registry_resolution_unconfirmed" },
    ]);
    json!({ "items": [listed, waiting], "nextCursor": null, "watchCursor": "s1" })
}

impl Fixture {
    /// The projects of Example Lab and the services of Example Website, once
    /// each.
    pub(crate) fn answer_services(&self) {
        self.answer_projects();
        self.api
            .reply("listServices", FakeResponse::new(200, service_resources()));
    }
}

/// The ID of the machine at `index` of [`Fixture::answer_cluster`].
pub(crate) fn machine_id(index: usize) -> String {
    format!("4d000000-0000-4000-8000-{:012}", index + 1)
}

/// Machines of every kind, with made-up names. The fourth is away, and the
/// sixth takes no new work.
pub(crate) fn machines(count: usize) -> Value {
    const NAMES: [&str; 10] = [
        "Birch", "Cedar", "Willow", "Maple", "Rowan", "Hazel", "Aspen", "Larch", "Alder", "Olive",
    ];
    // Architecture, platform, processors and memory in GiB.
    const KINDS: [(&str, &str, u64, u64); 5] = [
        ("x86_64", "linux", 8, 16),
        ("aarch64", "linux", 4, 8),
        ("x86_64", "linux", 64, 256),
        ("aarch64", "linux", 4, 4),
        ("aarch64", "macos", 12, 32),
    ];
    let items: Vec<_> = (0..count)
        .map(|index| {
            let name = match index / NAMES.len() {
                0 => NAMES[index].to_owned(),
                round => format!("{} {}", NAMES[index % NAMES.len()], round + 1),
            };
            let (architecture, platform, cpus, memory) = KINDS[index % KINDS.len()];
            let mut node = node(&machine_id(index), &name, index == 0);
            let seen = 1_765_756_800_u64;
            node["inventory"] = json!({
                "architecture": architecture, "platform": platform, "logicalCpus": cpus,
                "memoryBytes": memory << 30,
                "osName": if platform == "macos" { "macOS" } else { "Debian" },
                "osVersion": if platform == "macos" { "26" } else { "12" },
                // Of many machines it went away just now, with its memory full.
                "reportedAt": match (index, count) {
                    (3, ..=5) => seen - 7_500,
                    (3, _) => seen - 740,
                    _ => seen,
                },
                "health": { "healthy": true, "reportedAt": seen },
                "disk": { "totalBytes": (cpus * 32) << 30,
                          "availableBytes": (cpus * (30 - index as u64 * 7 % 27)) << 30 },
            });
            node["cluster"]["placement"]["draining"] = json!(index == 5);
            if count == 4 && index == 0 {
                // It only runs the cluster, so it never reports about itself.
                let inventory = node["inventory"].as_object_mut().unwrap();
                inventory.insert("reportedAt".into(), json!(seen - 36_000));
                inventory.remove("disk");
                inventory.remove("health");
                node["cluster"]["budgets"]["permanent"] = amounts(0, 0, 0);
            }
            if index == 2 {
                // It runs apps, and nobody gave it a budget for them.
                node["cluster"]["budgets"]["permanent"] = amounts(0, 0, 0);
                node["cluster"]["overCommitted"] = json!(true);
                // It has public addresses too.
                node["cluster"]["roles"]["host"] = json!(["vm", "container", "ingress"]);
            }
            node
        })
        .collect();
    json!({ "items": items, "nextCursor": null, "watchCursor": "n1" })
}

/// A service of Example Website whose healthy copies are on `nodes`.
pub(crate) fn spread(id: usize, name: &str, nodes: &[usize]) -> Value {
    let id = format!("2c000000-0000-4000-8000-{:012}", id + 100);
    let copies = 0..nodes.len() as u64;
    running_service(
        &id,
        name,
        nodes.len() as u64,
        copies
            .clone()
            .map(|copy| copy_report(copy, "ready", 0, 0))
            .collect(),
        Some(
            copies
                .map(|copy| placed(copy, &machine_id(nodes[copy as usize])))
                .collect(),
        ),
    )
}

/// A volume of Example Website on the machine at `node`.
pub(crate) fn volume(id: usize, node: usize, gib: u64) -> Value {
    json!({
        "id": format!("7a000000-0000-4000-8000-{:012}", id), "version": 1, "generation": 1,
        "state": "desired", "project": scope(), "conditions": [],
        "observed": { "attached": true, "sizeBytes": gib << 30,
                      "copyId": "7b000000-0000-4000-8000-000000000001" },
        "managedBy": { "kind": "direct" }, "drift": null, "usage": null,
        "spec": { "name": format!("volume-{id}"), "sizeBytes": gib << 30,
                  "placement": { "kind": "local", "nodeId": machine_id(node) } },
    })
}

/// What each of `count` machines uses. The one that is away has only its last
/// numbers, and those with macOS are not measured.
fn machine_metrics(count: usize) -> Vec<Value> {
    let machines = machines(count);
    let machines = machines["items"].as_array().unwrap();
    let newest = machines.iter().map(|of| &of["inventory"]["reportedAt"]);
    let newest = newest.filter_map(Value::as_u64).max().unwrap();
    let each = machines.iter().enumerate().map(|(index, machine)| {
        let inventory = &machine["inventory"];
        let cpu = inventory["logicalCpus"].as_u64().unwrap() * 1000;
        let memory = inventory["memoryBytes"].as_u64().unwrap();
        let mut metrics = json!({
            "nodeId": machine["id"], "now": newest, "state": "current",
            "capacity": { "cpuMillicores": cpu, "memoryBytes": memory },
        });
        let part = |salt: u64| match (index, count, salt) {
            (3, 6.., 40) => 97,
            _ => 4 + (index as u64 * 53 + salt) % 84,
        };
        let at = inventory["reportedAt"].as_u64().unwrap();
        let latest = json!({
            "at": if index == 0 { newest } else { at }, "cpuMillicores": cpu / 100 * part(17), "memoryBytes": memory / 100 * part(40),
        });
        let mut not = |state: &str, reason: &str, message: &str| {
            metrics["state"] = json!(state);
            metrics["reason"] = json!(reason);
            metrics["message"] = json!(message);
        };
        let mac = inventory["platform"] == "macos";
        if mac {
            not("none", "unsupported_platform", "Canaveral does not measure use on a Mac yet.");
        } else if inventory["reportedAt"].as_u64() < Some(newest - 60) && index > 0 {
            let message = "There is no contact with this machine. These are its last numbers.";
            not("outdated", "unreachable", message);
        }
        if !mac {
            metrics["latest"] = latest;
        }
        metrics
    });
    each.collect()
}

impl Fixture {
    /// One project of the two organisations: Example Website.
    pub(crate) fn answer_one_project(&self) {
        for items in [vec![project()], Vec::new()] {
            let page = json!({ "items": items, "nextCursor": null });
            self.api.reply("listProjects", FakeResponse::new(200, page));
        }
        self.answer_joining(Value::Null);
    }

    /// What the panel of the machine `id` among `count` reads, once each.
    pub(crate) fn answer_machine(&self, count: usize, id: &str) {
        let machines = machines(count);
        let mut all = machines["items"].as_array().unwrap().iter();
        if let Some(machine) = all.find(|machine| machine["id"] == id) {
            self.api
                .reply("getNode", FakeResponse::new(200, machine.clone()));
        }
        self.api
            .reply("getNodeUsage", FakeResponse::new(200, node_usage()));
        self.api.reply(
            "getNodeMetrics",
            FakeResponse::new(200, machine_hour(count, id)),
        );
        for used in app_uses(count, id) {
            self.api
                .reply("getServiceMetrics", FakeResponse::new(200, used));
        }
    }

    /// Everything that the map of `count` machines reads, once each: the
    /// machines and what runs on them in the one project there is.
    pub(crate) fn answer_cluster(&self, count: usize) {
        self.answer_cluster_work(count, true);
    }

    pub(crate) fn answer_cluster_summary(&self, count: usize) {
        self.answer_cluster_work(count, false);
    }

    fn answer_cluster_work(&self, count: usize, topology: bool) {
        let reply = |operation: &str, body: Value| {
            self.api.reply(operation, FakeResponse::new(200, body));
        };
        let page = |items: Vec<Value>| json!({ "items": items, "nextCursor": null });
        reply("getMe", operator());
        reply("listNodes", machines(count));
        self.answer_joining(Value::Null);
        for index in 0..count {
            let mut usage = node_usage();
            let (cpus, memory) = ([8, 4, 64, 4, 12][index % 5], [16, 8, 256, 4, 32][index % 5]);
            let part = |salt: u64| 12 + (index as u64 * 37 + salt) % 76;
            usage["permanent"]["reserved"] =
                amounts(cpus * 10 * part(9), (memory << 30) / 100 * part(31), 0);
            if count == 4 && index == 0 {
                for bucket in ["permanent", "ephemeral"] {
                    usage[bucket]["reserved"] = amounts(0, 0, 0);
                }
            }
            reply("getNodeUsage", usage);
        }
        self.answer_metrics(machine_metrics(count));
        let mut organisations = organisations();
        organisations["items"].as_array_mut().unwrap().truncate(1);
        organisations["items"][0]["projectCount"] = json!(1);
        reply("listOrganisations", organisations);
        reply("listProjects", page(vec![project()]));

        let mut services: Vec<_> = app_homes(count)
            .iter()
            .enumerate()
            .map(|(index, (name, nodes))| {
                let mut service = spread(index, name, nodes);
                let container = &mut service["spec"]["workload"]["config"]["containers"][0];
                let cpu = [250, 500, 1000, 250, 500, 750][index % 6];
                let mib = [512, 1024, 1536, 256, 2048, 768][index % 6];
                container["resources"] = amounts(cpu, mib << 20, 1 << 30);
                service
            })
            .collect();
        // The third app keeps its data on a volume.
        services[2]["spec"]["workload"]["config"]["containers"][0]["volumes"] = json!([
            { "id": "7a000000-0000-4000-8000-000000000001", "destination": "/data" }
        ]);
        if count > 1 {
            // Something is wrong with one app, and another finds no room.
            services[1]["observed"][0]["state"] = json!("not_ready");
            services[1]["observed"][0]["exits"] = json!(3);
            services.push(running_service(
                QUEUE_SERVICE,
                "render",
                2,
                Vec::new(),
                Some(vec![
                    blocked(0, "insufficient_budget"),
                    blocked(1, "insufficient_budget"),
                ]),
            ));
        }
        for service in services
            .iter()
            .filter(|service| topology || service["id"].as_str() == Some(QUEUE_SERVICE))
        {
            reply("getService", service.clone());
        }
        for service in &mut services {
            service.as_object_mut().unwrap().remove("replicaSteps");
        }
        reply("listServices", page(services));
        let mut vms = vec![builder()];
        vms.truncate(count - 1);
        if count == 40 {
            // The disk of this one keeps it on its machine.
            vms[0]["spec"]["workload"]["config"]["volumes"] = json!([{ "id": UPLOADS }]);
        }
        for vm in vms.iter().filter(|_| topology) {
            let mut vm = vm.clone();
            if count == 5 {
                vm["replicaSteps"] = json!([
                    { "replica": 0,
                      "remotePlacement": { "state": "placed", "nodeId": machine_id(1) } }
                ]);
            }
            reply("getVm", vm);
        }
        reply("listVms", page(vms));
        let mut volumes = vec![volume(1, 2 % count, 10)];
        if count == 4 {
            let mut going = volume(2, 1, 5);
            going["state"] = json!("deleting");
            volumes.push(going);
        }
        reply("listVolumes", page(volumes));
    }
}

/// The name of each app on the map of `count` machines, and where its copies
/// are.
fn app_homes(count: usize) -> Vec<(&'static str, Vec<usize>)> {
    const NAMES: [&str; 12] = [
        "web", "api", "orders", "mailer", "search", "blog", "metrics", "queue", "images", "auth",
        "reports", "docs",
    ];
    let apps = if count < 2 {
        3
    } else {
        (count + 1).min(NAMES.len())
    };
    let homes = NAMES[..apps].iter().enumerate().map(|(index, name)| {
        let copies = 1 + (count / 4).min(9) / (index % 3 + 1);
        let nodes = (0..copies)
            .map(|copy| (index + copy * (index % 4 + 1)) % count)
            .map(|node| if count == 4 { node.max(1) } else { node });
        (*name, nodes.collect())
    });
    homes.collect()
}

/// What the machine `id` among `count` used in the last hour, up to its last
/// numbers. Memory only rises where the machine went away with it full.
fn machine_hour(count: usize, id: &str) -> Value {
    let metrics = machine_metrics(count);
    let mut metrics = metrics.into_iter().find(|of| of["nodeId"] == id).unwrap();
    let Some(latest) = metrics.get("latest").cloned() else {
        return metrics;
    };
    let last = |name: &str| latest[name].as_u64().unwrap();
    let whole = |name: &str| metrics["capacity"][name].as_u64().unwrap();
    let (processor, memory) = (last("cpuMillicores"), last("memoryBytes"));
    let silent = metrics["now"].as_u64().unwrap() - last("at");
    if silent >= 3600 {
        return metrics;
    }
    let points = (3600 - silent) / 10;
    let processor = curve(points, processor, whole("cpuMillicores") / 14, 3);
    let memory: Vec<_> = if silent > 0 {
        let rise = |index: u64| memory / 100 * (38 + index * 62 / (points - 1));
        (0..points).map(rise).collect()
    } else {
        curve(points, memory, whole("memoryBytes") / 40, 8)
    };
    let nothing = vec![0; points as usize];
    metrics["points"] = json!({
        "start": last("at") - (points - 1) * 10, "stepSeconds": 10,
        "cpuMillicores": processor, "memoryBytes": memory,
        "networkReceiveBytesPerSecond": nothing, "networkSendBytesPerSecond": nothing,
    });
    metrics
}

/// What `getServiceMetrics` answers for each app on the machine `id` among
/// `count`. Together they use most of what the machine does. Nobody asks where
/// the machine itself is not measured now.
fn app_uses(count: usize, id: &str) -> Vec<Value> {
    let metrics = machine_metrics(count);
    let Some(at) = metrics.iter().position(|of| of["nodeId"] == id) else {
        return Vec::new();
    };
    if metrics[at]["state"] != "current" {
        return Vec::new();
    }
    let latest = &metrics[at]["latest"];
    let homes = app_homes(count);
    let here = homes.iter().filter(|(_, nodes)| nodes.contains(&at));
    let here: Vec<_> = here.collect();
    let weight = |index: usize| (index as u64 * 3 + 2) % 5 + 1;
    let all: u64 = (0..here.len()).map(weight).sum::<u64>() + 2;
    let each = here.iter().enumerate().map(|(index, (_, nodes))| {
        let copies = nodes.iter().filter(|node| **node == at).count() as u64;
        let part = |amount: &Value| amount.as_u64().unwrap() * weight(index) / all / copies;
        let copies = nodes.iter().enumerate().map(|(replica, node)| {
            json!({ "replica": replica, "nodeId": machine_id(*node), "state": "current",
                    "latest": { "at": latest["at"], "cpuMillicores": part(&latest["cpuMillicores"]),
                                "memoryBytes": part(&latest["memoryBytes"]) } })
        });
        json!({ "now": latest["at"], "copies": copies.collect::<Vec<_>>() })
    });
    each.collect()
}

impl Fixture {
    /// Every read of every screen, `times` over, for Ada Example as an
    /// operator who owns Example Lab. A test that goes through all the
    /// screens needs no more than this.
    pub(crate) fn answer_every_read(&self, times: usize) {
        for _ in 0..times {
            self.answer_empty_history();
            self.api.reply(
                "getServiceLogs",
                FakeResponse::new(200, log_page("sample", false, vec![])),
            );
        }
        let mut apps = shown_apps(true);
        apps["items"][2]["reportedAt"] = json!(1_880);
        apps["items"][2]["reportedBy"] = json!("Lin Example");
        let mut none = no_apps(&["Ada Example"]);
        none["manages"] = json!(true);
        // Example Website of Example Lab shows apps, so an app is there once.
        // The dashboard reads four projects and the panel of a service one of
        // them, at the same time.
        let shows = format!("/{LAB}/projects/{PROJECT}/");
        self.api.reply_by("listShownApps", move |request| {
            let shown = request.path.contains(&shows);
            FakeResponse::new(200, if shown { &apps } else { &none }.clone())
        });
        for _ in 0..times {
            self.answer_operator();
            self.answer_machines();
            self.answer_joining(Value::Null);
            self.answer_node();
            self.answer_owner_reads();
            // The map of the cluster reads each service of each project.
            for index in 0..8 {
                let mut service = api_service_output();
                service["spec"]["name"] = json!(format!("example-api-{index}"));
                self.api
                    .reply("getService", FakeResponse::new(200, service));
            }
            self.answer_project();
            self.answer_settings("listSettings", Some("listSettingChanges"));
            self.answer_vms();
            self.answer_queue(true);
            // These buttons of a tile act without a dialog.
            for operation in ["setAppFavourite", "reportApp", "clearAppReport"] {
                self.api
                    .reply(operation, FakeResponse::new(204, Value::Null));
            }
            self.answer_projects();
            for (operation, body) in [
                ("listRoutes", routes()),
                ("getOrganisation", organisation()),
                ("getSetupAudit", setup_audit()["items"][0].clone()),
                ("getProjectKey", project_keys()["items"][0].clone()),
                ("listDatabases", databases()),
                // Whole, as the API sends them: several screens read them.
                ("listServices", service_resources()),
                ("listServices", service_resources()),
                ("getServiceMetrics", healthy_use()),
                ("listVms", vms()),
                ("listVolumes", json!({ "items": [], "nextCursor": null })),
                ("listSecrets", secrets(3)),
                ("getProjectCanvas", json!({ "places": [] })),
                ("getVm", builder()),
                ("getRoute", web()),
                ("getHostname", hostname()),
                ("getIngressPublication", publication()),
                ("getEphemeral", waiting_request()),
                (
                    "explainEphemeral",
                    json!({ "fits": false, "reason": "ephemeral_quota" }),
                ),
                (
                    "explainPlacement",
                    json!({
                        "decision": { "kind": "blocked", "reason": "insufficient_cpu" },
                        "nodes": [],
                    }),
                ),
            ] {
                self.api.reply(operation, FakeResponse::new(200, body));
            }
        }
    }
}

/// A budget setting with a memory amount that does not divide into GiB.
pub(crate) fn budget_setting() -> Value {
    let mut budget = budgets();
    budget["permanent"]["memoryBytes"] = json!(8_589_934_593_u64);
    json!({
        "key": "example.budgets", "name": "Example budgets",
        "explanation": "How much work a machine can take.",
        "type": "node_budgets", "unit": "none", "levels": ["cluster"],
        "takesEffect": "new_joins", "default": budget, "allowed": "Resource amounts",
        "minimum": null, "maximum": null, "value": budget, "source": "default",
        "limited": false, "chosen": null, "limits": null,
    })
}

/// Two made-up settings, as the API lists them: a number that was chosen,
/// with limits, and addresses that follow our default. The Console knows
/// neither.
pub(crate) fn settings() -> Value {
    json!({
        "version": 7,
        "items": [
            {
                "key": "example.days", "name": "Example time",
                "explanation": "How long an example is kept.",
                "type": "integer", "unit": "days", "levels": ["cluster", "project"],
                "takesEffect": "not_used_yet", "default": 14, "allowed": "1 to 365 days",
                "minimum": 1, "maximum": 365, "value": 30, "source": "cluster",
                "limited": false, "chosen": 30, "limits": { "minimum": null, "maximum": 60 },
            },
            {
                "key": "example.servers", "name": "Example servers",
                "explanation": "The servers of an example.",
                "type": "public_addresses", "unit": "none", "levels": ["cluster"],
                "takesEffect": "new_joins", "default": ["1.1.1.1", "9.9.9.9"],
                "allowed": "1 to 3 different public IPv4 addresses",
                "minimum": null, "maximum": null, "value": ["1.1.1.1", "9.9.9.9"],
                "source": "default", "limited": false, "chosen": null, "limits": null,
            },
        ],
    })
}

/// Ada Example chose 30 days.
pub(crate) fn setting_changes() -> Value {
    json!({
        "items": [{
            "id": "5e000000-0000-4000-8000-000000000001", "key": "example.days",
            "level": "cluster", "nodeId": null,
            "changedBy": { "accountId": ADA, "displayName": "Ada Example" },
            "from": { "value": null, "limits": null },
            "to": { "value": 30, "limits": null }, "changedAt": 1_765_756_800,
        }],
        "nextCursor": null, "watchCursor": null,
    })
}

/// What `getServiceMetrics` answers about a service with no copy that was
/// measured.
pub(crate) fn no_use() -> Value {
    json!({ "now": 1_798_412_345, "copies": [] })
}

/// What one copy used in the last minutes, a value for every ten seconds.
/// Memory is in MiB. `None` is a moment that was not measured.
fn copy_use(replica: u64, node: &str, points: &[Option<(u64, u64)>]) -> Value {
    let processor: Vec<_> = points.iter().map(|one| one.map(|one| one.0)).collect();
    let memory: Vec<_> = points
        .iter()
        .map(|one| one.map(|one| one.1 << 20))
        .collect();
    let nothing = vec![0; points.len()];
    let last = points.len() - 1;
    let end = 1_798_412_340;
    json!({
        "replica": replica, "nodeId": node, "state": "current",
        "latest": { "at": end, "cpuMillicores": processor[last], "memoryBytes": memory[last],
                    "networkReceiveBytesPerSecond": 0, "networkSendBytesPerSecond": 0 },
        "points": { "start": end - last as u64 * 10, "stepSeconds": 10,
                    "cpuMillicores": processor, "memoryBytes": memory,
                    "networkReceiveBytesPerSecond": nothing, "networkSendBytesPerSecond": nothing },
    })
}

/// A made-up curve of `count` points around `middle`, which ends there.
fn curve(count: u64, middle: u64, swing: u64, seed: u64) -> Vec<u64> {
    let wave = |index: u64| {
        let back = (count - 1 - index) as f64;
        let seed = seed as f64;
        let long = (back / (17. + seed)).sin() * 0.7;
        let short = (back / (3.1 + seed / 7.)).sin() * (back / 11.).sin() * 0.6;
        (middle as f64 + swing as f64 * (long + short)).max(0.) as u64
    };
    (0..count).map(wave).collect()
}

fn both(processor: Vec<u64>, memory: Vec<u64>) -> Vec<Option<(u64, u64)>> {
    processor.into_iter().zip(memory).map(Some).collect()
}

/// What the copies of [`healthy_service`] used. The numbers of copy 0 have a
/// gap, and copy 2 started 20 minutes ago.
pub(crate) fn healthy_use() -> Value {
    let mut first = both(curve(360, 190, 60, 1), curve(360, 210, 12, 4));
    first[200..215].fill(None);
    let second = both(curve(360, 140, 50, 3), curve(360, 236, 9, 2));
    let third = both(curve(120, 90, 40, 5), curve(120, 180, 8, 1));
    json!({ "now": 1_798_412_345, "copies": [
        copy_use(0, NODE_ONE, &first),
        copy_use(1, NODE_TWO, &second),
        copy_use(2, NODE_ONE, &third),
    ] })
}

/// One copy that fills its memory, for a service with one copy or several.
pub(crate) fn full_use() -> Value {
    let memory = (0..360).map(|index| 190 + index * 7 / 9).collect();
    let copy = both(curve(360, 210, 80, 2), memory);
    json!({ "now": 1_798_412_345, "copies": [copy_use(0, NODE_ONE, &copy)] })
}

/// The copy of [`full_use`], which ended a few minutes ago.
pub(crate) fn ended_use() -> Value {
    let mut used = full_use();
    used["now"] = json!(1_798_412_645);
    let copy = &mut used["copies"][0];
    copy["state"] = json!("outdated");
    copy["reason"] = json!("not_running");
    copy["message"] = json!(ENDED);
    used
}

/// What the installation says of a copy that ended.
pub(crate) const ENDED: &str = "This copy has not been measured lately, so it probably does not run. These are its last numbers.";

/// A copy that started a minute ago, and one on a machine that does not
/// measure.
pub(crate) fn first_use() -> Value {
    let copy = both(vec![480, 310, 120, 60, 45], vec![40, 96, 120, 124, 125]);
    json!({ "now": 1_798_412_345, "copies": [
        copy_use(0, NODE_ONE, &copy),
        { "replica": 1, "nodeId": NODE_TWO, "state": "none", "reason": "not_measured", "message": NOT_MEASURED },
    ] })
}

/// What the installation says of a machine that does not measure.
pub(crate) const NOT_MEASURED: &str = "This machine runs an older version of Canaveral that does not measure use. Update it to see numbers.";

/// The apps of [`shown_apps`] that have no public address or do not work.
pub(crate) const BOARD: &str = "2c000000-0000-4000-8000-000000000011";
pub(crate) const STOCK: &str = "2c000000-0000-4000-8000-000000000012";

/// Ben Example, who is only a member of Example Lab.
pub(crate) fn member() -> Value {
    json!({
        "account": {
            "id": "0b7d6c1e-0000-4000-8000-000000000002", "createdAt": 1_765_756_800,
            "version": 1, "displayName": "Ben Example", "operator": false,
        },
        "memberships": [
            { "id": "6a1b2c3d-0000-4000-8000-000000000009", "createdAt": 1_765_756_800,
              "version": 1, "organisationId": LAB,
              "accountId": "0b7d6c1e-0000-4000-8000-000000000002",
              "displayName": "Ben Example", "role": "member" },
        ],
    })
}

/// Example Lab alone, as `listOrganisations` answers Ben Example.
pub(crate) fn member_organisations() -> Value {
    let mut organisations = organisations();
    organisations["items"].as_array_mut().unwrap().truncate(1);
    organisations
}

/// An app that opens the port of its service, as `listShownApps` lists it.
pub(crate) fn app(id: &str, name: &str, state: &str) -> Value {
    json!({
        "id": id, "name": name, "icon": "app", "description": "Made up for the tests.",
        "state": state, "since": null, "url": null, "favourite": false, "reportedAt": null,
    })
}

/// The apps of Example Website, one in each state, for a member or for one of
/// its admins.
pub(crate) fn shown_apps(manages: bool) -> Value {
    let described = |mut app: Value, icon: &str, description: &str| {
        app["icon"] = json!(icon);
        app["description"] = json!(description);
        if manages {
            app["opens"] = json!({ "kind": "port", "port": "http" });
        }
        app
    };
    let mut lunch = described(
        app(SERVICE, "Lunch list", "works"),
        "checklist",
        "Say what you want to eat today, before eleven.",
    );
    lunch["url"] = json!("https://lunch.example");
    lunch["favourite"] = json!(true);
    if manages {
        lunch["opens"] = json!({ "kind": "address", "routeId": WEB });
    }
    let board = described(
        app(BOARD, "Board games", "works"),
        "game",
        "Which games there are, and who borrowed one.",
    );
    let mut stock = described(
        app(STOCK, "Stock", "broken"),
        "shop",
        "What is still in the cupboard.",
    );
    stock["since"] = json!(1_100);
    let photos = described(
        app(
            "2c000000-0000-4000-8000-000000000013",
            "Holiday photos",
            "updating",
        ),
        "camera",
        "Everyone's pictures of the last trip.",
    );
    json!({
        "items": [lunch, board, stock, photos], "manages": manages,
        "admins": ["Ada Example"], "clock": 2_000,
    })
}

/// A project that shows one privately opened app.
pub(crate) fn private_apps() -> Value {
    let mut apps = shown_apps(false);
    let mut board = apps["items"][1].clone();
    board["port"] = json!("web");
    apps["items"] = json!([board]);
    apps
}

/// The apps of Example Docs, for a member.
pub(crate) fn other_apps() -> Value {
    json!({
        "items": [app("2c000000-0000-4000-8000-000000000014", "Time sheet", "starting")],
        "manages": false, "admins": ["Lin Example"], "clock": 2_000,
    })
}

/// A project that shows no app to its members, with the names of its admins.
pub(crate) fn no_apps(admins: &[&str]) -> Value {
    json!({ "items": [], "manages": false, "admins": admins, "clock": 2_000 })
}

impl Fixture {
    /// The API knows Ben Example, and answers one read of the dashboard with
    /// the apps of Example Website and of Example Docs.
    pub(crate) fn answer_member(&self, apps: [Value; 2]) {
        self.api.reply("getMe", FakeResponse::new(200, member()));
        self.answer_apps(apps);
    }

    /// Someone who does not choose what members see: the panel of a service
    /// then says nothing about it.
    pub(crate) fn answer_empty_history(&self) {
        self.api.reply(
            "listServiceVersions",
            FakeResponse::new(
                200,
                json!({
                    "generation": 3, "wasReady": false, "versions": [],
                }),
            ),
        );
    }

    pub(crate) fn answer_no_choice(&self) {
        self.answer_empty_history();
        // A refusal is asked for again each time that its part opens.
        self.api
            .reply_by("listShownApps", |_| FakeResponse::problem(403, "forbidden"));
    }

    /// One read of the dashboard by Ben Example.
    pub(crate) fn answer_apps(&self, apps: [Value; 2]) {
        self.api.reply(
            "listOrganisations",
            FakeResponse::new(200, member_organisations()),
        );
        self.answer_projects();
        for apps in apps {
            self.api
                .reply("listShownApps", FakeResponse::new(200, apps));
        }
    }
}

pub(crate) fn log_line(at: u64, container: &str, stream: &str, text: &str) -> Value {
    json!({ "atMillis": at, "container": container, "stream": stream, "text": text, "partial": false })
}

pub(crate) fn log_run(number: u64, lines: Vec<Value>) -> Value {
    json!({
        "id": format!("29000000-0000-4000-8000-{number:012}"),
        "state": "running",
        "lines": lines,
    })
}

pub(crate) fn log_page(cursor: &str, more: bool, replicas: Vec<Value>) -> Value {
    json!({ "cursor": cursor, "more": more, "replicas": replicas })
}

pub(crate) fn log_copy(copy: u64, machine: &str, state: &str, runs: Vec<Value>) -> Value {
    json!({ "replica": copy, "nodeId": machine, "state": state, "runs": runs, "dropped": false })
}

pub(crate) fn sample_logs() -> Value {
    let at = 1_798_500_000_000;
    let long = format!(
        "GET /status returned 200. Request details include {}.",
        "abcdefghijklmnopqrstuvwxyz0123456789".repeat(4)
    );
    let second = log_copy(1, NODE_TWO, "host_unreachable", vec![]);
    log_page(
        "sample",
        false,
        vec![
            log_copy(
                0,
                NODE_ONE,
                "available",
                vec![
                    log_run(
                        1,
                        vec![
                            log_line(at, "web", "stdout", "Listening on port 8080"),
                            log_line(
                                at + 3500,
                                "web",
                                "stderr",
                                "The upstream connection closed. Retrying.",
                            ),
                        ],
                    ),
                    log_run(
                        2,
                        vec![
                            log_line(at + 4000, "web", "stdout", "Listening on port 8080"),
                            log_line(at + 9900, "proxy", "stdout", &long),
                        ],
                    ),
                ],
            ),
            second,
            log_copy(
                2,
                NODE_ONE,
                "available",
                vec![log_run(
                    3,
                    vec![log_line(
                        at + 11_000,
                        "web",
                        "stdout",
                        "Health check passed",
                    )],
                )],
            ),
        ],
    )
}

pub(crate) fn sample_log_pages() -> [Value; 2] {
    let mut first = sample_logs();
    let long = first["replicas"][0]["runs"][1]["lines"]
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap();
    first["replicas"][1] = log_copy(1, NODE_TWO, "available", vec![]);
    let mut next = first.clone();
    first["more"] = true.into();
    next["cursor"] = "next".into();
    next["replicas"][0]["runs"] = json!([log_run(
        2,
        vec![
            long,
            log_line(1_798_500_012_000, "web", "stdout", "Request complete"),
            log_line(1_798_500_013_000, "web", "stdout", "Connection released"),
        ],
    )]);
    next["replicas"][0]["dropped"] = true.into();
    next["replicas"][2]["runs"] = json!([]);
    [first, next]
}

pub(crate) fn offline_logs() -> Value {
    log_page(
        "offline",
        false,
        vec![
            log_copy(0, NODE_ONE, "no_output", vec![]),
            log_copy(1, NODE_TWO, "host_unreachable", vec![]),
            log_copy(2, NODE_ONE, "output_busy", vec![]),
        ],
    )
}
