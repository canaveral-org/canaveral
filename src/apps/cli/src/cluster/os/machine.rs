//! Shows the machines that started from this user's install media, and installs
//! Canaveral OS on one disk of one of them.

use super::{
    link::{find, Link, PORT},
    medium::Record,
    problem, Failure,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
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
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    join: Option<&'a str>,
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
    refused: Option<String>,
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
    find(records, Ipv4Addr::BROADCAST, PORT).map_err(|error| {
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
    pub name: String,
    pub erase: bool,
    pub join: Option<String>,
    pub address: Option<IpAddr>,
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
    if !disk.contents.blank && !order.erase {
        return Err(problem(format!(
            "this erases everything on {} ({}, {} GB). Add --erase if that is right",
            disk.name,
            disk.model,
            disk.bytes / 1_000_000_000
        )));
    }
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
        name: &order.name,
        join: order.join.as_deref(),
    };
    let away = |error: std::io::Error| {
        problem(format!(
            "lost the machine: {error}. The installation goes on without this computer. See how it \
             goes with `canaveral os machines`"
        ))
    };
    seen.link.send(&Request::Install { plan }).map_err(away)?;
    let mut said = String::new();
    loop {
        let progress = match seen.link.receive().map_err(away)? {
            Reply::Progress(progress) => progress,
            Reply::Problem(refusal) => return Err(problem(refusal.message)),
            Reply::Description(_) => continue,
        };
        if progress.stage != said {
            eprintln!("{}: {}", order.name, progress.stage);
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
                    "machine": seen.about.identity, "name": order.name, "stage": said,
                    "joins": order.join.is_some(),
                });
                if let Some(warning) = progress.warning {
                    result["warning"] = json!(warning);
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

    fn order(approval: &str, erase: bool) -> Order {
        Order {
            approval: approval.to_owned(),
            name: "node-1".to_owned(),
            erase,
            join: Some("cnv1.abc".to_owned()),
            address: None,
        }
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
        let seen = about("start-1", false);
        let progress = |stage: &str| json!({ "progress": { "stage": stage, "disk": "SN1" } });
        let answers = vec![
            seen.clone(),
            progress("writing"),
            progress("writing"),
            progress("restarting"),
        ];
        let (said, told) = run(answers, &order(&approval_of(&seen), true));
        assert_eq!(said.unwrap()["stage"], "restarting");
        assert_eq!(
            told,
            [
                json!({ "do": "describe" }),
                json!({ "do": "install", "plan": {
                    "start": "start-1", "machine": "machine-1", "release": "7", "name": "node-1",
                    "join": "cnv1.abc",
                    "disk": { "id": "SN1", "bytes": 64_000_000_000u64, "contents": "d1", "erase": true },
                }}),
            ]
        );
    }

    #[test]
    fn nothing_is_asked_of_a_machine_that_changed_or_whose_disk_is_not_empty() {
        let seen = approval_of(&about("start-1", false));
        let (said, told) = run(vec![about("start-2", false)], &order(&seen, true));
        assert!(said
            .unwrap_err()
            .contains("no machine has a disk with the approval"));
        assert_eq!(told, [json!({ "do": "describe" })]);

        let (said, told) = run(vec![about("start-1", false)], &order(&seen, false));
        assert!(said.unwrap_err().contains("--erase"));
        assert_eq!(told, [json!({ "do": "describe" })]);
    }

    #[test]
    fn a_refusal_of_the_machine_is_shown() {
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
                &order(&approval_of(&seen), false),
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
