//! Shows the machines that started from this user's install media, and installs
//! Canaveral OS on one disk of one of them.

use super::{
    Failure, Track,
    link::{Link, PORT, SILENCE, find, networks},
    medium::Record,
    problem,
    reach::Reach,
    recovery,
};
use crate::cli::render::safe;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// Fewer than the number of strangers that a machine lets wait at its door.
const AT_ONCE: usize = 48;
/// A machine hangs up when its operator is silent for a minute. So all of them
/// have to be asked before that, however many strangers answer.
const ASKING: Duration = Duration::from_secs(20);
/// Time to look at every disk, also one that has to start turning first.
const DESCRIBING: Duration = Duration::from_secs(30);
/// The same for a machine that the operator named, which may have many disks.
const DESCRIBING_ALONE: Duration = Duration::from_secs(300);

#[derive(Serialize)]
#[serde(tag = "do", rename_all = "camelCase")]
enum Request<'a> {
    Describe,
    Install { plan: Plan<'a> },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Plan<'a> {
    start: &'a str,
    machine: &'a str,
    disk: Target<'a>,
    release: &'a str,
    data: PlanData<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum PlanData<'a> {
    #[serde(rename_all = "camelCase")]
    New {
        name: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        join: Option<&'a str>,
        track: Track,
        #[serde(skip_serializing_if = "Option::is_none")]
        recovery_key: Option<String>,
        operator_keys: [String; 1],
    },
    #[serde(rename_all = "camelCase")]
    Keep {
        recovery_keys: Vec<String>,
        operator_keys: [String; 1],
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Target<'a> {
    id: &'a str,
    bytes: u64,
    contents: &'a str,
    erase: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Reply {
    Description(Box<Description>),
    Progress(Progress),
    Problem(Problem),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Description {
    start: String,
    release: String,
    identity: String,
    machine: Value,
    disks: Vec<MachineDisk>,
    progress: Progress,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MachineDisk {
    id: String,
    name: String,
    model: String,
    bytes: u64,
    connection: String,
    contents: Contents,
    /// It holds a Canaveral OS machine whose data can stay.
    state: Option<State>,
    refused: Option<String>,
}

#[derive(Deserialize)]
struct State {
    encrypted: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contents {
    blank: bool,
    digest: String,
    #[serde(default)]
    filesystem: String,
    partitions: Vec<Value>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    problem: Option<Problem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    /// From the first write on, what to recognise the machine by later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine_key: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Problem {
    code: String,
    message: String,
}

/// The machine at an address, as it is now.
struct Seen {
    record: usize,
    address: SocketAddr,
    link: Link,
    about: Description,
}

/// Stands for everything that the person saw about this disk: the machine, its
/// current start, the release, and what is on the disk. It is another word as
/// soon as one of them changes, so an old approval fits nothing.
fn approval(about: &Description, disk: &MachineDisk) -> String {
    let mut digest = Sha256::new();
    for part in [
        &about.start,
        &about.identity,
        &about.release,
        &disk.id,
        &disk.bytes.to_string(),
        &disk.contents.digest,
    ] {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }
    super::hex(&digest.finalize()[..8])
}

fn records(directory: &Path) -> Result<Vec<Record>, Failure> {
    let mut paths: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    paths.sort();
    let records: Vec<_> = paths
        .iter()
        .filter_map(|path| serde_json::from_slice(&fs::read(path).ok()?).ok())
        .collect();
    if records.is_empty() {
        return Err(problem(
            "you have made no install medium on this computer. Make one with `canaveral os medium`"
                .to_owned(),
        ));
    }
    Ok(records)
}

/// Where to look for machines, and for which medium.
fn places(
    records: &[Record],
    address: Option<IpAddr>,
) -> Result<Vec<(usize, SocketAddr)>, Failure> {
    if let Some(address) = address {
        let address = SocketAddr::new(address, PORT);
        return Ok((0..records.len()).map(|which| (which, address)).collect());
    }
    find(records, &networks(), PORT).map_err(|error| {
        problem(format!(
            "cannot ask the local network for machines: {error}. Name the machine with --address"
        ))
    })
}

fn ask(record: &Record, address: SocketAddr, limit: Duration) -> io::Result<(Link, Description)> {
    let mut link = Link::open(record, address)?;
    link.send(&Request::Describe)?;
    let reply = link.receive(limit).map_err(|error| match error.kind() {
        io::ErrorKind::TimedOut if limit < DESCRIBING_ALONE => io::Error::other(
            "it still looks at its disks. Name it with --address to give it more time",
        ),
        _ => error,
    })?;
    match reply {
        Reply::Description(about) => Ok((link, *about)),
        Reply::Problem(refusal) => Err(io::Error::other(refusal.message)),
        Reply::Progress(_) => Err(io::Error::other("it did not say what it is")),
    }
}

fn patience(named: bool) -> Duration {
    if named { DESCRIBING_ALONE } else { DESCRIBING }
}

/// Every machine that proves that it started from one of these media, and what
/// went wrong at the other addresses. All are asked at the same time, so that
/// nobody who dawdles hides the others.
fn look(
    records: &[Record],
    places: &[(usize, SocketAddr)],
    limit: Duration,
) -> (Vec<Seen>, Vec<String>) {
    let end = Instant::now() + ASKING;
    let (next, answers) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|scope| {
        for _ in 0..places.len().min(AT_ONCE) {
            scope.spawn(|| {
                loop {
                    let number = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(which, address)) = places.get(number) else {
                        break;
                    };
                    let answer = if Instant::now() < end {
                        ask(&records[which], address, limit)
                    } else {
                        Err(io::Error::other("too many others answered before it"))
                    };
                    let mut answers = answers.lock().expect("no thread panics");
                    answers.push((number, answer));
                }
            });
        }
    });
    let mut answers = answers.into_inner().expect("no thread panics");
    answers.sort_by_key(|(number, _)| *number);

    let mut seen: Vec<Seen> = Vec::new();
    let mut silent = Vec::new();
    for (number, answer) in answers {
        let (record, address) = places[number];
        match answer {
            Ok((link, about)) => {
                // One machine can answer on several addresses.
                if !seen.iter().any(|other| other.about.start == about.start) {
                    seen.push(Seen {
                        record,
                        address,
                        link,
                        about,
                    });
                }
            }
            Err(error) => silent.push((address, error)),
        }
    }
    // A machine started from one medium, so it does not know the others.
    let mut problems: Vec<_> = silent
        .into_iter()
        .filter(|(address, _)| !seen.iter().any(|seen| seen.address == *address))
        .map(|(address, error)| format!("{}: {error}", address.ip()))
        .collect();
    problems.sort();
    problems.dedup();
    if problems.len() > 5 {
        let more = problems.len() - 5;
        problems.truncate(5);
        problems.push(format!("and {more} more"));
    }
    (seen, problems)
}

pub(super) fn list(directory: &Path, address: Option<IpAddr>) -> Result<Value, Failure> {
    let records = records(directory)?;
    list_at(&records, &places(&records, address)?, address.is_some())
}

fn list_at(
    records: &[Record],
    places: &[(usize, SocketAddr)],
    named: bool,
) -> Result<Value, Failure> {
    let (seen, problems) = look(records, places, patience(named));
    if named && seen.is_empty() {
        return Err(problem(format!(
            "no machine of yours answers there. {}",
            problems.join(". ")
        )));
    }
    for problem in problems {
        eprintln!("cannot use an answer from {}", safe(&problem));
    }
    let items: Vec<_> = seen
        .iter()
        .map(|seen| {
            let about = &seen.about;
            let disks: Vec<_> = about
                .disks
                .iter()
                .map(|disk| {
                    let mut item = json!({
                        "name": disk.name, "id": disk.id, "model": disk.model, "bytes": disk.bytes,
                        "connection": disk.connection, "blank": disk.contents.blank,
                        "partitions": disk.contents.partitions,
                    });
                    if !disk.contents.filesystem.is_empty() {
                        item["filesystem"] = json!(disk.contents.filesystem);
                    }
                    if let Some(state) = &disk.state {
                        item["keepable"] = json!({ "encrypted": state.encrypted });
                    }
                    match &disk.refused {
                        Some(reason) => item["refused"] = json!(reason),
                        None => item["approval"] = json!(approval(about, disk)),
                    }
                    item
                })
                .collect();
            json!({
                "address": seen.address.ip(), "medium": records[seen.record].id,
                "release": about.release, "identity": about.identity, "machine": about.machine,
                "disks": disks, "progress": about.progress,
            })
        })
        .collect();
    Ok(json!({ "items": items }))
}

pub(super) struct Order {
    pub approval: String,
    pub erase: bool,
    pub data: Data,
    pub address: Option<IpAddr>,
    /// The folder with the recovery keys that were made on this computer.
    pub recovery_keys: PathBuf,
    /// The folder with the keys that reach each machine directly.
    pub machines: PathBuf,
}

pub(super) enum Data {
    New {
        name: String,
        join: Option<String>,
        track: Track,
    },
    Keep {
        recovery_key: Option<String>,
    },
}

pub(super) fn install(directory: &Path, order: &Order) -> Result<Value, Failure> {
    let records = records(directory)?;
    let places = places(&records, order.address)?;
    install_at(&records, &places, order)
}

fn install_at(
    records: &[Record],
    places: &[(usize, SocketAddr)],
    order: &Order,
) -> Result<Value, Failure> {
    let mut found = Vec::new();
    let (seen, problems) = look(records, places, patience(order.address.is_some()));
    for seen in seen {
        let disk = seen
            .about
            .disks
            .iter()
            .position(|disk| approval(&seen.about, disk) == order.approval);
        if let Some(disk) = disk {
            found.push((seen, disk));
        }
    }
    let Some((mut seen, disk)) = found.pop() else {
        let mut message = format!(
            "no machine has a disk with the approval {}. It changes when the machine starts again \
             or the disk changes. Look again with `canaveral os machines`",
            order.approval
        );
        if !problems.is_empty() {
            message += &format!(". Other answers were of no use: {}", problems.join(". "));
        }
        return Err(problem(message));
    };
    if !found.is_empty() {
        return Err(problem(
            "two machines have the same approval. Turn one of them off".to_owned(),
        ));
    }
    let about = &seen.about;
    let disk = &about.disks[disk];
    let called = format!(
        "{} ({}, {} GB)",
        disk.name,
        disk.model,
        disk.bytes / 1_000_000_000
    );
    let mut key_file = None;
    let reach;
    let (name, encrypted, data) = match &order.data {
        Data::New { name, join, track } => {
            if !disk.contents.blank && !order.erase {
                return Err(problem(format!(
                    "this erases everything on {called}. Add --erase if that is right"
                )));
            }
            let encrypted = about.machine["tpm"] == true;
            let recovery_key = if encrypted {
                let (key, path) =
                    recovery::create(&order.recovery_keys, &order.approval, name, &disk.id)?;
                key_file = Some(path);
                Some(key)
            } else {
                None
            };
            reach = Reach::create(&order.machines, &order.approval)?;
            let data = PlanData::New {
                name,
                join: join.as_deref(),
                track: *track,
                recovery_key,
                operator_keys: [reach.line()],
            };
            (Some(name.as_str()), encrypted, data)
        }
        Data::Keep { recovery_key } => {
            let Some(state) = &disk.state else {
                return Err(problem(format!(
                    "{called} does not hold a Canaveral OS machine, so there is nothing to keep"
                )));
            };
            let recovery_keys = match recovery_key {
                _ if !state.encrypted => Vec::new(),
                Some(key) => vec![key.clone()],
                None => recovery::for_disk(&order.recovery_keys, &disk.id),
            };
            if state.encrypted && recovery_keys.is_empty() {
                return Err(problem(format!(
                    "the data on {called} is encrypted, and this computer has no recovery key for \
                     it. Give the key with --recovery-key-file"
                )));
            }
            reach = Reach::create(&order.machines, &order.approval)?;
            let data = PlanData::Keep {
                recovery_keys,
                operator_keys: [reach.line()],
            };
            (None, state.encrypted, data)
        }
    };
    let plan = Plan {
        start: &about.start,
        machine: &about.identity,
        disk: Target {
            id: &disk.id,
            bytes: disk.bytes,
            contents: &disk.contents.digest,
            erase: order.erase,
        },
        release: &about.release,
        data,
    };
    let lost = |error: io::Error, stage: &str, unsaved: Option<&str>| {
        let mut message = format!("lost the machine: {error}. ");
        message += if stage.is_empty() {
            "Nobody knows whether it got the order. See with `canaveral os machines` whether it is \
             being installed"
        } else {
            "The installation goes on without this computer. See how it goes with `canaveral os \
             machines`"
        };
        if let Some(path) = &key_file {
            message += &format!(". The recovery key for its data is in {}", path.display());
        }
        if let Some(unsaved) = unsaved {
            message += &format!(". Also, {unsaved}");
        }
        problem(message)
    };
    let mut said = String::new();
    seen.link
        .send(&Request::Install { plan })
        .map_err(|error| lost(error, &said, None))?;
    let mut known: Option<(String, String)> = None;
    let (mut saved, mut unsaved) = (None, None);
    loop {
        let progress = match seen.link.receive(SILENCE) {
            Ok(Reply::Progress(progress)) => progress,
            Ok(Reply::Problem(refusal)) => return Err(problem(refusal.message)),
            Ok(Reply::Description(_)) => continue,
            Err(error) => return Err(lost(error, &said, unsaved.as_deref())),
        };
        if known.is_none() {
            if let (Some(id), Some(key)) = (progress.machine_id, progress.machine_key) {
                // Now, because it gets the key also when nobody watches the rest.
                match reach.save(&id, &key, name) {
                    Ok(path) => saved = Some(path),
                    Err(error) => unsaved = Some(error.to_string()),
                }
                known = Some((id, key));
            }
        }
        if progress.stage != said {
            let name = name.unwrap_or("the machine");
            eprintln!("{}: {}", safe(name), safe(&progress.stage));
            said.clone_from(&progress.stage);
        }
        match (progress.stage.as_str(), progress.problem) {
            ("refused" | "failed", refusal) => {
                let mut message = refusal.map_or_else(
                    || "the machine did not say what went wrong".to_owned(),
                    |refusal| refusal.message,
                );
                if let (Some((id, _)), Some(_)) = (&known, &saved) {
                    if let Err(error) = reach.take_back(id) {
                        message += &format!(". {error}");
                    }
                }
                return Err(problem(message));
            }
            ("restarting", _) => {
                let mut result = json!({
                    "machine": seen.about.identity, "stage": said, "encrypted": encrypted,
                });
                match &order.data {
                    Data::New { name, join, .. } => {
                        result["name"] = json!(name);
                        result["joins"] = json!(join.is_some());
                    }
                    Data::Keep { .. } => result["dataKept"] = json!(true),
                }
                if let Some(path) = key_file {
                    result["recoveryKeyFile"] = json!(path);
                }
                let mut warnings: Vec<_> = progress.warning.into_iter().collect();
                if let Some((id, key)) = &known {
                    result["id"] = json!(id);
                    // The machine is installed, whatever happens here.
                    let saved = saved.map_or_else(|| reach.save(id, key, name), Ok);
                    let finished = saved.and_then(|path| {
                        result["directAccessFile"] = json!(path);
                        reach.finish()
                    });
                    if let Err(error) = finished {
                        warnings.push(error.to_string());
                    }
                }
                if !warnings.is_empty() {
                    result["warning"] = json!(warnings.join(". "));
                }
                return Ok(result);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::os::link::tests::{answer, dawdler, record};
    use std::net::TcpListener;

    fn about(start: &str, blank: bool) -> Value {
        json!({ "description": {
            "medium": "aa", "start": start, "release": "7", "identity": "machine-1",
            "machine": { "product": "Example" },
            "disks": [
                { "id": "SN1", "name": "sda", "model": "Example Disk", "bytes": 64_000_000_000_u64,
                  "connection": "SATA", "contents": { "blank": blank, "digest": "d1", "partitions": [] } },
                { "id": "SN2", "name": "sdb", "model": "Stick", "bytes": 16_000_000_000_u64,
                  "connection": "USB", "refused": "this machine started from it",
                  "contents": { "blank": false, "digest": "d2", "partitions": [] } },
            ],
            "progress": { "stage": "waiting" },
        }})
    }

    fn order(folder: &Path, approval: &str, erase: bool) -> Order {
        Order {
            approval: approval.to_owned(),
            erase,
            data: Data::New {
                name: "node-1".to_owned(),
                join: Some("cnv1.abc".to_owned()),
                track: Track::Stable,
            },
            address: None,
            recovery_keys: PathBuf::from("/nowhere"),
            machines: folder.join("machines"),
        }
    }

    fn progress(stage: &str) -> Value {
        json!({ "progress": { "stage": stage, "disk": "SN1" } })
    }

    /// The same from a machine that chose its name and key.
    fn named(stage: &str) -> Value {
        json!({ "progress": { "stage": stage, "disk": "SN1",
            "machineId": "ab".repeat(16), "machineKey": "cd".repeat(32) } })
    }

    fn approval_of(about: &Value) -> String {
        let about: Description = serde_json::from_value(about["description"].clone()).unwrap();
        approval(&about, &about.disks[0])
    }

    /// Runs the order against a machine that gives these answers, and returns
    /// what the person reads and what the machine was told.
    fn run(answers: Vec<Value>, order: &Order) -> (Result<Value, String>, Vec<Value>) {
        let (record, medium) = record("aa");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let place = listener.local_addr().unwrap();
        let machine = answer(listener, &record, &medium, answers);
        let said = install_at(&[record], &[(0, place)], order);
        (
            said.map_err(|failure| failure.to_string()),
            machine.join().unwrap(),
        )
    }

    #[test]
    fn the_machine_gets_exactly_what_was_approved() {
        let folder = tempfile::tempdir().unwrap();
        let seen = about("start-1", false);
        let answers = vec![
            seen.clone(),
            progress("checking"),
            named("writing"),
            named("writing"),
            named("restarting"),
        ];
        let order = order(folder.path(), &approval_of(&seen), true);
        let (said, told) = run(answers, &order);
        let said = said.unwrap();
        assert_eq!(said["stage"], "restarting");
        assert_eq!(said["encrypted"], false);
        assert_eq!(said["warning"], json!(null));
        let access: Value =
            serde_json::from_slice(&fs::read(said["directAccessFile"].as_str().unwrap()).unwrap())
                .unwrap();
        assert_eq!(access["name"], "node-1");
        assert_eq!(access["machine"], "cd".repeat(32));
        let line = &told[1]["plan"]["data"]["new"]["operatorKeys"][0];
        assert!(
            !told[1]
                .to_string()
                .contains(access["operator"].as_str().unwrap())
        );
        assert_eq!(
            told,
            [
                json!({ "do": "describe" }),
                json!({ "do": "install", "plan": {
                    "start": "start-1", "machine": "machine-1", "release": "7",
                    "data": { "new": { "name": "node-1", "join": "cnv1.abc", "track": "stable",
                        "operatorKeys": [line] } },
                    "disk": { "id": "SN1", "bytes": 64_000_000_000_u64, "contents": "d1", "erase": true },
                }}),
            ]
        );
    }

    #[test]
    fn a_machine_with_a_chip_gets_a_key_that_was_saved_first() {
        let keys = tempfile::tempdir().unwrap();
        let mut seen = about("start-1", true);
        seen["description"]["machine"]["tpm"] = json!(true);
        let mut order = order(keys.path(), &approval_of(&seen), false);
        order.recovery_keys = keys.path().to_owned();
        let answers = vec![seen.clone(), progress("restarting")];
        let (said, told) = run(answers, &order);
        let said = said.unwrap();
        assert_eq!(said["encrypted"], true);
        let path = said["recoveryKeyFile"].as_str().unwrap();
        let key = recovery::read(Path::new(path)).unwrap();
        assert_eq!(told[1]["plan"]["data"]["new"]["recoveryKey"], json!(key));
        assert!(!said.to_string().contains(&key));

        // Without a place for the key, the machine gets no order.
        order.recovery_keys = PathBuf::from(path).join("inside-a-file");
        let (said, told) = run(vec![seen], &order);
        assert!(said.unwrap_err().contains("cannot save the recovery key"));
        assert_eq!(told.len(), 1);
    }

    #[test]
    fn data_is_kept_with_the_keys_of_this_disk() {
        let keys = tempfile::tempdir().unwrap();
        let (key, _) = recovery::create(keys.path(), "1", "node-1", "SN1").unwrap();
        recovery::create(keys.path(), "2", "node-2", "SN2").unwrap();
        let mut seen = about("start-1", false);
        let approval = approval_of(&seen);
        let keep = |recovery_key| Order {
            data: Data::Keep { recovery_key },
            recovery_keys: keys.path().to_owned(),
            ..order(keys.path(), &approval, false)
        };
        let (from_here, given) = (keep(None), keep(Some("given".to_owned())));

        let (said, told) = run(vec![seen.clone()], &from_here);
        assert!(said.unwrap_err().contains("there is nothing to keep"));
        assert_eq!(told.len(), 1);

        for (encrypted, order, sent) in [
            (true, &from_here, json!([key])),
            (true, &given, json!(["given"])),
            (false, &from_here, json!([])),
        ] {
            seen["description"]["disks"][0]["state"] =
                json!({ "partition": "sda6", "encrypted": encrypted });
            let (said, told) = run(vec![seen.clone(), progress("restarting")], order);
            let said = said.unwrap();
            assert_eq!(
                (&said["dataKept"], &said["encrypted"]),
                (&json!(true), &json!(encrypted))
            );
            let keep = &told[1]["plan"]["data"]["keep"];
            assert_eq!(keep["recoveryKeys"], sent);
            assert_eq!(keep["operatorKeys"].as_array().unwrap().len(), 1);
            assert_eq!(told[1]["plan"]["disk"]["erase"], false);
        }

        let mut elsewhere = keep(None);
        elsewhere.recovery_keys = keys.path().join("missing");
        seen["description"]["disks"][0]["state"]["encrypted"] = json!(true);
        let (said, told) = run(vec![seen], &elsewhere);
        assert!(said.unwrap_err().contains("--recovery-key-file"));
        assert_eq!(told.len(), 1);
    }

    #[test]
    fn nothing_is_asked_of_a_machine_that_changed_or_whose_disk_is_not_empty() {
        let folder = tempfile::tempdir().unwrap();
        let seen = approval_of(&about("start-1", false));
        let order = |erase| order(folder.path(), &seen, erase);
        let (said, told) = run(vec![about("start-2", false)], &order(true));
        assert!(
            said.unwrap_err()
                .contains("no machine has a disk with the approval")
        );
        assert_eq!(told, [json!({ "do": "describe" })]);

        let (said, told) = run(vec![about("start-1", false)], &order(false));
        assert!(said.unwrap_err().contains("--erase"));
        assert_eq!(told, [json!({ "do": "describe" })]);
    }

    #[test]
    fn the_key_of_a_machine_is_kept_also_when_nobody_sees_the_end() {
        let folder = tempfile::tempdir().unwrap();
        let seen = about("start-1", true);
        let order = order(folder.path(), &approval_of(&seen), false);
        let path = order.machines.join(format!("{}.json", "ab".repeat(16)));

        // Before the first write there is no machine that knows the key.
        let (said, _) = run(vec![seen.clone(), progress("checking")], &order);
        assert!(said.unwrap_err().contains("lost the machine"));
        assert!(!path.exists());
        let (said, _) = run(vec![seen.clone(), named("failed")], &order);
        assert!(said.is_err() && !path.exists());

        // It is there from the first write on, whatever comes after it.
        let nonsense = json!({ "problem": { "code": "odd", "message": "Odd." } });
        let (said, told) = run(vec![seen.clone(), named("writing"), nonsense], &order);
        assert_eq!(said.unwrap_err(), "Odd.");
        assert!(path.exists());
        let line = told[1]["plan"]["data"]["new"]["operatorKeys"][0].clone();
        assert!(line.as_str().unwrap().starts_with("ed25519 "));

        // The machine follows an order that it already has, if it is the same.
        let (said, again) = run(vec![seen.clone(), named("writing")], &order);
        assert!(said.unwrap_err().contains("The installation goes on"));
        assert_eq!(again[1], told[1]);
        assert!(path.exists());
        let (said, again) = run(vec![seen.clone(), named("restarting")], &order);
        assert_eq!(said.unwrap()["directAccessFile"], json!(path));
        assert_eq!(again[1], told[1]);
        assert_eq!(fs::read_dir(&order.machines).unwrap().count(), 1);

        // The machine is installed, even if this computer cannot keep the key.
        let blocked = folder.path().join("blocked");
        fs::create_dir_all(blocked.join(format!("{}.new", "ab".repeat(16)))).unwrap();
        let order = Order {
            machines: blocked,
            ..order
        };
        let (said, _) = run(vec![seen.clone(), named("writing")], &order);
        let said = said.unwrap_err();
        assert!(said.contains("lost the machine") && said.contains("cannot save the key"));
        let (said, _) = run(vec![seen, named("restarting")], &order);
        let said = said.unwrap();
        assert!(
            said["warning"]
                .as_str()
                .unwrap()
                .contains("cannot save the key")
        );
        assert_eq!(said["directAccessFile"], json!(null));
    }

    #[test]
    fn a_refusal_of_the_machine_is_shown() {
        let folder = tempfile::tempdir().unwrap();
        let seen = about("start-1", true);
        for (answer, words) in [
            (
                json!({ "problem": { "code": "busy", "message": "It is busy." } }),
                "It is busy.",
            ),
            (
                json!({ "progress": { "stage": "failed",
                    "problem": { "code": "not_installed", "message": "The disk is broken." } } }),
                "The disk is broken.",
            ),
        ] {
            let (said, _) = run(
                vec![seen.clone(), answer],
                &order(folder.path(), &approval_of(&seen), false),
            );
            assert_eq!(said.unwrap_err(), words);
        }
    }

    #[test]
    fn an_approval_fits_one_disk_in_one_state() {
        let first = about("start-1", false);
        let mut others = vec![first.clone(); 5];
        others[0]["description"]["start"] = json!("start-2");
        others[1]["description"]["identity"] = json!("machine-2");
        others[2]["description"]["release"] = json!("8");
        others[3]["description"]["disks"][0]["id"] = json!("SN3");
        others[4]["description"]["disks"][0]["contents"]["digest"] = json!("d3");
        assert_eq!(approval_of(&first), approval_of(&first.clone()));
        for other in others {
            assert_ne!(approval_of(&first), approval_of(&other));
        }
    }

    #[test]
    fn a_machine_with_another_key_is_not_seen() {
        let (mine, _) = record("aa");
        let (theirs, medium) = record("aa");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let place = listener.local_addr().unwrap();
        let machine = answer(listener, &theirs, &medium, vec![about("start-1", true)]);
        // Whoever names an address wants to know what is wrong there.
        let said = list_at(&[mine], &[(0, place)], true);
        let said = said.unwrap_err().to_string();
        assert!(said.contains("127.0.0.1: it did not start"), "{said}");
        assert_eq!(machine.join().unwrap(), [json!(null); 0]);
    }

    #[test]
    fn strangers_who_dawdle_do_not_hide_a_machine() {
        let (record, medium) = record("aa");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let place = listener.local_addr().unwrap();
        let machine = answer(listener, &record, &medium, vec![about("start-1", true)]);
        let mut places: Vec<_> = (0..12).map(|_| (0, dawdler())).collect();
        places.push((0, place));
        let before = Instant::now();
        let said = list_at(&[record], &places, false).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(said["items"][0]["identity"], "machine-1");
        // One after the other, they would take a minute.
        assert!(before.elapsed() < Duration::from_secs(20));
        machine.join().unwrap();
    }

    #[test]
    fn a_machine_that_needs_long_for_its_disks_can_get_more_time() {
        let (record, medium) = record("aa");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let place = listener.local_addr().unwrap();
        // It heard the question, and says nothing.
        let machine = answer(listener, &record, &medium, Vec::new());
        let (seen, problems) = look(&[record], &[(0, place)], Duration::from_millis(300));
        assert!(
            seen.is_empty() && problems[0].contains("--address"),
            "{problems:?}"
        );
        assert_eq!(machine.join().unwrap(), [json!({ "do": "describe" })]);
        assert!(patience(true) > 2 * patience(false));
    }

    #[test]
    fn a_machine_that_cannot_answer_says_why_and_does_not_steer_the_terminal() {
        let folder = tempfile::tempdir().unwrap();
        let seen = about("start-1", true);
        let broken =
            json!({ "problem": { "code": "unreadable", "message": "No disks.\u{1b}[2J" } });
        let order = order(folder.path(), &approval_of(&seen), false);
        let (said, _) = run(vec![broken.clone()], &order);
        let said = said.unwrap_err();
        assert!(said.contains("127.0.0.1: No disks."), "{said}");
        assert!(!said.contains('\u{1b}'));
        let (said, _) = run(vec![seen, broken], &order);
        assert_eq!(said.unwrap_err(), "No disks.\\u{1b}[2J");
    }

    #[test]
    fn an_order_without_an_answer_does_not_claim_that_it_arrived() {
        let keys = tempfile::tempdir().unwrap();
        let mut seen = about("start-1", true);
        seen["description"]["machine"]["tpm"] = json!(true);
        let mut order = order(keys.path(), &approval_of(&seen), false);
        order.recovery_keys = keys.path().join("recovery");
        let (said, _) = run(vec![seen], &order);
        let said = said.unwrap_err();
        assert!(
            said.contains("Nobody knows whether it got the order"),
            "{said}"
        );
        let path = order.recovery_keys.join(format!("{}.json", order.approval));
        assert!(
            path.exists() && said.contains(path.to_str().unwrap()),
            "{said}"
        );
    }
}
