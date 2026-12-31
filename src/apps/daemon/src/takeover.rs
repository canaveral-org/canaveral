//! What `install --adopt` takes over from a node that was set up by hand.
use crate::Failure;
use canaveral_install::Takeover;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// Where the earlier setup keeps its data.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Setup {
    /// The daemon's `--state-dir`.
    state: PathBuf,
    /// The executor's `--config`. The next two are needed with it.
    executor: Option<PathBuf>,
    /// The executor's `--queue`.
    queue: Option<PathBuf>,
    /// The file with the file system for images.
    image_disk: Option<PathBuf>,
}

/// The executor's records hold for these settings only, or an administrator
/// chose them for this machine.
const KEPT: [&str; 8] = [
    "organisation",
    "range",
    "cpuMillis",
    "memoryBytes",
    "processLimit",
    "imageCacheBytes",
    "imageBytes",
    "ingress",
];

fn refused(message: impl Into<String>) -> Failure {
    Failure::Startup(message.into())
}

/// Read the earlier setup, and refuse it while something still uses it.
pub(crate) fn plan(json: &str) -> Result<Takeover, Failure> {
    let setup: Setup = serde_json::from_str(json)
        .map_err(|error| refused(format!("invalid settings for --adopt: {error}")))?;
    let takeover = takeover(setup, |path| {
        std::fs::read(path)
            .map_err(|error| refused(format!("cannot read {}: {error}", path.display())))
    })?;
    let moves = std::iter::once((takeover.state.clone(), String::new()))
        .chain(takeover.containers.iter().cloned())
        .collect::<Vec<_>>();
    unused(&moves)?;
    let from: Vec<_> = moves.iter().map(|(from, _)| PathBuf::from(from)).collect();
    let new = Path::new("/var/lib");
    if let Some(path) = elsewhere(&from, new) {
        return Err(refused(format!(
            "{} is not on the file system of {}. The installer moves the data and makes no copy, \
             so it cannot take over this setup.",
            path.display(),
            new.display()
        )));
    }
    Ok(takeover)
}

/// Refuse while something still uses data that is about to move. Each move is
/// a path of the earlier setup and its new place.
pub(crate) fn unused(moves: &[(String, String)]) -> Result<(), Failure> {
    // First, because only the programs that run now can end these containers.
    if let Some((queue, _)) = moves.iter().find(|(_, place)| place.ends_with("queue")) {
        without_containers(Path::new(queue), Turn::TakeOver)?;
    }
    let from: Vec<_> = moves.iter().map(|(from, _)| PathBuf::from(from)).collect();
    match user_of(&from) {
        None => Ok(()),
        Some((user, path)) => Err(refused(format!(
            "{user} still uses {}. Stop and disable the services of the earlier setup, restart \
             this machine, and run this command again.",
            path.display()
        ))),
    }
}

/// Refuse to give this node back while it has containers.
pub(crate) fn vacant() -> Result<(), Failure> {
    without_containers(
        &Path::new(crate::host_runtime::STATE).join("queue"),
        Turn::GiveBack,
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Turn {
    TakeOver,
    GiveBack,
}

/// An executor recognises a container by the program that made it, and takes
/// one of another setup for somebody else's. It would never stop that
/// container, so the data changes hands without any.
fn without_containers(queue: &Path, turn: Turn) -> Result<(), Failure> {
    let held = held(queue)
        .map_err(|error| refused(format!("cannot read {}: {error}", queue.display())))?;
    if held.is_empty() {
        return Ok(());
    }
    let names: Vec<_> = held.iter().map(|held| held.name.as_str()).collect();
    let command = |verb| {
        let mut lines: Vec<_> = held
            .iter()
            .filter_map(|held| held.service.as_ref())
            .map(|service| {
                format!(
                    "     canaveral permanent --organisation {} --project {} service {verb} {}\n",
                    service.organisation, service.project, service.id
                )
            })
            .collect();
        lines.sort();
        lines.dedup();
        lines.concat()
    };
    let next = match turn {
        Turn::TakeOver => {
            "  3. Stop and disable the services of the earlier setup, and restart this machine.\n  \
             4. Run this command again.\n"
        }
        Turn::GiveBack => {
            "  3. Run this command again.\n  \
             4. Enable the services of the earlier setup.\n"
        }
    };
    Err(refused(format!(
        "this node still has containers, and the other setup cannot continue them: {}.\nNothing \
         was changed. Volumes keep their data when you:\n  \
         1. Stop these services, while this node still runs as it does now:\n{}  \
         2. Wait until each one shows `stopped`.\n{next}  \
         5. Start them again:\n{}",
        names.join(", "),
        command("stop"),
        command("start"),
    )))
}

struct Held {
    name: String,
    service: Option<Service>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Service {
    organisation: String,
    project: String,
    id: String,
}

/// Every container in the executor's records that it has not cleaned up. A
/// record that cannot be read counts as one.
fn held(queue: &Path) -> std::io::Result<Vec<Held>> {
    let rows = match std::fs::read_dir(queue) {
        Ok(rows) => rows,
        // Moved already, by a run that was interrupted.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut permits = std::collections::BTreeSet::new();
    for row in rows {
        let name = row?.file_name();
        permits.extend(name.to_str().and_then(|name| {
            name.strip_suffix("-intent.json")
                .or_else(|| name.strip_suffix("-execution.json"))?
                .parse::<u64>()
                .ok()
        }));
    }
    let read = |permit: u64, kind: &str| {
        std::fs::read(queue.join(format!("{permit}-{kind}.json")))
            .ok()
            .and_then(|row| serde_json::from_slice::<Value>(&row).ok())
    };
    Ok(permits
        .into_iter()
        .filter(|permit| {
            read(*permit, "execution").is_none_or(|cut| cut["done"] != Value::Bool(true))
        })
        .map(|permit| {
            let dispatch =
                read(permit, "intent").map_or(Value::Null, |mut row| row["dispatch"].take());
            let object = &dispatch["work"]["object"];
            let project = &object["collection"]["project"];
            let text = |value: &Value| value.as_str().map(str::to_owned);
            Held {
                name: text(&dispatch["spec"]["name"])
                    .unwrap_or_else(|| format!("container {permit}")),
                service: (|| {
                    Some(Service {
                        organisation: text(&project["organisationId"])?,
                        project: text(&project["projectId"])?,
                        id: text(&object["id"])?,
                    })
                })(),
            }
        })
        .collect())
}

fn takeover(
    setup: Setup,
    read: impl Fn(&Path) -> Result<Vec<u8>, Failure>,
) -> Result<Takeover, Failure> {
    let mut containers = Vec::new();
    let mut settings = None;
    match (setup.executor, setup.queue, setup.image_disk) {
        (None, None, None) => {}
        (Some(executor), Some(queue), Some(image_disk)) => {
            let configured: Map<String, Value> = serde_json::from_slice(&read(&executor)?)
                .map_err(|_| refused(format!("{} is not valid", executor.display())))?;
            containers.push((text(&queue)?, "queue".into()));
            containers.push((text(&image_disk)?, "cache.ext4".into()));
            for (setting, place) in [
                ("runtimeRoot", "data/runtime"),
                ("networkRoot", "data/network"),
                ("volumeRoot", "data/volumes"),
            ] {
                match configured.get(setting).and_then(Value::as_str) {
                    Some(path) => containers.push((text(Path::new(path))?, place.into())),
                    None if setting == "volumeRoot" => {}
                    None => {
                        return Err(refused(format!("{} has no {setting}", executor.display())));
                    }
                }
            }
            let kept: Map<_, _> = configured
                .into_iter()
                .filter(|(name, _)| KEPT.contains(&name.as_str()))
                .collect();
            settings = Some(Value::from(kept).to_string());
        }
        _ => {
            return Err(refused(
                "--adopt needs executor, queue and imageDisk together, or none of them",
            ));
        }
    }
    Ok(Takeover {
        state: text(&setup.state)?,
        containers,
        settings,
    })
}

fn text(path: &Path) -> Result<String, Failure> {
    path.to_str()
        .filter(|_| path.is_absolute())
        .map(|path| path.trim_end_matches('/').to_owned())
        .ok_or_else(|| {
            refused(format!(
                "--adopt needs absolute paths, not {}",
                path.display()
            ))
        })
}

/// The first of these paths that a rename cannot bring to `new`.
fn elsewhere<'a>(paths: &'a [PathBuf], new: &Path) -> Option<&'a PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let device = |path: &Path| std::fs::metadata(path).map(|entry| entry.dev()).ok();
    let new = device(new);
    // The installer names a path that is not there.
    paths
        .iter()
        .find(|path| device(path).is_some_and(|device| Some(device) != new))
}

/// Who still uses one of these paths, and which one.
fn user_of(paths: &[PathBuf]) -> Option<(String, PathBuf)> {
    let below = |used: &Path| paths.iter().find(|path| used.starts_with(path)).cloned();
    for process in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let process = process.path();
        for file in std::fs::read_dir(process.join("fd"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let used = std::fs::read_link(file.path()).ok();
            if let Some(path) = used.and_then(|used| below(&used)) {
                let groups = std::fs::read_to_string(process.join("cgroup")).unwrap_or_default();
                let name = std::fs::read_to_string(process.join("comm")).unwrap_or_default();
                return Some((service(&groups).unwrap_or(name.trim()).to_owned(), path));
            }
        }
    }
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    if let Some(path) = mounts
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .find_map(|point| below(Path::new(point)))
    {
        return Some(("A mounted file system".into(), path));
    }
    for device in std::fs::read_dir("/sys/block")
        .into_iter()
        .flatten()
        .flatten()
    {
        let file = std::fs::read_to_string(device.path().join("loop/backing_file"));
        if let Some(path) = file.ok().and_then(|file| below(Path::new(file.trim_end()))) {
            return Some(("A mounted disk image".into(), path));
        }
    }
    None
}

/// The systemd service that a process belongs to.
fn service(groups: &str) -> Option<&str> {
    groups
        .lines()
        .flat_map(|line| line.rsplit('/'))
        .find(|name| name.ends_with(".service"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn planned(setup: Value, executor: &Value) -> Result<Takeover, String> {
        let setup = serde_json::from_value(setup).map_err(|error| error.to_string())?;
        takeover(setup, |path| {
            assert_eq!(path, Path::new("/srv/node/executor.json"));
            Ok(executor.to_string().into_bytes())
        })
        .map_err(|error| error.to_string())
    }

    #[test]
    fn an_executor_keeps_what_its_records_depend_on() {
        let setup = json!({
            "state": "/srv/node/state/",
            "executor": "/srv/node/executor.json",
            "queue": "/srv/node/queue",
            "imageDisk": "/srv/node/images.ext4",
        });
        let executor = json!({
            "organisation": "00000000-0000-4000-8000-000000000001",
            "range": {"base": "10.90.0.0", "prefix": 24, "project_prefix": 28},
            "runtimeRoot": "/srv/node/runtime",
            "networkRoot": "/srv/node/network",
            "volumeRoot": "/srv/node/volumes",
            "imageRoot": "/srv/node/images",
            "cpuMillis": 500,
            "ctr": {"path": "/opt/ctr", "sha256": "00"},
        });
        let plan = planned(setup.clone(), &executor).unwrap();
        assert_eq!(plan.state, "/srv/node/state");
        let places: Vec<_> = plan
            .containers
            .iter()
            .map(|(from, place)| (from.as_str(), place.as_str()))
            .collect();
        assert_eq!(
            places,
            [
                ("/srv/node/queue", "queue"),
                ("/srv/node/images.ext4", "cache.ext4"),
                ("/srv/node/runtime", "data/runtime"),
                ("/srv/node/network", "data/network"),
                ("/srv/node/volumes", "data/volumes"),
            ]
        );
        let kept: Value = serde_json::from_str(&plan.settings.unwrap()).unwrap();
        assert_eq!(kept["range"]["base"], "10.90.0.0");
        assert_eq!(kept["cpuMillis"], 500);
        // The new setup brings its own programs and directories.
        assert!(kept.get("ctr").is_none() && kept.get("runtimeRoot").is_none());

        let broken = json!({"networkRoot": "/srv/node/network"});
        let message = planned(setup, &broken).unwrap_err();
        assert!(message.ends_with("has no runtimeRoot"), "{message}");
    }

    #[test]
    fn a_node_changes_hands_without_containers_only() {
        let directory = tempfile::tempdir().unwrap();
        let queue = directory.path();
        let write = |name: &str, row: Value| {
            std::fs::write(queue.join(name), row.to_string()).unwrap();
        };
        let refusal = |turn| {
            without_containers(queue, turn)
                .map_err(|error| error.to_string())
                .err()
        };
        // A queue without containers has records of its own.
        write("control-trust.json", json!({}));
        assert_eq!(refusal(Turn::TakeOver), None);
        assert!(without_containers(&queue.join("moved"), Turn::TakeOver).is_ok());

        let intent = |name: &str, service: &str| {
            json!({"dispatch": {
                "spec": {"name": name},
                "work": {"object": {
                    "id": service,
                    "collection": {"project": {"organisationId": "org", "projectId": "shop"}},
                }},
            }})
        };
        write("7-intent.json", intent("web", "service-a"));
        write("7-execution.json", json!({"done": false}));
        write("8-intent.json", intent("db", "service-b"));
        write("9-intent.json", intent("old", "service-c"));
        write("9-execution.json", json!({"done": true}));
        let message = refusal(Turn::TakeOver).unwrap();
        assert!(message.contains(": web, db.\n"), "{message}");
        for verb in ["stop", "start"] {
            for service in ["service-a", "service-b"] {
                let command = format!(
                    "canaveral permanent --organisation org --project shop service {verb} {service}\n"
                );
                assert!(message.contains(&command), "{message}");
            }
        }
        assert!(!message.contains("service-c"), "{message}");
        assert!(message.contains("disable the services of the earlier setup"));
        assert!(
            refusal(Turn::GiveBack)
                .unwrap()
                .contains("Enable the services of the earlier setup")
        );

        // The executor confirmed that both are gone.
        write("7-execution.json", json!({"done": true}));
        write("8-execution.json", json!({"done": true}));
        assert_eq!(refusal(Turn::GiveBack), None);
        // Whatever cannot be read may still be a container.
        std::fs::write(queue.join("10-execution.json"), "torn").unwrap();
        assert!(refusal(Turn::TakeOver).unwrap().contains("container 10"));
    }

    #[test]
    fn half_a_setup_is_refused() {
        let none = json!({});
        assert!(planned(json!({"state": "/srv/node/state"}), &none).is_ok());
        for (setup, reason) in [
            (json!({"state": "node/state"}), "absolute paths"),
            (json!({"state": "/a", "queue": "/b"}), "or none of them"),
            (json!({"state": "/a", "other": "/b"}), "unknown field"),
        ] {
            let message = planned(setup, &none).unwrap_err();
            assert!(message.contains(reason), "{message}");
        }
    }

    #[test]
    fn data_on_another_file_system_is_refused_before_it_moves() {
        let directory = tempfile::tempdir().unwrap();
        let own = directory.path().join("state");
        std::fs::create_dir(&own).unwrap();
        let mut paths = vec![own, directory.path().join("absent")];
        assert_eq!(elsewhere(&paths, directory.path()), None);
        paths.push("/proc/self".into());
        assert_eq!(
            elsewhere(&paths, directory.path()),
            Some(&"/proc/self".into())
        );
    }

    #[test]
    fn a_process_that_holds_a_file_is_named() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap();
        let paths = [path.clone()];
        assert_eq!(user_of(&paths), None);
        let file = std::fs::File::create(path.join("lock")).unwrap();
        let (_, used) = user_of(&paths).unwrap();
        assert_eq!(used, path);
        drop(file);
        assert_eq!(user_of(&paths), None);
        let groups = "0::/system.slice/node-serve.service/part\n";
        assert_eq!(service(groups), Some("node-serve.service"));
        assert_eq!(service("0::/user.slice/session-1.scope\n"), None);
    }
}
