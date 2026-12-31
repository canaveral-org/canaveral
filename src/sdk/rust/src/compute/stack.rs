//! Stack files against a project: read what runs, plan, and carry a plan out.
//!
//! A release keeps the service changes and their progress. Other changes
//! resume from the resources and their stack managers.

use crate::{
    ApiResponse, Body, Call, CanaveralClient, Error, ErrorCode, InvalidResponseError, ListOptions,
    ListStackReleasesOptions, UncertainReason, collect_pages,
};
pub use canaveral_stack::*;
use serde_json::{Value, json};
use std::{fmt, time::Duration};
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;

/// How long a change waits for hosts to let go of what it needs.
const PATIENCE: Duration = Duration::from_secs(120);
const PAUSE: Duration = Duration::from_secs(1);

/// A project as it was when it was read.
#[derive(Clone, Debug)]
pub struct StackProject {
    client: CanaveralClient,
    organisation: Uuid,
    project: Uuid,
    pub live: Live,
    pub support: Support,
    releases: bool,
}

/// One change that a run made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Done {
    pub action: Action,
    pub item: Item,
    pub id: Uuid,
    /// The resource as the API answered, when available. Null after a removal.
    pub resource: Value,
}

/// A release step has committed, control is waiting, or the watch is reconnecting.
#[derive(Clone, Copy, Debug)]
pub enum ReleaseEvent<'a> {
    Step(&'a Value),
    Waiting(&'a Value),
    Reconnecting { number: u64 },
}

/// Services whose placement is blocked or lacks a host capacity report.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReleaseCapacity {
    pub room_risks: Vec<String>,
    pub room_unknown: Vec<String>,
}

/// Why a run stopped. Everything before `item` is done, and the next run
/// continues there.
#[derive(Clone, Debug)]
pub struct ApplyError {
    pub item: Item,
    pub cause: ApplyFailure,
    /// The stack may have let go of the resource without deleting it.
    pub released: Option<Finish>,
    /// The service may be stopped now, by this run or by one before it. The
    /// next run that gets through starts it.
    pub stopped: bool,
}

/// How to finish a removal after the stack let go of the resource.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Finish {
    /// The next run does it when the name is in [`Choices::remove`] or
    /// [`Choices::delete_volumes`].
    ByName,
    /// The stack had adopted it, so the next run does not know it. Delete it
    /// by this ID.
    ById(Uuid),
}

/// What a step that failed can leave behind.
#[derive(Default)]
struct Left {
    released: bool,
    stopped: bool,
}

#[derive(Clone, Debug)]
pub enum ApplyFailure {
    /// The plan has blockers, or was made for another file.
    Refused,
    /// Somebody changed the resource after the plan was made.
    Changed,
    /// It could not change for two minutes, because hosts still use it.
    StillInUse,
    /// The release stopped on this service.
    ReleaseStopped {
        number: u64,
        reason: String,
    },
    Api(Error),
}

impl fmt::Display for ApplyError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Item { kind, name } = &self.item;
        write!(out, "{kind} {name:?}: ")?;
        match &self.cause {
            ApplyFailure::Refused => out.write_str("the plan cannot be carried out"),
            ApplyFailure::Changed => out.write_str("it was changed after the plan was made"),
            ApplyFailure::StillInUse => out.write_str("a host still uses it"),
            ApplyFailure::ReleaseStopped { number, reason } => {
                write!(out, "release {number} stopped ({reason})")
            }
            ApplyFailure::Api(error) => error.fmt(out),
        }
    }
}

impl std::error::Error for ApplyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            ApplyFailure::Api(error) => Some(error),
            _ => None,
        }
    }
}

impl From<Error> for ApplyFailure {
    fn from(error: Error) -> Self {
        Self::Api(error)
    }
}

impl CanaveralClient {
    /// Read a project to compare stack files with it.
    pub async fn stack_project(
        &self,
        organisation: Uuid,
        project: Uuid,
    ) -> Result<StackProject, Error> {
        let contract = self.get_open_api().untyped().send().await?;
        let support = Support::of(contract.json());
        let releases = contract.json()["paths"]["/organisations/{organisationId}/projects/{projectId}/stack-releases"]
            ["post"]["operationId"]
            == "installStackRelease";
        let mut live = self.stack_live(organisation, project, support).await?;
        for route in &mut live.routes {
            route.published = self
                .is_published(organisation, project, route.id, &route.spec)
                .await?;
        }
        Ok(StackProject {
            client: self.clone(),
            organisation,
            project,
            live,
            support,
            releases,
        })
    }

    /// Whether a route holds a port or a hostname of a node. The lists of the
    /// API leave this out, and such a route refuses changes.
    async fn is_published(
        &self,
        organisation: Uuid,
        project: Uuid,
        id: Uuid,
        spec: &Result<Route, String>,
    ) -> Result<bool, Error> {
        let listener = spec.as_ref().map(|route| &route.listener);
        let port = self.get_ingress_publication(organisation, project, id);
        let hostname = self.get_hostname(organisation, project, id);
        let mut calls = Vec::new();
        if !matches!(listener, Ok(Listener::Https(_))) {
            calls.push((port.untyped(), "inert"));
        }
        if !matches!(listener, Ok(Listener::Tcp(_))) {
            calls.push((hostname.untyped(), "released"));
        }
        for (call, free) in calls {
            match call.send().await {
                Ok(response) if response.json()["state"] == free => {}
                Ok(_) => return Ok(true),
                // It has none, or the route is gone since it was listed.
                Err(Error::Api(error)) if error.problem.code == ErrorCode::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    async fn stack_live(
        &self,
        organisation: Uuid,
        project: Uuid,
        support: Support,
    ) -> Result<Live, Error> {
        let page = |cursor| ListOptions {
            cursor,
            limit: None,
        };
        let client = self.clone();
        let volumes =
            collect_pages(move |cursor| client.list_volumes(organisation, project, page(cursor)));
        let client = self.clone();
        let services =
            collect_pages(move |cursor| client.list_services(organisation, project, page(cursor)));
        let client = self.clone();
        let routes =
            collect_pages(move |cursor| client.list_routes(organisation, project, page(cursor)));
        // The resources that others refer to come last, so that a reference
        // to something new is found.
        let (routes, services, volumes) = (routes.await?, services.await?, volumes.await?);
        let secrets = match support.secrets {
            true => self.secret_names(organisation, project).await?,
            false => None,
        };
        Live::from_api(
            &volumes.items,
            &services.items,
            &routes.items,
            secrets.as_deref(),
        )
        .ok_or(Error::InvalidResponse(InvalidResponseError {
            status: 200,
            retry_after: None,
        }))
    }

    /// `None` when the API says that the caller may not see them. Somebody
    /// who may read the rest can still plan a stack without secrets.
    async fn secret_names(
        &self,
        organisation: Uuid,
        project: Uuid,
    ) -> Result<Option<Vec<Value>>, Error> {
        let client = self.clone();
        let secrets = collect_pages(move |cursor| {
            let page = ListOptions {
                cursor,
                limit: None,
            };
            client.list_secrets(organisation, project, page)
        });
        match secrets.await {
            Ok(secrets) => Ok(Some(secrets.items)),
            Err(Error::Api(error))
                if matches!(
                    error.problem.code,
                    ErrorCode::Forbidden | ErrorCode::NotFound
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

impl StackProject {
    /// Whether this installation supports recorded stack releases.
    pub fn supports_releases(&self) -> bool {
        self.releases
    }

    /// What it takes to make the project match `file`.
    pub fn plan(&self, file: &File, choices: &Choices) -> Plan {
        canaveral_stack::plan(file, self.project, &self.live, self.support, choices)
    }

    /// A retry still uses the choices it originally made. A removal that
    /// finished before the retry no longer has a row in the project.
    pub async fn plan_apply(&self, file: &File, choices: &Choices) -> Result<Plan, Error> {
        let mut plan = self.plan(file, choices);
        if self.releases
            && plan
                .blockers
                .iter()
                .any(|blocker| blocker.reason == Reason::NothingToChoose)
        {
            let releases = self
                .client
                .stack_releases(self.organisation, self.project, &plan.stack)
                .await?;
            if same_intent(&releases[0], file, plan.stack_id, choices) {
                plan.blockers
                    .retain(|blocker| blocker.reason != Reason::NothingToChoose);
                if plan.blockers.is_empty() {
                    plan.state = if plan.steps.is_empty() {
                        State::Matches
                    } else {
                        State::Ready
                    };
                }
            }
        }
        Ok(plan)
    }

    /// Carry out a plan that [`StackProject::plan`] made for `file`. `done` is
    /// called after every change.
    pub async fn apply(
        &self,
        file: &File,
        plan: &Plan,
        mut done: impl FnMut(&Done),
    ) -> Result<(), ApplyError> {
        let mut run = self.run(file, plan)?;
        for step in &plan.steps {
            done(&run.step(step).await?);
        }
        Ok(())
    }

    fn run<'a>(&'a self, file: &'a File, plan: &'a Plan) -> Result<Run<'a>, ApplyError> {
        let run = Run {
            on: self,
            file,
            plan,
            ids: Ids::of(self.project, &file.stack, &self.live),
        };
        if !plan.ready() || plan.stack != file.stack.name {
            let blocker = plan.blockers.first();
            return Err(ApplyError {
                item: Item {
                    kind: blocker.map_or(Kind::Service, |blocker| blocker.kind),
                    name: blocker.map_or(plan.stack.clone(), |blocker| blocker.name.clone()),
                },
                cause: ApplyFailure::Refused,
                released: None,
                stopped: false,
            });
        }
        Ok(run)
    }

    /// Ask control whether a new or updated service would currently wait for room.
    pub async fn release_capacity(
        &self,
        file: &File,
        plan: &Plan,
        choices: &Choices,
    ) -> Result<ReleaseCapacity, ApplyError> {
        if !self.releases
            || !plan.ready()
            || !plan.steps.iter().any(|step| {
                step.kind == Kind::Service
                    && (step.action == Action::Create
                        || step.action == Action::Update
                            && (step.stops || !step.changes.is_empty() || step.replaces.is_some()))
            })
        {
            return Ok(ReleaseCapacity::default());
        }
        let mut run = self.run(file, plan)?;
        let preview = run.submit_release(choices, true).await?;
        serde_json::from_value(preview)
            .map_err(|_| release_error(&plan.stack, invalid_release().into()))
    }

    /// Carry out a stack file using releases when the server supports them.
    pub async fn apply_release(
        &self,
        file: &File,
        plan: &Plan,
        choices: &Choices,
        done: impl FnMut(&Done),
    ) -> Result<Option<Value>, ApplyError> {
        self.apply_release_watching(file, plan, choices, done, |_| {})
            .await
    }

    /// Submit the release once and report steps as control commits them.
    pub async fn apply_release_watching(
        &self,
        file: &File,
        plan: &Plan,
        choices: &Choices,
        mut done: impl FnMut(&Done),
        progress: impl FnMut(ReleaseEvent<'_>),
    ) -> Result<Option<Value>, ApplyError> {
        if !self.releases {
            return self.apply(file, plan, done).await.map(|()| None);
        }
        let mut run = self.run(file, plan)?;
        let releases = self
            .client
            .stack_releases(self.organisation, self.project, &plan.stack)
            .await
            .map_err(|error| release_error(&plan.stack, error.into()))?;
        let release = if same_intent(&releases[0], file, plan.stack_id, choices) {
            releases[0].clone()
        } else {
            run.submit_release(choices, false).await?
        };
        if release.is_null() {
            return Ok(None);
        }
        let release = self
            .client
            .follow_release(
                self.organisation,
                self.project,
                &plan.stack,
                release,
                progress,
            )
            .await
            .map_err(|error| release_error(&plan.stack, error.into()))?;
        if let Some(error) = stopped_release(&release) {
            return Err(error);
        }
        run.report_resources(&release, &mut done).await;
        Ok(Some(release))
    }
}

fn service_order(file: &File) -> Vec<&String> {
    let mut names: Vec<_> = file.stack.services.keys().collect();
    names.sort_by_key(|name| file.line(&format!("services.{name}")));
    names
}

fn release_intent(file: &File, stack: Uuid, choices: &Choices) -> Uuid {
    let names = service_order(file);
    let wanted = format!("{:?}{names:?}{choices:?}", file.stack);
    Uuid::new_v5(&stack, wanted.as_bytes())
}

fn same_intent(release: &Value, file: &File, stack: Uuid, choices: &Choices) -> bool {
    release["result"]["state"] == "installing"
        && release["intent"] == json!(release_intent(file, stack, choices))
}

fn release_error(name: &str, cause: ApplyFailure) -> ApplyError {
    ApplyError {
        item: Item {
            kind: Kind::Service,
            name: name.to_owned(),
        },
        cause,
        released: None,
        stopped: false,
    }
}

fn stopped_release(release: &Value) -> Option<ApplyError> {
    let result = &release["result"];
    let number = release["number"].as_u64().unwrap_or_default();
    let reason = match result["state"].as_str()? {
        "replaced" => format!(
            "replaced by {} with release {}",
            result["by"]["displayName"]
                .as_str()
                .or_else(|| result["by"]["keyId"].as_str())
                .unwrap_or("another installer"),
            result["number"],
        ),
        "stopped" => {
            let code = result["reason"].as_str().unwrap_or("unknown");
            let mut reason = match code {
                "permanent_management_conflict" => "the service changed after the plan was made; review it and use --overwrite to replace the change".to_owned(),
                "release_no_progress" => "no progress for ten minutes".to_owned(),
                "release_no_room" => "no room for the next copy after ten minutes".to_owned(),
                _ => code.to_owned(),
            };
            if matches!(code, "release_no_progress" | "release_no_room") {
                let waiting = match release["pending"]["reason"].as_str() {
                    Some("starting_step") => "control to start the next step",
                    Some("stopping_copies") => "the previous copies to stop",
                    Some("moving_volume") => "the previous writer to release its volume",
                    Some("pulling_images") => "the container images to download",
                    Some("starting_copy") => "the next copy to start",
                    Some("readiness") => "copies to stay healthy",
                    Some("extra_capacity") => "room for the next copy",
                    Some("executor_capacity") => "a free host executor place",
                    Some("executor_slot_held") => "the host to release the earlier execution",
                    Some("removal") => "removal to finish",
                    Some("restoring") => "the earlier settings to be restored",
                    _ => "",
                };
                if !waiting.is_empty() {
                    reason.push_str(" while waiting for ");
                    reason.push_str(waiting);
                }
            }
            if let Some(error) = result["recoveryError"].as_str() {
                reason.push_str(&format!(
                    ". Restoring the earlier settings failed ({error})"
                ));
            }
            let steps = release["steps"].as_array().into_iter().flatten();
            let services = release["services"].as_array().into_iter().flatten();
            for member in services {
                let Some(name) = member["name"].as_str() else {
                    continue;
                };
                let action = steps
                    .clone()
                    .rev()
                    .find(|step| {
                        step["service"] == name
                            && matches!(step["action"].as_str(), Some("installed" | "restored"))
                    })
                    .and_then(|step| step["action"].as_str());
                let status = match action {
                    Some("installed") => "updated",
                    Some("restored") => "restored",
                    _ if name == result["service"] => "stopped",
                    _ => "untouched",
                };
                reason.push_str(&format!("; {name}: {status}"));
            }
            reason
        }
        _ => return None,
    };
    Some(release_error(
        result["service"]
            .as_str()
            .or_else(|| release["stack"].as_str())
            .unwrap_or_default(),
        ApplyFailure::ReleaseStopped { number, reason },
    ))
}

impl CanaveralClient {
    pub async fn stack_releases(
        &self,
        organisation: Uuid,
        project: Uuid,
        name: &str,
    ) -> Result<Value, Error> {
        let response = self
            .list_stack_releases(
                organisation,
                project,
                ListStackReleasesOptions {
                    name: name.to_owned(),
                },
            )
            .untyped()
            .send()
            .await?
            .data;
        if response.is_array() {
            Ok(response)
        } else {
            Err(invalid_release())
        }
    }

    pub async fn rollback_stack(
        &self,
        organisation: Uuid,
        project: Uuid,
        name: &str,
        to: Option<u64>,
        remove: bool,
    ) -> Result<Value, ApplyError> {
        self.rollback_stack_watching(organisation, project, name, to, remove, false, |_| {})
            .await
    }

    pub async fn preview_stack_rollback(
        &self,
        organisation: Uuid,
        project: Uuid,
        name: &str,
        to: Option<u64>,
        remove: bool,
    ) -> Result<Value, ApplyError> {
        self.release_step(
            organisation,
            project,
            name,
            json!({"kind": "roll_back", "remove": remove, "to": to, "preview": true}),
        )
        .await
        .map_err(|error| release_error(name, error.into()))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "every argument is a separate fact"
    )]
    pub async fn rollback_stack_watching(
        &self,
        organisation: Uuid,
        project: Uuid,
        name: &str,
        to: Option<u64>,
        remove: bool,
        confirm: bool,
        progress: impl FnMut(ReleaseEvent<'_>),
    ) -> Result<Value, ApplyError> {
        let mut action = json!({"kind": "roll_back", "remove": remove, "confirm": confirm});
        if let Some(to) = to {
            action["to"] = json!(to);
        }
        let release = self
            .release_step(organisation, project, name, action)
            .await
            .map_err(|error| release_error(name, error.into()))?;
        let release = self
            .follow_release(organisation, project, name, release, progress)
            .await
            .map_err(|error| release_error(name, error.into()))?;
        if let Some(error) = stopped_release(&release) {
            return Err(error);
        }
        Ok(release)
    }

    async fn release_step(
        &self,
        organisation: Uuid,
        project: Uuid,
        name: &str,
        action: Value,
    ) -> Result<Value, Error> {
        Ok(self
            .install_stack_release(
                organisation,
                project,
                Body::raw(json!({"name": name, "action": action})),
            )
            .untyped()
            .send()
            .await?
            .data)
    }

    /// Continue watching a release by number, including after a client restart.
    pub async fn watch_stack_release(
        &self,
        organisation: Uuid,
        project: Uuid,
        name: &str,
        number: u64,
        progress: impl FnMut(ReleaseEvent<'_>),
    ) -> Result<Value, ApplyError> {
        let start = json!({"number": number, "result": {"state": "installing"}});
        let release = self
            .follow_release(organisation, project, name, start, progress)
            .await
            .map_err(|error| release_error(name, error.into()))?;
        if let Some(error) = stopped_release(&release) {
            return Err(error);
        }
        Ok(release)
    }

    async fn follow_release(
        &self,
        organisation: Uuid,
        project: Uuid,
        name: &str,
        mut release: Value,
        mut progress: impl FnMut(ReleaseEvent<'_>),
    ) -> Result<Value, Error> {
        let number = release["number"].as_u64().ok_or_else(invalid_release)?;
        let mut seen = 0;
        let mut pending = Value::Null;
        let mut pending_since = None;
        let mut disconnected = None;
        let mut announced = false;
        loop {
            let steps = release["steps"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            for step in steps.iter().skip(seen) {
                progress(ReleaseEvent::Step(step));
            }
            seen = steps.len();
            match release["result"]["state"].as_str() {
                Some("installed" | "stopped" | "replaced") => return Ok(release),
                Some("installing") => {}
                _ => return Err(invalid_release()),
            }
            if pending != release["pending"] {
                pending = release["pending"].clone();
                pending_since = (!pending.is_null()).then(Instant::now);
            }
            if pending_since.is_some_and(|since| since.elapsed() >= Duration::from_secs(5)) {
                progress(ReleaseEvent::Waiting(&pending));
                pending_since = None;
            }
            loop {
                match self.stack_releases(organisation, project, name).await {
                    Ok(listed) => {
                        let found = listed.as_array().and_then(|items| {
                            items
                                .iter()
                                .find(|item| item["number"].as_u64() == Some(number))
                        });
                        release = found.cloned().ok_or(Error::InvalidRequest {
                            reason: "the release is no longer in this stack's history",
                        })?;
                        disconnected = None;
                        announced = false;
                        break;
                    }
                    Err(error) if error.is_transient() && error.certificate_problem().is_none() => {
                        let since = disconnected.get_or_insert_with(Instant::now);
                        if !announced && since.elapsed() >= Duration::from_secs(5) {
                            progress(ReleaseEvent::Reconnecting { number });
                            announced = true;
                        }
                        sleep(error.retry_after().unwrap_or(PAUSE).max(PAUSE)).await;
                    }
                    Err(error) => return Err(error),
                }
            }
            if release["result"]["state"] == "installing"
                && release["steps"].as_array().map_or(0, Vec::len) == seen
            {
                sleep(PAUSE).await;
            }
        }
    }
}

fn invalid_release() -> Error {
    Error::InvalidResponse(InvalidResponseError {
        status: 200,
        retry_after: None,
    })
}

/// Whether a change is known not to have been made.
fn refused(cause: &ApplyFailure) -> bool {
    !matches!(cause, ApplyFailure::Api(error) if !matches!(error, Error::Api(_)))
}

fn item(step: &Step) -> Item {
    Item {
        kind: step.kind,
        name: step.name.clone(),
    }
}

struct Run<'a> {
    on: &'a StackProject,
    file: &'a File,
    plan: &'a Plan,
    ids: Ids,
}

/// Each kind of resource has operations of its own.
macro_rules! of_kind {
    ($run:expr, $kind:expr, $volume:ident, $service:ident, $route:ident,
     ($($argument:expr),* $(,)?)) => {{
        let StackProject { client, organisation, project, .. } = $run.on;
        let (organisation, project) = (*organisation, *project);
        match $kind {
            Kind::Volume => client.$volume(organisation, project, $($argument),*).untyped(),
            Kind::Service => client.$service(organisation, project, $($argument),*).untyped(),
            Kind::Route => client.$route(organisation, project, $($argument),*).untyped(),
        }
    }};
}

/// Whom a resource is managed by, as far as this run knows.
struct Held {
    id: Uuid,
    version: u64,
    manager: Manager,
    drift: Option<Manager>,
    /// This run stopped it, to change it.
    stopped: bool,
}

impl Run<'_> {
    async fn step(&mut self, step: &Step) -> Result<Done, ApplyError> {
        let mut left = Left::default();
        let result = match step.action {
            Action::Create => self.create(step).await,
            Action::Update => self.update(step, &mut left).await,
            Action::Remove => self.remove(step, &mut left.released).await,
        };
        result.map_err(|cause| ApplyError {
            item: item(step),
            cause,
            released: step.id.filter(|_| left.released).map(|id| {
                if made_as(self.plan.stack_id, step.kind, &step.name, id) {
                    Finish::ByName
                } else {
                    Finish::ById(id)
                }
            }),
            stopped: left.stopped,
        })
    }

    fn owns(&self, step: &Step) -> bool {
        self.on
            .live
            .services
            .iter()
            .any(|row| Some(row.id) == step.id && row.manager == Manager::Stack(self.plan.stack_id))
    }

    async fn submit_release(
        &mut self,
        choices: &Choices,
        preview: bool,
    ) -> Result<Value, ApplyError> {
        match self.begin_release(choices, false, preview).await {
            Err(ApplyError {
                cause: ApplyFailure::Api(ref error),
                ..
            }) if error.code() == Some(&ErrorCode::AlreadyExists) => {
                self.begin_release(choices, true, preview).await
            }
            result => result,
        }
    }

    async fn begin_release(
        &mut self,
        choices: &Choices,
        retry_ids: bool,
        preview: bool,
    ) -> Result<Value, ApplyError> {
        let names = service_order(self.file);
        let intent = release_intent(self.file, self.plan.stack_id, choices);
        let mut created = std::collections::BTreeMap::new();
        for step in self
            .plan
            .steps
            .iter()
            .filter(|step| step.action == Action::Create)
        {
            let item = item(step);
            let id = if retry_ids {
                Uuid::new_v4()
            } else {
                resource_id(self.plan.stack_id, item.kind, &item.name, 0)
            };
            self.ids.add(&item, id);
            created.insert(item, id);
        }
        let mut resources = Vec::new();
        for step in self.plan.steps.iter().filter(|step| {
            step.kind != Kind::Service || step.action == Action::Remove && !self.owns(step)
        }) {
            let item = item(step);
            let id = step
                .id
                .or_else(|| created.get(&item).copied())
                .ok_or_else(|| release_error(&step.name, ApplyFailure::Refused))?;
            resources.push(self.resource_step(step, id)?);
        }
        let mut targets = Vec::new();
        for name in names {
            let item = Item {
                kind: Kind::Service,
                name: name.clone(),
            };
            let mut body = create_body(&self.file.stack, self.plan.stack_id, &item, &self.ids)
                .ok_or_else(|| release_error(name, ApplyFailure::Refused))?;
            let id = self
                .ids
                .services
                .get(name)
                .copied()
                .unwrap_or_else(|| resource_id(self.plan.stack_id, Kind::Service, name, 0));
            let changed = self.plan.steps.iter().any(|step| {
                step.kind == Kind::Service
                    && &step.name == name
                    && (step.action == Action::Create
                        || !step.changes.is_empty()
                        || step.replaces.is_some())
            });
            let spec = if !changed && self.ids.services.contains_key(name) {
                self.on
                    .client
                    .get_service(
                        self.on.organisation,
                        self.on.project,
                        id,
                        Default::default(),
                    )
                    .untyped()
                    .send()
                    .await
                    .map_err(|error| release_error(name, error.into()))?
                    .data["spec"]
                    .take()
            } else {
                body["spec"].take()
            };
            targets.push(
                json!({"service": id, "adopt": choices.take_over.contains(&item), "overwrite": choices.overwrite.contains(&item), "spec": spec}),
            );
        }
        let removals: Vec<_> = self
            .plan
            .steps
            .iter()
            .filter(|step| {
                step.kind == Kind::Service && step.action == Action::Remove && self.owns(step)
            })
            .map(|step| &step.name)
            .collect();
        self.on
            .client
            .release_step(
                self.on.organisation,
                self.on.project,
                &self.plan.stack,
                json!({
                    "kind": "apply", "intent": intent, "services": targets, "removals": removals, "resources": resources, "confirm": self.plan.interrupts(), "preview": preview,
                }),
            )
            .await
            .map_err(|error| release_error(&self.plan.stack, error.into()))
    }

    fn resource_step(&self, step: &Step, id: Uuid) -> Result<Value, ApplyError> {
        let project = json!({"organisationId": self.on.organisation, "projectId": self.on.project});
        let permanent = step.kind != Kind::Volume;
        let collection = if permanent {
            json!({"kind": "permanent", "project": project, "resourceKind": step.kind})
        } else {
            json!({"kind": "volumes", "project": project})
        };
        let object = json!({"collection": collection, "id": id});
        let item = item(step);
        let manager = json!({"kind": "stack", "id": self.plan.stack_id});
        let manage = if permanent {
            "manage_permanent"
        } else {
            "manage_volume"
        };
        let mut operations = Vec::new();
        match step.action {
            Action::Create => {
                let body = create_body(&self.file.stack, self.plan.stack_id, &item, &self.ids)
                    .ok_or_else(|| release_error(&step.name, ApplyFailure::Refused))?;
                let (kind, spec) = if permanent {
                    ("create_permanent", body["spec"].clone())
                } else {
                    (
                        "create_volume",
                        json!({
                            "name": body["name"], "sizeBytes": body["sizeBytes"], "placement": body["placement"],
                        }),
                    )
                };
                operations.push(
                    json!({"kind": kind, "object": object, "spec": spec, "manager": manager}),
                );
            }
            Action::Update => {
                if step.take_over {
                    operations.push(json!({"kind": manage, "object": object, "manager": manager}));
                }
                if !step.changes.is_empty() || step.replaces.is_some() {
                    let body = change_body(&self.file.stack, self.plan.stack_id, &item, &self.ids)
                        .ok_or_else(|| release_error(&step.name, ApplyFailure::Refused))?;
                    operations.push(if permanent {
                        json!({"kind": "edit_permanent", "object": object, "patch": body["spec"], "manager": manager})
                    } else {
                        json!({"kind": "edit_volume", "object": object, "sizeBytes": body["sizeBytes"], "manager": manager})
                    });
                } else if operations.is_empty() {
                    operations.push(json!({"kind": manage, "object": object, "manager": manager}));
                }
            }
            Action::Remove => {
                if self
                    .held(step)
                    .map_err(|error| release_error(&step.name, error))?
                    .manager
                    != Manager::Direct
                {
                    operations.push(
                        json!({"kind": manage, "object": object, "manager": {"kind": "direct"}}),
                    );
                }
                let kind = if permanent {
                    "delete_permanent"
                } else {
                    "delete_volume"
                };
                operations.push(json!({"kind": kind, "object": object}));
            }
        }
        Ok(json!({"name": step.name, "object": object, "operations": operations}))
    }

    async fn report_resources(&self, release: &Value, mut done: impl FnMut(&Done)) {
        let deadline = Instant::now() + Duration::from_secs(3);
        let steps = release["steps"].as_array().into_iter().flatten();
        for event in
            steps.filter(|step| matches!(step["action"].as_str(), Some("installed" | "removed")))
        {
            let (Some(name), Some(action)) = (event["service"].as_str(), event["action"].as_str())
            else {
                continue;
            };
            let kind = match event["kind"].as_str() {
                Some("route") => Kind::Route,
                Some("volume") => Kind::Volume,
                _ => Kind::Service,
            };
            if let Some(step) = self
                .plan
                .steps
                .iter()
                .find(|step| step.kind == kind && step.name == name)
            {
                let id = event["id"]
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok())
                    .or(step.id)
                    .unwrap_or_default();
                let resource = if action == "removed" {
                    Value::Null
                } else {
                    tokio::time::timeout_at(deadline, self.completed_resource(kind, id))
                        .await
                        .unwrap_or(Value::Null)
                };
                done(&Done {
                    action: step.action,
                    item: item(step),
                    id,
                    resource,
                });
            }
        }
    }

    async fn completed_resource(&self, kind: Kind, id: Uuid) -> Value {
        let StackProject {
            client,
            organisation,
            project,
            ..
        } = self.on;
        let call = match kind {
            Kind::Volume => client.get_volume(*organisation, *project, id).untyped(),
            Kind::Service => client
                .get_service(*organisation, *project, id, Default::default())
                .untyped(),
            Kind::Route => client.get_route(*organisation, *project, id).untyped(),
        };
        // The committed release is still complete if this supplemental read fails.
        call.send()
            .await
            .map_or(Value::Null, |response| response.data)
    }

    async fn create(&mut self, step: &Step) -> Result<Done, ApplyFailure> {
        let item = item(step);
        let body = create_body(&self.file.stack, self.plan.stack_id, &item, &self.ids)
            .ok_or(ApplyFailure::Refused)?;
        for attempt in 0..ATTEMPTS {
            let id = resource_id(self.plan.stack_id, item.kind, &item.name, attempt);
            let body = body.clone();
            let call = of_kind!(
                self,
                item.kind,
                create_volume,
                create_service,
                create_route,
                (id, Body::raw(body.clone()))
            );
            match call.send().await {
                Ok(response) => {
                    self.ids.add(&item, id);
                    return Ok(Done {
                        action: Action::Create,
                        item,
                        id,
                        resource: response.data,
                    });
                }
                Err(Error::Api(error)) if error.problem.code == ErrorCode::AlreadyExists => {
                    // The ID of something deleted is never free again. One
                    // that is in use belongs to another run at this moment.
                    if self.is_named(&item, id).await? {
                        return Err(ApplyFailure::Changed);
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(ApplyFailure::Refused)
    }

    /// Whether `id` exists and still has the name that it was made for.
    async fn is_named(&self, item: &Item, id: Uuid) -> Result<bool, ApplyFailure> {
        let call = match item.kind {
            Kind::Service => self
                .on
                .client
                .get_service(
                    self.on.organisation,
                    self.on.project,
                    id,
                    Default::default(),
                )
                .untyped(),
            kind => of_kind!(self, kind, get_volume, get_route, get_route, (id)),
        };
        match call.send().await {
            Ok(response) => Ok(response.json()["spec"]["name"] == item.name.as_str()),
            Err(Error::Api(error)) if error.problem.code == ErrorCode::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    async fn update(&mut self, step: &Step, left: &mut Left) -> Result<Done, ApplyFailure> {
        let item = item(step);
        let mut held = self.held(step)?;
        let services = &self.on.live.services;
        left.stopped = services.iter().any(|row| row.id == held.id && row.stopped);
        let owner = Manager::Stack(self.plan.stack_id);
        let mut resource = Value::Null;
        if step.take_over {
            resource = self.hand_over(item.kind, &mut held, owner).await?;
        }
        if !step.changes.is_empty() || step.replaces.is_some() {
            let body = change_body(&self.file.stack, self.plan.stack_id, &item, &self.ids)
                .ok_or(ApplyFailure::Refused)?;
            if step.stops {
                let stop = self.edit(item.kind, &mut held, &self.stopped(true)).await;
                left.stopped = !matches!(&stop, Err(cause) if refused(cause));
                stop?;
                held.stopped = true;
            }
            // While the replicas stop, the API says that the service is busy.
            let edited = self.edit(item.kind, &mut held, &body).await;
            if step.stops && matches!(&edited, Err(cause) if refused(cause)) {
                // It runs as before again. The refusal is what the person has
                // to know about.
                let start = self.edit(item.kind, &mut held, &self.stopped(false)).await;
                left.stopped = start.is_err();
            }
            resource = edited?.data;
        }
        Ok(Done {
            action: Action::Update,
            item,
            id: held.id,
            resource,
        })
    }

    async fn edit(
        &self,
        kind: Kind,
        held: &mut Held,
        body: &Value,
    ) -> Result<ApiResponse, ApplyFailure> {
        self.write(kind, held, |run, held| {
            of_kind!(
                run,
                kind,
                edit_volume,
                edit_service,
                edit_route,
                (held.id, held.version, Body::raw(body.clone()))
            )
        })
        .await
    }

    /// The body that stops a service, or starts it as it was.
    fn stopped(&self, stop: bool) -> Value {
        let stopped = if stop { json!(true) } else { Value::Null };
        json!({
            "spec": {"workload": {"config": {"stopped": stopped}}},
            "manager": {"kind": "stack", "id": self.plan.stack_id},
        })
    }

    /// The API deletes only what no stack manages, so a removal is two steps.
    /// When the second is refused, the first is undone: the next run then
    /// still knows the resource as one of this stack. `released` says whether
    /// it can be left without a manager.
    async fn remove(&mut self, step: &Step, released: &mut bool) -> Result<Done, ApplyFailure> {
        let item = item(step);
        let mut held = self.held(step)?;
        let ours = held.manager != Manager::Direct || held.drift.is_some();
        *released = true;
        if ours {
            let handed = self.hand_over(item.kind, &mut held, Manager::Direct).await;
            if let Err(cause) = handed {
                *released = !refused(&cause);
                return Err(cause);
            }
        }
        let deleted = self
            .write(item.kind, &mut held, |run, held| {
                of_kind!(
                    run,
                    item.kind,
                    delete_volume,
                    delete_service,
                    delete_route,
                    (held.id, held.version)
                )
            })
            .await;
        if let Err(cause) = deleted {
            if ours && refused(&cause) {
                let owner = Manager::Stack(self.plan.stack_id);
                // The refusal is what the person has to know about.
                let back = self.hand_over(item.kind, &mut held, owner).await;
                *released = back.is_err();
            }
            return Err(cause);
        }
        Ok(Done {
            action: Action::Remove,
            item,
            id: held.id,
            resource: Value::Null,
        })
    }

    /// What the plan was made from.
    fn held(&self, step: &Step) -> Result<Held, ApplyFailure> {
        fn find<T>(rows: &[Resource<T>], id: Option<Uuid>) -> Option<Held> {
            let row = rows.iter().find(|row| Some(row.id) == id)?;
            Some(Held {
                id: row.id,
                version: row.version,
                manager: row.manager,
                drift: row.drift,
                stopped: false,
            })
        }
        let live = &self.on.live;
        match step.kind {
            Kind::Volume => find(&live.volumes, step.id),
            Kind::Service => find(&live.services, step.id),
            Kind::Route => find(&live.routes, step.id),
        }
        .ok_or(ApplyFailure::Refused)
    }

    async fn hand_over(
        &self,
        kind: Kind,
        held: &mut Held,
        manager: Manager,
    ) -> Result<Value, ApplyFailure> {
        let manager_body = match manager {
            Manager::Stack(id) => json!({"kind": "stack", "id": id}),
            _ => json!({"kind": "direct"}),
        };
        let body = json!({"manager": manager_body});
        let response = self
            .write(kind, held, |run, held| {
                of_kind!(
                    run,
                    kind,
                    manage_volume,
                    manage_service,
                    manage_route,
                    (held.id, held.version, Body::raw(body.clone()))
                )
            })
            .await?;
        (held.manager, held.drift) = (manager, None);
        Ok(response.data)
    }

    /// Send a change of an existing resource. Its version also moves when a
    /// host reports on it, so after a conflict the resource is read again, and
    /// only a change by somebody stops the run.
    async fn write(
        &self,
        kind: Kind,
        held: &mut Held,
        call: impl Fn(&Self, &Held) -> Call,
    ) -> Result<ApiResponse, ApplyFailure> {
        let end = Instant::now() + PATIENCE;
        let busy = |code: &ErrorCode| {
            matches!(
                code,
                ErrorCode::PermanentBusy
                    | ErrorCode::VolumeReferenced
                    | ErrorCode::VolumeWriterBusy
            )
        };
        loop {
            let result = call(self, held).send().await;
            let result = match &result {
                Err(Error::UncertainMutation(unknown))
                    if unknown.reason == UncertainReason::Refused
                        && unknown.operation_id.is_some()
                        && unknown.can_retry()
                        && unknown.cause.code().is_some_and(busy)
                        && Instant::now() + PAUSE < end =>
                {
                    // Replay the original call to recover its receipt. If
                    // the busy response is itself receipted, each replay
                    // will return it. Keep the outcome unknown in that case.
                    timeout_at(end, async {
                        sleep(PAUSE).await;
                        unknown.retry().await
                    })
                    .await
                    .unwrap_or(result)
                }
                _ => result,
            };
            let error = match result {
                Ok(response) => {
                    let body = response.json()["version"].as_u64();
                    held.version = response.version.or(body).unwrap_or(held.version);
                    return Ok(response);
                }
                Err(Error::Api(error)) => error,
                Err(error) => return Err(error.into()),
            };
            match error.problem.code {
                ErrorCode::VersionConflict => {
                    self.refresh(kind, held).await?;
                    if Instant::now() >= end {
                        return Err(ApplyFailure::StillInUse);
                    }
                }
                ref code if busy(code) => {
                    if Instant::now() >= end {
                        return Err(ApplyFailure::StillInUse);
                    }
                    sleep(PAUSE).await;
                }
                _ => return Err(Error::Api(error).into()),
            }
        }
    }

    /// Take the current version, unless somebody changed the resource.
    async fn refresh(&self, kind: Kind, held: &mut Held) -> Result<(), ApplyFailure> {
        fn unchanged<T: PartialEq>(
            before: &[Resource<T>],
            now: &[Resource<T>],
            held: &Held,
        ) -> Option<u64> {
            let find = |rows: &'_ [Resource<T>]| rows.iter().position(|row| row.id == held.id);
            let (before, now) = (&before[find(before)?], &now[find(now)?]);
            (now.name == before.name
                && now.spec == before.spec
                && now.manager == held.manager
                && now.drift == held.drift
                && !now.deleting)
                .then_some(now.version)
        }
        let StackProject {
            client,
            organisation,
            project,
            live,
            support,
            ..
        } = self.on;
        let mut now = client.stack_live(*organisation, *project, *support).await?;
        if held.stopped {
            // That it is stopped is this run's own change.
            let services = now.services.iter_mut().filter(|row| row.id == held.id);
            for spec in services.filter_map(|row| row.spec.as_mut().ok()) {
                if !spec.stopped {
                    return Err(ApplyFailure::Changed);
                }
                spec.stopped = false;
            }
        }
        held.version = match kind {
            Kind::Volume => unchanged(&live.volumes, &now.volumes, held),
            Kind::Service => unchanged(&live.services, &now.services, held),
            Kind::Route => unchanged(&live.routes, &now.routes, held),
        }
        .ok_or(ApplyFailure::Changed)?;
        Ok(())
    }
}
