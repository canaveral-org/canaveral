//! Shows the machines that started from this user's install media, and installs
//! Canaveral OS on one disk of one of them.

use super::{
    link::{find, networks, Link, PORT},
    medium::Record,
    problem,
    reach::Reach,
    recovery, Failure, Track,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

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

/// Every machine that proves that it started from one of these media.
fn look(records: &[Record], places: Vec<(usize, SocketAddr)>) -> Vec<Seen> {
    let mut seen: Vec<Seen> = Vec::new();
    for (which, address) in places {
        let Ok(mut link) = Link::open(&records[which], address) else {
            continue;
        };
        if let Ok(Reply::Description(about)) = link
            .send(&Request::Describe)
            .and_then(|()| link.receive::<Reply>())
        {
            // One machine can answer on several addresses.
            if !seen.iter().any(|other| other.about.start == about.start) {
                seen.push(Seen {
                    record: which,
                    address,
                    link,
                    about: *about,
                });
            }
        }
    }
    seen
}

pub(super) fn list(directory: &Path, address: Option<IpAddr>) -> Result<Value, Failure> {
    let records = records(directory)?;
    let items: Vec<_> = look(&records, places(&records, address)?)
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
    install_at(&records, places, order)
}

fn install_at(
    records: &[Record],
    places: Vec<(usize, SocketAddr)>,
    order: &Order,
) -> Result<Value, Failure> {
    let mut found = Vec::new();
    for seen in look(records, places) {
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
        return Err(problem(format!(
            "no machine has a disk with the approval {}. It changes when the machine starts again \
             or the disk changes. Look again with `canaveral os machines`",
            order.approval
        )));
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
    let away = |error: std::io::Error| {
        problem(format!(
            "lost the machine: {error}. The installation goes on without this computer. See how it \
             goes with `canaveral os machines`"
        ))
    };
    seen.link.send(&Request::Install { plan }).map_err(away)?;
    let mut said = String::new();
    let mut known: Option<(String, String)> = None;
    loop {
        let progress = match seen.link.receive() {
            Ok(Reply::Progress(progress)) => progress,
            Ok(Reply::Problem(refusal)) => return Err(problem(refusal.message)),
            Ok(Reply::Description(_)) => continue,
            Err(error) => {
                // It gets the key also when nobody watches.
                if let Some((id, key)) = &known {
                    reach.save(id, key, name)?;
                }
                return Err(away(error));
            }
        };
        if let (Some(id), Some(key)) = (progress.machine_id, progress.machine_key) {
            known = Some((id, key));
        }
        if progress.stage != said {
            eprintln!("{}: {}", name.unwrap_or("the machine"), progress.stage);
            said.clone_from(&progress.stage);
        }
        match (progress.stage.as_str(), progress.problem) {
            ("refused" | "failed", refusal) => {
                return Err(problem(refusal.map_or_else(
                    || "the machine did not say what went wrong".to_owned(),
                    |refusal| refusal.message,
                )));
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
                    match reach.save(id, key, name) {
                        Ok(path) => result["directAccessFile"] = json!(path),
                        Err(error) => warnings.push(error.to_string()),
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
    use crate::cli::os::link::tests::{answer, record};
    use std::net::TcpListener;

    fn about(start: &str, blank: bool) -> Value {
        json!({ "description": {
            "medium": "aa", "start": start, "release": "7", "identity": "machine-1",
            "machine": { "product": "Example" },
            "disks": [
                { "id": "SN1", "name": "sda", "model": "Example Disk", "bytes": 64_000_000_000u64,
                  "connection": "SATA", "contents": { "blank": blank, "digest": "d1", "partitions": [] } },
                { "id": "SN2", "name": "sdb", "model": "Stick", "bytes": 16_000_000_000u64,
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
        let said = install_at(&[record], vec![(0, place)], order);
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
        assert!(!told[1]
            .to_string()
            .contains(access["operator"].as_str().unwrap()));
        assert_eq!(
            told,
            [
                json!({ "do": "describe" }),
                json!({ "do": "install", "plan": {
                    "start": "start-1", "machine": "machine-1", "release": "7",
                    "data": { "new": { "name": "node-1", "join": "cnv1.abc", "track": "stable",
                        "operatorKeys": [line] } },
                    "disk": { "id": "SN1", "bytes": 64_000_000_000u64, "contents": "d1", "erase": true },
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
        assert!(said
            .unwrap_err()
            .contains("no machine has a disk with the approval"));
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

        let (said, told) = run(vec![seen.clone(), named("writing")], &order);
        assert!(said.unwrap_err().contains("lost the machine"));
        assert!(path.exists());
        let line = told[1]["plan"]["data"]["new"]["operatorKeys"][0].clone();
        assert!(line.as_str().unwrap().starts_with("ed25519 "));

        // The machine is installed, even if this computer cannot keep the key.
        let blocked = folder.path().join("blocked");
        fs::create_dir_all(blocked.join(format!("{}.new", "ab".repeat(16)))).unwrap();
        let order = Order {
            machines: blocked,
            ..order
        };
        let (said, _) = run(vec![seen, named("restarting")], &order);
        let said = said.unwrap();
        assert!(said["warning"]
            .as_str()
            .unwrap()
            .contains("cannot save the key"));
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
        assert!(look(&[mine], vec![(0, place)]).is_empty());
        assert_eq!(machine.join().unwrap(), [json!(null); 0]);
    }
}
