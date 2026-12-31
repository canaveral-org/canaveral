use super::{
    Api, Failure, context,
    render::{Format, View, safe},
};
use canaveral_sdk::stack::{
    Action, ApplyError, ApplyFailure, Blocker, Choices, Consent, Done, Exported, File, Finish,
    Item, Kind, Listener, Live, Plan, Reason, ReleaseEvent, State, Step, export, read, stack_id,
};
use canaveral_sdk::{Error, ErrorCode};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    fmt::{self, Write as _},
    io::{IsTerminal, Read, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// One more than the largest file that is read, so that a larger one is
/// refused with its own message.
const READ_LIMIT: u64 = 256 * 1024 + 1;
const ROLLBACK_DATA: &str = "Saved volume and database data stays as it is.";
const ROLLBACK_RUNTIME: &str = "Current copy counts, service stops and closed client ports are kept. Dropped routes stay gone.";

#[derive(Subcommand)]
pub(super) enum Command {
    /// Show what it takes to make the project match a stack file.
    Plan(Options),
    /// Make the project match a stack file.
    ///
    /// It asks before it removes something that runs, or stops it for a change.
    Apply {
        #[command(flatten)]
        options: Options,
        /// Do not ask. Needed for such a plan without a terminal.
        #[arg(long)]
        yes: bool,
    },
    /// Show the retained releases of a stack.
    Releases { name: String },
    /// Follow a release that control is installing.
    Watch { name: String, number: u64 },
    /// Restore the containers from a previous release of a stack.
    Rollback {
        name: String,
        /// Restore this release instead of the previous installed release.
        #[arg(long)]
        to: Option<u64>,
        /// Remove services added after the release.
        #[arg(long)]
        remove: bool,
        /// Apply the rollback without prompting.
        #[arg(long)]
        yes: bool,
    },
    /// Write a stack file for what already runs.
    ///
    /// The file goes to standard output and has the values of environment
    /// variables and arguments in it. Without KIND/NAME it has everything
    /// that this stack manages or that no stack manages.
    Export {
        /// The name of the stack.
        name: String,
        /// Only these resources, such as service/web.
        #[arg(value_name = "KIND/NAME")]
        items: Vec<Item>,
    },
}

#[derive(Args)]
pub(super) struct Options {
    /// The stack file, or - for standard input.
    file: PathBuf,
    /// Let the stack manage something that exists and that no stack manages.
    #[arg(long, value_name = "KIND/NAME")]
    adopt: Vec<Item>,
    /// Undo what was changed by hand.
    #[arg(long, value_name = "KIND/NAME")]
    overwrite: Vec<Item>,
    /// Delete what an earlier run left without a manager when it stopped.
    #[arg(long, value_name = "KIND/NAME")]
    remove: Vec<Item>,
    /// Delete a volume that the file no longer has, with its data.
    #[arg(long, value_name = "NAME")]
    delete_volume: Vec<String>,
}

impl Command {
    /// Prints by itself, because a plan for people is not JSON.
    pub(super) async fn run(
        self,
        api: &Api,
        organisation: Uuid,
        project: Uuid,
        format: Format,
    ) -> Result<Option<Value>, Failure> {
        if api.operation_id.is_some() {
            return Err(crate::local(
                "a stack makes many changes, so it cannot use --operation-id. Run it again instead",
            ));
        }
        let (options, apply, yes) = match self {
            Self::Plan(options) => (options, false, false),
            Self::Apply { options, yes } => (options, true, yes),
            Self::Releases { name } => {
                let client = api.client.with_credentials(api.session()?);
                let releases = client.stack_releases(organisation, project, &name).await?;
                if matches!(format, Format::Person(_)) {
                    if let Some(releases) =
                        releases.as_array().filter(|releases| !releases.is_empty())
                    {
                        for release in releases {
                            println!("{}", release_text(release));
                        }
                    } else {
                        println!("Stack {} has no releases.", safe(&name));
                    }
                    return Ok(None);
                }
                return Ok(Some(releases));
            }
            Self::Watch { name, number } => {
                let client = api.client.with_credentials(api.session()?);
                let person = matches!(format, Format::Person(_));
                let release = client
                    .watch_stack_release(organisation, project, &name, number, |event| {
                        if person {
                            show_progress(event, |_| None);
                        }
                    })
                    .await
                    .map_err(Failure::from)?;
                if person {
                    println!("{}", release_text(&release));
                    return Ok(None);
                }
                return Ok(Some(release));
            }
            Self::Rollback {
                name,
                to,
                remove,
                yes,
            } => {
                let client = api.client.with_credentials(api.session()?);
                let person = matches!(format, Format::Person(_));
                let terminal = person && std::io::stdin().is_terminal();
                if remove && !yes && !terminal {
                    return Err(Failure::StackNeedsYes);
                }
                let preview = client
                    .preview_stack_rollback(organisation, project, &name, to, remove)
                    .await
                    .map_err(|error| rollback_failure(error, to))?;
                let room_risks = named_list(&preview["roomRisks"]);
                let room_unknown = named_list(&preview["roomUnknown"]);
                show_release_capacity(&room_risks, &room_unknown);
                let removed = named_list(&preview["removedServices"]);
                let interrupted = named_list(&preview["interruptedServices"]);
                if !yes && !terminal && (!interrupted.is_empty() || !removed.is_empty()) {
                    return Err(Failure::StackNeedsYes);
                }
                if !yes && terminal {
                    let mut prompt = format!(
                        "Restore container settings for stack {}. {ROLLBACK_DATA} {ROLLBACK_RUNTIME}",
                        safe(&name)
                    );
                    if !removed.is_empty() {
                        let _ = write!(prompt, " Remove services {}.", removed.join(", "));
                    }
                    if !interrupted.is_empty() {
                        let _ =
                            write!(prompt, " Stop services {} briefly.", interrupted.join(", "));
                    }
                    if !agreed(&prompt) {
                        return Err(Failure::StackBlocked);
                    }
                } else {
                    eprintln!("{ROLLBACK_DATA} {ROLLBACK_RUNTIME}");
                }
                let mut release = client
                    .rollback_stack_watching(
                        organisation,
                        project,
                        &name,
                        to,
                        remove,
                        yes || terminal,
                        |event| {
                            if person {
                                show_progress(event, |_| None);
                            }
                        },
                    )
                    .await
                    .map_err(|error| rollback_failure(error, to))?;
                if person {
                    println!("{}", release_text(&release));
                    return Ok(None);
                }
                release["warning"] = json!(ROLLBACK_DATA);
                release["runState"] = json!(ROLLBACK_RUNTIME);
                return Ok(Some(release));
            }
            Self::Export { name, items } => {
                let client = api.client.with_credentials(api.session()?);
                let live = client.stack_project(organisation, project).await?.live;
                let file = exported(&name, project, &live, &items)?;
                // A pipe is where the file goes, so only a request gives JSON.
                if format == Format::Json {
                    return Ok(Some(json!({"file": file.text, "notes": file.left_out})));
                }
                print!("{}", file.text);
                for note in file.left_out {
                    eprintln!("Note: {}.", safe(&note));
                }
                return Ok(None);
            }
        };
        let shown = options.file.display().to_string();
        let file = read(&open(&options.file)?).map_err(|problems| Failure::StackFile {
            problems: problems
                .into_iter()
                .map(|problem| (problem.line, problem.at(&shown)))
                .collect(),
        })?;
        let choices = Choices {
            overwrite: options.overwrite.into_iter().collect(),
            take_over: options.adopt.into_iter().collect(),
            delete_volumes: options.delete_volume.into_iter().collect(),
            remove: options.remove.into_iter().collect(),
        };
        let client = api.client.with_credentials(api.session()?);
        let on = client.stack_project(organisation, project).await?;
        let plan = if apply {
            on.plan_apply(&file, &choices).await?
        } else {
            on.plan(&file, &choices)
        };
        let capacity = match on.release_capacity(&file, &plan, &choices).await {
            Ok(capacity) => capacity,
            Err(error) => {
                eprintln!(
                    "Could not check room on Canaveral. {}",
                    safe(&error.to_string())
                );
                Default::default()
            }
        };
        let mut plan_json = plan.json();
        if !capacity.room_risks.is_empty() {
            plan_json["roomRisks"] = json!(capacity.room_risks);
        }
        if !capacity.room_unknown.is_empty() {
            plan_json["roomUnknown"] = json!(capacity.room_unknown);
        }
        // As everywhere: a person at a terminal reads text, a pipe gets JSON.
        let json = !matches!(format, Format::Person(_));
        let print = |value: Value| print!("{}", View::Document.render(&value, format));
        let mut place = String::new();
        if !json {
            // It may come from `canaveral use`, so say what will change.
            place = context::describe(api, organisation, project).await;
            print!(
                "In {place}:\n{}",
                Text {
                    plan: &plan,
                    file: &shown
                }
            );
            show_release_capacity(&capacity.room_risks, &capacity.room_unknown);
        }
        if !plan.ready() {
            if json {
                print(plan_json.clone());
            }
            return Err(Failure::StackBlocked);
        }
        if !apply {
            return Ok(json.then_some(plan_json));
        }
        if plan.interrupts() && !yes {
            // Standard input may have been the file.
            let ask = !json && options.file != Path::new("-") && std::io::stdin().is_terminal();
            if json {
                print(plan_json.clone());
            }
            if !ask {
                return Err(Failure::StackNeedsYes);
            }
            if !agreed(&question(&plan, &place)) {
                return Err(Failure::StackBlocked);
            }
        }
        let mut done = Vec::new();
        if !json && plan.state == State::Ready {
            println!();
        }
        let result = on
            .apply_release_watching(
                &file,
                &plan,
                &choices,
                |change| {
                    if !json && !on.supports_releases() {
                        println!("{} {}", past(change.action), title(&change.item));
                    }
                    done.push(change.clone());
                },
                |event| {
                    if !json {
                        show_progress(event, |item| {
                            plan.steps
                                .iter()
                                .find(|step| step.kind == item.kind && step.name == item.name)
                                .map(|step| step.action)
                        });
                    }
                },
            )
            .await;
        if json {
            let mut shown = report(&plan, &done, result.is_ok());
            shown["plan"] = plan_json;
            if let Ok(Some(release)) = &result {
                shown["release"] = release.clone();
            }
            print(shown);
        } else if result.is_ok() {
            if let Ok(Some(release)) = &result {
                println!("{}", release_text(release));
            }
            print!("{}", unpublished(&file, &done, organisation, project));
        }
        result.map_err(Failure::from)?;
        Ok(None)
    }
}

fn named_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(safe)
        .collect()
}

fn show_release_capacity(risks: &[String], unknown: &[String]) {
    for name in risks {
        eprintln!(
            "Service {} may wait for room. Any existing copies keep serving while it waits.",
            safe(name)
        );
    }
    for name in unknown {
        eprintln!(
            "Canaveral has no host capacity report for service {}. Room is unknown.",
            safe(name)
        );
    }
}

const REPLACE_RELEASE: &str =
    "Use stack apply with a corrected file or stack rollback to replace this release.";

fn pending_text(pending: &Value) -> Option<String> {
    let name = pending["name"].as_str().map(safe);
    let message = match pending["reason"].as_str()? {
        "starting_step" => "Waiting for control to start the next step.",
        "stopping_copies" => "Waiting for the previous copies to stop.",
        "moving_volume" => "Waiting for the previous writer to release its volume.",
        "pulling_images" => "Waiting for a node to download the container images.",
        "starting_copy" => "Waiting for the next copy to start.",
        "readiness" => "Waiting for copies to stay healthy.",
        "extra_capacity" => "Waiting for room for the next copy.",
        "executor_capacity" => "Waiting for a free host executor place.",
        "executor_slot_held" => "Waiting for the host to release the earlier execution.",
        "removal" => "Waiting for removal to finish.",
        "restoring" => "Waiting for the earlier settings to be restored.",
        _ => return None,
    };
    Some(name.map_or_else(|| message.to_owned(), |name| format!("{name}: {message}")))
}

fn show_progress(event: ReleaseEvent<'_>, action: impl FnOnce(&Item) -> Option<Action>) {
    match event {
        ReleaseEvent::Reconnecting { number } => {
            eprintln!("Waiting to reconnect to Canaveral. Control is tracking release {number}.");
        }
        ReleaseEvent::Waiting(pending) => {
            if let Some(message) = pending_text(pending) {
                println!("{message} {REPLACE_RELEASE}");
            }
        }
        ReleaseEvent::Step(step) => {
            let item = Item {
                kind: match step["kind"].as_str() {
                    Some("route") => Kind::Route,
                    Some("volume") => Kind::Volume,
                    _ => Kind::Service,
                },
                name: step["service"].as_str().unwrap_or_default().to_owned(),
            };
            let change = action(&item);
            let noun = title(&item);
            match step["action"].as_str() {
                Some("started") => match change {
                    Some(Action::Create) => println!("Created {noun}. Waiting for readiness."),
                    Some(Action::Update) => println!("Updating {noun}. Waiting for readiness."),
                    _ => println!("Started {noun}. Waiting for readiness."),
                },
                Some("installed") if item.kind == Kind::Service => println!("Ready {noun}"),
                Some("installed") => println!("{} {noun}", past(change.unwrap_or(Action::Update))),
                Some("removed") => println!("Removed {noun}"),
                Some("deletion_pending") => println!("{noun} still has to be deleted"),
                Some("parking") => println!("Stopping {noun} to hand over its volume"),
                Some("waiting_for_room") => println!("{noun}: waiting for room for the next copy"),
                Some("restoring") => println!("Restoring {noun}"),
                Some("restored") => println!("Restored {noun}"),
                _ => {}
            }
        }
    }
}

fn release_text(release: &Value) -> String {
    let number = release["number"].as_u64().unwrap_or_default();
    let actor = &release["createdBy"];
    let by = actor["displayName"]
        .as_str()
        .or_else(|| actor["accountId"].as_str())
        .unwrap_or("unknown");
    let at = release["createdAt"].as_u64().unwrap_or_default();
    let result = &release["result"];
    let state = match result["state"].as_str() {
        Some("installed") if release["current"] == true => "current".to_owned(),
        Some("installed") => "installed".to_owned(),
        Some("replaced") => format!(
            "replaced by {} with release {}",
            safe(
                result["by"]["displayName"]
                    .as_str()
                    .or_else(|| result["by"]["keyId"].as_str())
                    .unwrap_or("another installer")
            ),
            result["number"],
        ),
        Some("stopped") => format!(
            "stopped at {} ({})",
            safe(result["service"].as_str().unwrap_or("unknown")),
            safe(result["reason"].as_str().unwrap_or("unknown")),
        ),
        _ => "installing".to_owned(),
    };
    let when = super::render::moment(at);
    let mut text = format!("Release {number} · {} · {when} · {state}", safe(by));
    if let Some(message) = pending_text(&release["pending"]) {
        if result["state"] == "installing" {
            let _ = write!(text, "\n  {message} {REPLACE_RELEASE}");
        } else {
            let _ = write!(text, "\n  Last wait: {message}");
        }
    }
    if number == 0 {
        text.push_str("\n  Before the first release");
    }
    if let Some(source) = release["restoredFrom"].as_u64() {
        let _ = write!(text, "\n  Restores release {source}");
    }
    let steps = release["steps"].as_array().into_iter().flatten();
    for (action, label) in [("installed", "Installed"), ("removed", "Removed")] {
        let names = steps
            .clone()
            .filter(|step| step["action"] == action)
            .filter_map(|step| step["service"].as_str())
            .map(safe)
            .collect::<Vec<_>>();
        if !names.is_empty() {
            let _ = write!(text, "\n  {label} {}", names.join(", "));
        }
    }
    for step in steps.filter(|step| step["action"] == "deletion_pending") {
        if let Some(name) = step["service"].as_str() {
            let _ = write!(text, "\n  Volume {} still has to be deleted.", safe(name));
        }
    }
    let kept: Vec<_> = release["keptServices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(safe)
        .collect();
    if !kept.is_empty() {
        let _ = write!(text, "\n  Left running {}", kept.join(", "));
    }
    if let Some(error) = result["recoveryError"].as_str() {
        let _ = write!(
            text,
            "\n  Restoring the earlier settings failed ({})",
            safe(error)
        );
    }
    text
}

/// What a person has to agree to before a plan is carried out.
fn question(plan: &Plan, place: &str) -> String {
    let some = |what: &str, wanted: &dyn Fn(&Step) -> bool| {
        let steps = plan.steps.iter().filter(|step| wanted(step));
        let names: Vec<_> = steps
            .map(|step| format!("{} {}", step.kind, safe(&step.name)))
            .collect();
        (!names.is_empty()).then(|| format!("{what} {}", names.join(", ")))
    };
    let removes = some("removes", &|step| step.action == Action::Remove);
    let stops = some("stops for a while", &|step| step.stops);
    let empty = some("gives a new and empty volume to", &|step| {
        !step.empty_volumes.is_empty()
    });
    let lost = some("takes a volume from", &|step| !step.lost_volumes.is_empty());
    let effects: Vec<_> = [removes, stops, lost, empty]
        .into_iter()
        .flatten()
        .collect();
    format!("In {place}, this {}.", effects.join(" and "))
}

fn agreed(question: &str) -> bool {
    let mut error = std::io::stderr();
    let _ = write!(error, "\n{question} Go on? [y/N] ");
    let _ = error.flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    ["y", "yes"].contains(&answer.trim().to_lowercase().as_str())
}

/// The file for a stack, from what a project has.
fn exported(name: &str, project: Uuid, live: &Live, items: &[Item]) -> Result<Exported, Failure> {
    let has = |item: &Item| match item.kind {
        Kind::Volume => live.volumes.iter().any(|row| row.name == item.name),
        Kind::Service => live.services.iter().any(|row| row.name == item.name),
        Kind::Route => live.routes.iter().any(|row| row.name == item.name),
    };
    if let Some(item) = items.iter().find(|item| !has(item)) {
        return Err(Failure::StackMissing(title(item)));
    }
    Ok(export(name, stack_id(project, name), live, items))
}

fn open(path: &Path) -> Result<String, Failure> {
    let failed = |_| crate::local("could not read the stack file");
    let mut bytes = Vec::new();
    if path == Path::new("-") {
        std::io::stdin()
            .take(READ_LIMIT)
            .read_to_end(&mut bytes)
            .map_err(failed)?;
    } else {
        std::fs::File::open(path)
            .and_then(|file| file.take(READ_LIMIT).read_to_end(&mut bytes))
            .map_err(failed)?;
    }
    String::from_utf8(bytes).map_err(|_| crate::local("the stack file is not UTF-8 text"))
}

fn past(action: Action) -> &'static str {
    match action {
        Action::Create => "Created",
        Action::Update => "Changed",
        Action::Remove => "Removed",
    }
}

fn title(item: &Item) -> String {
    format!("{} {}", item.kind, safe(&item.name))
}

fn report(plan: &Plan, done: &[Done], complete: bool) -> Value {
    let done: Vec<_> = done
        .iter()
        .map(|change| {
            json!({
                "action": change.action,
                "kind": change.item.kind,
                "name": change.item.name,
                "id": change.id,
            })
        })
        .collect();
    json!({"complete": complete, "done": done, "plan": plan.json()})
}

/// A new route has no address until somebody who may do so publishes it.
fn unpublished(file: &File, done: &[Done], organisation: Uuid, project: Uuid) -> String {
    let mut text = String::new();
    let new = done
        .iter()
        .filter(|change| change.action == Action::Create && change.item.kind == Kind::Route);
    for change in new {
        let Some(route) = file.stack.routes.get(&change.item.name) else {
            continue;
        };
        let generation = change.resource["generation"].as_u64().unwrap_or(1);
        let id = change.id;
        let command = match route.listener {
            Listener::Tcp(_) => {
                format!("publish {id} --generation {generation} --bind NODE@ADDRESS")
            }
            Listener::Https(_) => {
                format!("hostname claim {id} --generation {generation} --node NODE")
            }
        };
        let _ = write!(
            text,
            "\n{} cannot be reached yet. To publish it:\n    canaveral ingress project \
             --organisation {organisation} --project {project} {command}\n",
            title(&change.item)
        );
    }
    text
}

fn rollback_failure(error: ApplyError, to: Option<u64>) -> Failure {
    let no_earlier_release = to.is_none()
        && matches!(&error.cause, ApplyFailure::Api(error) if error.code() == Some(&ErrorCode::NotFound));
    let mut failure = Failure::from(error);
    if let Failure::StackStopped { retry, .. } = &mut failure {
        *retry = !no_earlier_release;
    }
    failure
}

impl From<ApplyError> for Failure {
    fn from(error: ApplyError) -> Self {
        let (reason, cause) = match error.cause {
            ApplyFailure::Refused => ("the plan does not fit the file".into(), None),
            ApplyFailure::Changed => ("somebody changed it after the plan was made".into(), None),
            ApplyFailure::StillInUse => ("a machine still uses it".into(), None),
            ApplyFailure::ReleaseStopped { number, reason } => (
                format!("release {number} stopped ({})", safe(&reason)),
                None,
            ),
            ApplyFailure::Api(api_error) => {
                let reason = match &api_error {
                    Error::Api(refused) => {
                        let problem = &refused.problem;
                        let title = problem
                            .detail
                            .as_deref()
                            .or(problem.title.as_deref())
                            .unwrap_or("it was refused");
                        format!("{} ({})", safe(title), problem.code)
                    }
                    Error::UncertainMutation(_) => {
                        let code = api_error
                            .code()
                            .map(|code| format!(" ({})", safe(code.as_str())))
                            .unwrap_or_default();
                        format!(
                            "Canaveral did not confirm the change{code}. Use stack releases {name} to find it \
                             and stack watch {name} NUMBER to follow it",
                            name = safe(&error.item.name)
                        )
                    }
                    Error::Transport(_) => "Canaveral did not confirm the change".into(),
                    other => other.to_string(),
                };
                (reason, Some(Box::new(Self::from(api_error))))
            }
        };
        Self::StackStopped {
            item: title(&error.item),
            reason,
            retry: true,
            remove: (error.released == Some(Finish::ByName)).then(|| {
                let Item { kind, name } = &error.item;
                match kind {
                    Kind::Volume => format!("--delete-volume {}", safe(name)),
                    _ => format!("--remove {kind}/{}", safe(name)),
                }
            }),
            delete: match error.released {
                Some(Finish::ById(id)) => {
                    let volume = error.item.kind == Kind::Volume;
                    let flag = || format!("--delete-volume {}", safe(&error.item.name));
                    Some((id, volume.then(flag)))
                }
                _ => None,
            },
            down: error.stopped,
            cause,
        }
    }
}

/// The form for people. `file` is the name to show in front of a line number.
struct Text<'a> {
    plan: &'a Plan,
    file: &'a str,
}

impl fmt::Display for Text<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { plan, file } = self;
        let count = |action| {
            plan.steps
                .iter()
                .filter(|step| step.action == action)
                .count()
        };
        if plan.matches() {
            writeln!(out, "Stack {} already matches the file.", plan.stack)?;
        } else {
            writeln!(
                out,
                "Stack {}: {} to create, {} to change, {} to remove, {} unchanged.",
                plan.stack,
                count(Action::Create),
                count(Action::Update),
                count(Action::Remove),
                plan.unchanged.len()
            )?;
        }
        for step in &plan.steps {
            let (sign, note) = match step.action {
                Action::Create => ('+', ""),
                Action::Update if step.take_over => ('~', " (this stack takes it over)"),
                Action::Update => ('~', ""),
                Action::Remove if step.kind == Kind::Volume => ('-', " (deletes its data)"),
                Action::Remove => ('-', ""),
            };
            writeln!(out, "\n{sign} {} {}{note}", step.kind, safe(&step.name))?;
            if step.stops {
                writeln!(
                    out,
                    "    stops while it changes, because its placement, ports or volume attachment changes"
                )?;
            }
            for name in &step.lost_volumes {
                let deleted = plan.steps.iter().any(|step| {
                    step.kind == Kind::Volume && step.action == Action::Remove && step.name == *name
                });
                let stays = if deleted {
                    ""
                } else {
                    ", which stays with its data"
                };
                writeln!(out, "    no longer uses volume {}{stays}", safe(name))?;
            }
            for name in &step.empty_volumes {
                writeln!(
                    out,
                    "    starts with volume {}, which is new and empty",
                    safe(name)
                )?;
            }
            if let Some(why) = &step.replaces {
                writeln!(out, "    has {}. The file replaces all of it", safe(why))?;
            }
            for change in &step.changes {
                let value = |value: &Option<String>| match value {
                    Some(_) if change.hidden => "(hidden)".into(),
                    Some(value) => safe(value),
                    None => "(none)".into(),
                };
                let to = value(&change.to);
                if step.action == Action::Create {
                    writeln!(out, "    {}: {to}", change.setting)?;
                } else {
                    let from = value(&change.from);
                    writeln!(out, "    {}: {from} -> {to}", change.setting)?;
                }
            }
        }
        if !plan.kept_volumes.is_empty() {
            writeln!(out, "\nKept, although the file does not have them:")?;
            for name in &plan.kept_volumes {
                let name = safe(name);
                writeln!(
                    out,
                    "    volume {name}. To delete it and its data, add --delete-volume {name}"
                )?;
            }
        }
        if !plan.being_removed.is_empty() {
            writeln!(out, "\nStill being removed since an earlier run:")?;
            for item in &plan.being_removed {
                writeln!(out, "    {}", title(item))?;
            }
        }
        if !plan.released.is_empty() {
            writeln!(
                out,
                "\nStill here, although this stack made them and nothing manages them anymore. \
                 Either an earlier run stopped before it deleted them, or somebody wanted to keep \
                 them:"
            )?;
            for row in &plan.released {
                let (kind, name) = (row.kind, safe(&row.name));
                let flag = match kind {
                    Kind::Volume => format!("--delete-volume {name}"),
                    _ => format!("--remove {kind}/{name}"),
                };
                writeln!(
                    out,
                    "    {kind} {name} ({}). To delete it, add {flag}",
                    row.id
                )?;
            }
        }
        if !plan.blockers.is_empty() {
            writeln!(out, "\nThis cannot be applied yet:")?;
            for blocker in &plan.blockers {
                match blocker.line {
                    Some(line) => write!(out, "    {file}:{line}: ")?,
                    None => out.write_str("    ")?,
                }
                writeln!(out, "{}{}", safe(&blocker.message), advice(blocker))?;
            }
        }
        Ok(())
    }
}

fn advice(blocker: &Blocker) -> String {
    let Blocker { kind, name, .. } = blocker;
    let name = safe(name);
    if blocker.reason == Reason::NoSecret {
        return ", with canaveral secret create".into();
    }
    match blocker.consent {
        Some(Consent::Overwrite) => format!(". To do it, add --overwrite {kind}/{name}"),
        Some(Consent::TakeOver) => {
            format!(". To let this stack manage it, add --adopt {kind}/{name}")
        }
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::{
        stack::{Audience, Live, Manager, Secret, Support, plan, resource_id, stack_id},
        testing::{FakeApi, FakeResponse},
    };
    use clap::Parser;

    const PROJECT: Uuid = Uuid::from_u128(2);
    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn release_history_names_the_author_date_result_and_completed_changes() {
        let release = json!({
            "number": 2, "createdBy": {"displayName": "Project admin"},
            "createdAt": 1_735_689_600, "restoredFrom": 1,
            "changedServices": ["api", "web", "worker"],
            "keptServices": ["mailer"],
            "result": {"state": "stopped", "service": "web", "reason": "unavailable"},
            "steps": [{"service": "api", "action": "installed"}],
        });
        assert_eq!(
            release_text(&release),
            "Release 2 · Project admin · 2025-01-01 00:00:00 UTC · stopped at web (unavailable)\n  Restores release 1\n  Installed api\n  Left running mailer"
        );
    }

    fn shop() -> String {
        format!(
            r"stack: shop
services:
  web:
    architecture: aarch64
    containers:
      web:
        image: ghcr.io/example/web:1.4@{DIGEST}
        memory: 256MiB
        environment: {{ LOG_LEVEL: info }}
        ports: {{ http: 8080 }}
        volumes: {{ uploads: /data }}
volumes:
  uploads: {{ size: 10GiB }}
routes:
  site: {{ tcp: 8443, to: web/http, audience: public }}
"
        )
    }

    fn shown(live: &Live, choices: &Choices) -> String {
        let file = read(&shop()).unwrap();
        let support = Support {
            images: true,
            volumes: true,
            environment: true,
            clients: true,
            internet: false,
            secrets: false,
        };
        Text {
            plan: &plan(&file, PROJECT, live, support, choices),
            file: "app.yaml",
        }
        .to_string()
    }

    fn service(name: &str, manager: Value, replicas: u16) -> Value {
        json!({
            "id": Uuid::from_u128(9), "version": 3, "state": "desired", "managedBy": manager,
            "drift": null,
            "spec": {"schemaVersion": 1, "name": name, "workload": {"kind": "service", "config": {
                "architecture": "aarch64", "replicas": replicas, "containers": [],
            }}},
        })
    }

    #[test]
    fn a_plan_is_shown_with_everything_it_will_do() {
        assert_eq!(
            shown(&Live::default(), &Choices::default()),
            format!(
                "\
Stack shop: 3 to create, 0 to change, 0 to remove, 0 unchanged.

+ volume uploads
    size: 10GiB

+ service web
    architecture: aarch64
    containers.web.cpu: 0.25
    containers.web.environment.LOG_LEVEL: (hidden)
    containers.web.image: ghcr.io/example/web@{DIGEST}
    containers.web.memory: 256MiB
    containers.web.ports.http: 8080
    containers.web.volumes.uploads: /data

+ route site
    audience: public
    tcp: 8443
    to: web/http
"
            )
        );
    }

    #[test]
    fn a_blocked_plan_says_where_and_what_to_add() {
        let live = Live::from_api(
            &[],
            &[service("web", json!({"kind": "direct"}), 1)],
            &[],
            None,
        )
        .unwrap();
        let text = shown(&live, &Choices::default());
        assert!(
            text.contains(
                "This cannot be applied yet:\n    app.yaml:3: service \"web\" already exists and \
                 no stack manages it. To let this stack manage it, add --adopt service/web\n"
            ),
            "{text}"
        );
        let owner = json!({"kind": "stack", "id": stack_id(PROJECT, "shop")});
        let mut live = Live::from_api(&[], &[service("web", owner, 3)], &[], None).unwrap();
        live.services[0].drift = Some(Manager::Direct);
        let text = shown(&live, &Choices::default());
        assert!(text.contains("\n    replicas: 3 -> 1\n"), "{text}");
        assert!(
            text.contains(
                "app.yaml:3: service \"web\" was changed by hand. The file undoes that. To do it, \
                 add --overwrite service/web\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn text_from_the_cluster_cannot_control_the_terminal() {
        let owner = json!({"kind": "stack", "id": stack_id(PROJECT, "shop")});
        let old = service("\u{1b}[2J", owner.clone(), 1);
        let mut live = Live::from_api(&[], &[service("web", owner, 1), old], &[], None).unwrap();
        live.services[0].spec = Err("an image \u{9b}2J".into());
        let text = shown(&live, &Choices::default());
        assert!(!text.contains(['\u{1b}', '\u{9b}']), "{text:?}");
        assert!(text.contains("- service \\u{1b}[2J\n"), "{text}");
        assert!(text.contains("has an image \\u{9b}2J. The file replaces all of it"));
    }

    /// Runs `stack` with these arguments against an API in memory.
    async fn run(fake: &FakeApi, arguments: &[&str]) -> Result<Option<Value>, Failure> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("app.yaml");
        std::fs::write(
            &path,
            shop()
                .replace("        volumes: { uploads: /data }\n", "")
                .replace("volumes:\n  uploads: { size: 10GiB }\n", ""),
        )
        .unwrap();
        let project = PROJECT.to_string();
        let mut words = vec![
            "canaveral",
            "--output",
            "json",
            "stack",
            "--organisation",
            &project,
            "--project",
            &project,
        ];
        words.extend(arguments);
        words.push(path.to_str().unwrap());
        let super::super::Operation::Stack { command, .. } =
            super::super::Args::try_parse_from(words).unwrap().command
        else {
            panic!("another command");
        };
        let api = super::super::fake_api(fake, directory.path());
        command.run(&api, PROJECT, PROJECT, Format::Json).await
    }

    fn project(fake: &FakeApi, services: Vec<Value>) {
        let contract = json!({"components": {"schemas": {
            "RegistryImageRef": {}, "PermanentContainer": {"properties": {"environment": {}}},
        }}});
        fake.reply("getOpenApi", FakeResponse::new(200, contract));
        for (operation, items) in [
            ("listServices", services),
            ("listRoutes", vec![]),
            ("listVolumes", vec![]),
        ] {
            let page = json!({"items": items, "nextCursor": null, "watchCursor": null});
            fake.reply(operation, FakeResponse::new(200, page));
        }
    }

    #[tokio::test]
    async fn planning_changes_nothing_and_a_blocked_plan_fails() {
        let fake = FakeApi::new();
        project(&fake, vec![]);
        let plan = run(&fake, &["plan"]).await.unwrap().unwrap();
        assert_eq!(plan["state"], "ready");

        for command in ["plan", "apply"] {
            project(&fake, vec![service("web", json!({"kind": "direct"}), 1)]);
            let failure = run(&fake, &[command]).await.unwrap_err();
            assert_eq!(failure.json()["code"], "stack_blocked");
            assert_eq!(failure.exit_code(), 5);
        }
        assert!(
            fake.requests()
                .iter()
                .all(|sent| sent.operation_id.is_none())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_that_stops_says_where_and_how_to_go_on() {
        let fake = FakeApi::new();
        project(&fake, vec![]);
        let created = FakeResponse::new(201, json!({"version": 1}));
        fake.reply("createService", created);
        fake.reply(
            "createRoute",
            FakeResponse::problem(403, "permission_denied"),
        );
        let failure = run(&fake, &["apply"]).await.unwrap_err();
        assert_eq!(
            failure.to_string(),
            "Stopped at route site: permission_denied (permission_denied). What was done before \
             it stays. Run the same command again to continue."
        );
        assert_eq!(failure.exit_code(), 3);
        assert_eq!(failure.json()["cause"]["code"], "permission_denied");

        // Without an answer nobody knows, and the ID of one change is no help.
        project(&fake, vec![]);
        fake.disconnect("createService");
        let failure = run(&fake, &["apply"]).await.unwrap_err();
        assert!(failure.to_string().contains("did not confirm the change"));
        let cause = &failure.json()["cause"];
        assert_eq!(cause["code"], "outcome_unknown");
        assert!(cause["operationId"].is_string());
        let title = cause["title"].as_str().unwrap();
        assert!(title.contains("Run the same command again"), "{title}");
        assert!(!title.contains("--operation-id"), "{title}");

        for (status, code) in [(409, "permanent_busy"), (412, "version_conflict")] {
            project(&fake, vec![]);
            fake.reply("createService", FakeResponse::problem(503, "unavailable"));
            fake.reply("createService", FakeResponse::problem(status, code));
            let failure = run(&fake, &["apply"]).await.unwrap_err();
            let text = failure.to_string();
            assert!(
                text.contains(&format!("did not confirm the change ({code})")),
                "{text}"
            );
            assert_eq!(failure.json()["cause"]["apiCode"], code);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stack_apply_replays_a_store_refusal_with_the_same_operation() {
        let fake = FakeApi::new();
        project(&fake, vec![]);
        fake.reply("createService", FakeResponse::problem(503, "unavailable"));
        fake.reply(
            "createService",
            FakeResponse::new(201, json!({"version": 1})),
        );
        fake.reply("createRoute", FakeResponse::new(201, json!({"version": 1})));
        run(&fake, &["apply", "--yes"]).await.unwrap();
        let requests = fake.requests();
        let service = requests
            .iter()
            .filter(|request| request.operation == "createService")
            .collect::<Vec<_>>();
        assert_eq!(service.len(), 2);
        assert!(service[0].operation_id.is_some());
        assert_eq!(service[0], service[1]);
        assert_eq!(requests.last().unwrap().operation, "createRoute");
    }

    #[tokio::test]
    async fn nothing_that_runs_is_removed_or_stopped_unasked() {
        let owner = json!({"kind": "stack", "id": stack_id(PROJECT, "shop")});
        let old = || service("old", owner.clone(), 1);
        let fake = FakeApi::new();
        for operation in ["createService", "createRoute"] {
            fake.reply(operation, FakeResponse::new(201, json!({"version": 1})));
        }
        project(&fake, vec![old()]);
        let failure = run(&fake, &["apply"]).await.unwrap_err();
        assert_eq!(failure.json()["code"], "stack_needs_yes");
        assert_eq!(failure.exit_code(), 5);
        let changes = || {
            let sent = fake.requests();
            sent.iter()
                .filter(|sent| sent.operation_id.is_some())
                .count()
        };
        assert_eq!(changes(), 0);

        project(&fake, vec![old()]);
        for operation in ["manageService", "deleteService"] {
            fake.reply(operation, FakeResponse::new(200, json!({"version": 4})));
        }
        run(&fake, &["apply", "--yes"]).await.unwrap();
        assert_eq!(changes(), 4);
    }

    #[test]
    fn the_question_names_what_is_removed_and_what_stops() {
        let file = read(&shop()).unwrap();
        let owner = json!({"kind": "stack", "id": stack_id(PROJECT, "shop")});
        let rows = [service("web", owner.clone(), 1), service("old", owner, 1)];
        let live = Live::from_api(&[], &rows, &[], None).unwrap();
        let support = Support::of(&json!({}));
        let plan = plan(&file, PROJECT, &live, support, &Choices::default());
        assert_eq!(
            question(&plan, "project Shop of organisation Acme"),
            "In project Shop of organisation Acme, this removes service old and stops for a while service web."
        );
        let text = shown(&live, &Choices::default());
        assert!(
            text.contains("    stops while it changes, because"),
            "{text}"
        );

        let volumes = |name: &str| {
            json!({
                "id": Uuid::from_u128(8), "version": 1, "state": "desired",
                "managedBy": {"kind": "stack", "id": stack_id(PROJECT, "shop")}, "drift": null,
                "spec": {"name": name, "sizeBytes": 4096, "placement": {"kind": "scheduled"}},
            })
        };
        let mut live = Live::from_api(&[volumes("before")], &[], &[], None).unwrap();
        let mut web = file.stack.services["web"].clone();
        let mounts = &mut web.containers.get_mut("web").unwrap().volumes;
        *mounts = [("before".to_owned(), "/data".to_owned())].into();
        let owner = json!({"kind": "stack", "id": stack_id(PROJECT, "shop")});
        live.services = Live::from_api(&[], &[service("web", owner, 1)], &[], None)
            .unwrap()
            .services;
        live.services[0].spec = Ok(web);
        let text = shown(&live, &Choices::default());
        let lines = "    no longer uses volume before, which stays with its data\n    \
                     starts with volume uploads, which is new and empty\n";
        assert!(text.contains(lines), "{text}");
        let deletes = Choices {
            delete_volumes: ["before".to_owned()].into(),
            ..Choices::default()
        };
        let text = shown(&live, &deletes);
        assert!(
            text.contains("    no longer uses volume before\n"),
            "{text}"
        );
        let all = Support {
            volumes: true,
            images: true,
            environment: true,
            ..support
        };
        let plan = canaveral_sdk::stack::plan(&file, PROJECT, &live, all, &Choices::default());
        assert_eq!(
            question(&plan, "project Shop"),
            "In project Shop, this takes a volume from service web and gives a new and empty volume \
             to service web."
        );
    }

    #[test]
    fn what_a_removal_left_comes_with_the_way_to_finish_it() {
        let mut row = service("old", json!({"kind": "direct"}), 1);
        let id = resource_id(stack_id(PROJECT, "shop"), Kind::Service, "old", 0);
        row["id"] = json!(id);
        let live = Live::from_api(&[], &[row], &[], None).unwrap();
        let text = shown(&live, &Choices::default());
        let line = format!("service old ({id}). To delete it, add --remove service/old\n");
        assert!(text.contains(&line), "{text}");

        let failure = Failure::from(ApplyError {
            item: "service/old".parse().unwrap(),
            cause: ApplyFailure::StillInUse,
            released: Some(Finish::ByName),
            stopped: false,
        });
        let text = failure.to_string();
        assert!(
            text.ends_with("the same command again with --remove service/old to continue."),
            "{text}"
        );

        // The next run does not know what the stack had adopted.
        let failure = Failure::from(ApplyError {
            item: "volume/old".parse().unwrap(),
            cause: ApplyFailure::StillInUse,
            released: Some(Finish::ById(id)),
            stopped: false,
        });
        assert_eq!(failure.json()["deleteById"], json!(id));
        assert_eq!(failure.json()["nextRunNeeds"], Value::Null);
        let text = failure.to_string();
        assert!(
            text.contains(&format!("Look at {id} and delete it by that ID")),
            "{text}"
        );
        assert!(
            text.ends_with("the same command again without --delete-volume old to continue."),
            "{text}"
        );

        let failure = Failure::from(ApplyError {
            item: "service/web".parse().unwrap(),
            cause: ApplyFailure::Changed,
            released: None,
            stopped: true,
        });
        assert_eq!(failure.json()["mayBeStopped"], true);
        let text = failure.to_string();
        assert!(
            text.contains(". The service web may not be running now. What was"),
            "{text}"
        );
    }

    fn exported(live: &Live, items: &[&str]) -> Result<(String, Vec<String>), Failure> {
        let items: Vec<_> = items.iter().map(|item| item.parse().unwrap()).collect();
        let file = super::exported("shop", PROJECT, live, &items)?;
        Ok((file.text, file.left_out))
    }

    #[test]
    fn an_export_has_what_is_free_or_its_own_and_names_the_rest() {
        let live = || {
            let mine = json!({"kind": "stack", "id": stack_id(PROJECT, "shop")});
            let other = json!({"kind": "stack", "id": Uuid::from_u128(77)});
            let mut services = [
                service("free", json!({"kind": "direct"}), 1),
                service("gone", json!({"kind": "direct"}), 1),
                service("mine", mine, 1),
                service("taken", other, 1),
            ];
            services[1]["state"] = json!("deleting");
            let mut live = Live::from_api(&[], &services, &[], None).unwrap();
            let mut web = read(&shop()).unwrap().stack.services["web"].clone();
            web.containers.get_mut("web").unwrap().volumes.clear();
            for row in &mut live.services {
                row.spec = Ok(web.clone());
            }
            live
        };
        let names = |text: &str| {
            let rows = text.lines().filter_map(|line| line.strip_prefix("  "));
            let rows = rows.filter(|line| !line.starts_with(' '));
            rows.map(|line| line.trim_end_matches(':').to_owned())
                .collect::<Vec<_>>()
        };
        let left_out = format!("with the ID {} is not in the file", Uuid::from_u128(9));
        let (text, notes) = exported(&live(), &[]).unwrap();
        assert_eq!(names(&text), ["free", "mine"]);
        assert_eq!(
            notes,
            [
                format!("service \"gone\" {left_out}, because it is being removed"),
                format!("service \"taken\" {left_out}, because something else manages it"),
            ]
        );

        let (text, notes) = exported(&live(), &["service/free"]).unwrap();
        assert_eq!(names(&text), ["free"]);
        let effect = "because it was not asked for. Applying the file removes it";
        assert_eq!(notes, [format!("service \"mine\" {left_out}, {effect}")]);

        let failure = exported(&live(), &["route/free"]).unwrap_err();
        assert_eq!(failure.to_string(), "this project has no route free");
        assert_eq!(failure.exit_code(), 4);
    }

    #[test]
    fn the_example_in_the_guide_is_a_whole_app() {
        let guide = include_str!("../../README.md");
        let (_, example) = guide.split_once("```yaml\nstack:").unwrap();
        let (example, _) = example.split_once("```").unwrap();
        let file = read(&format!("stack:{example}")).unwrap();
        let all = Support {
            images: true,
            volumes: true,
            environment: true,
            clients: true,
            internet: false,
            secrets: true,
        };
        let live = Live {
            secrets: Some(vec![Secret {
                id: Uuid::from_u128(5),
                name: "mail-password".into(),
            }]),
            ..Live::default()
        };
        let plan = plan(&file, PROJECT, &live, all, &Choices::default());
        assert!(plan.ready(), "{:#?}", plan.blockers);
        // The guide says how to publish the route, and no other kind can be.
        assert_eq!(file.stack.routes["site"].audience, Audience::Public);
        let kinds: Vec<_> = plan.steps.iter().map(|step| step.kind).collect();
        let service = Kind::Service;
        assert_eq!(kinds, [Kind::Volume, service, service, Kind::Route]);
    }

    #[test]
    fn a_missing_secret_comes_with_the_command_that_stores_it() {
        let text = shop().replace("256MiB\n", "256MiB\n        secrets: [mail]\n");
        let live = Live {
            secrets: Some(Vec::new()),
            ..Live::default()
        };
        let support = Support {
            secrets: true,
            ..Support::of(&json!({}))
        };
        let file = read(&text).unwrap();
        let plan = plan(&file, PROJECT, &live, support, &Choices::default());
        let text = Text {
            plan: &plan,
            file: "app.yaml",
        }
        .to_string();
        assert!(
            text.contains(
                "app.yaml:9: service \"web\" names the secret \"mail\", which this project does \
                 not have. Store its value first, with canaveral secret create\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_new_route_comes_with_the_command_that_publishes_it() {
        let file = read(&shop()).unwrap();
        let done = [Done {
            action: Action::Create,
            item: "route/site".parse().unwrap(),
            id: Uuid::from_u128(7),
            resource: json!({"generation": 4}),
        }];
        let text = unpublished(&file, &done, PROJECT, PROJECT);
        let words: Vec<_> = text.lines().last().unwrap().split_whitespace().collect();
        let node = format!("{PROJECT}@192.0.2.1");
        let words = words.iter().map(|word| match *word {
            "NODE@ADDRESS" => node.as_str(),
            word => word,
        });
        assert!(super::super::Args::try_parse_from(words).is_ok(), "{text}");
        assert!(text.contains("--generation 4"));
    }

    #[test]
    fn a_file_with_mistakes_lists_each_with_its_place() {
        let failure = Failure::StackFile {
            problems: vec![(2, "app.yaml:2: one".into()), (5, "app.yaml:5: two".into())],
        };
        assert_eq!(failure.to_string(), "app.yaml:2: one\napp.yaml:5: two");
        assert_eq!(failure.json()["problems"][1]["line"], 5);
        assert_eq!(failure.exit_code(), 2);
    }
}
