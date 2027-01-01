//! The optional runtimes of a machine: what its release offers, what somebody
//! chose, and why it cannot have one.

use super::fits;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// More than a release offers, and few enough for every answer.
pub const MOST: usize = 32;
/// The runtime that runs containers: services, jobs and databases.
pub const CONTAINERS: &str = "containers";
/// The runtime that runs virtual machines, also those of sandboxes.
pub const VMS: &str = "vms";

/// Replaces the whole choice. It names the start that was seen, so that a late
/// or repeated request does nothing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Choice {
    pub boot_id: Uuid,
    pub operation_id: Uuid,
    pub runtimes: Vec<String>,
}

impl Choice {
    /// Every id becomes a line of a file, so nothing else gets in.
    pub fn valid(&self) -> bool {
        self.runtimes.len() <= MOST
            && self
                .runtimes
                .iter()
                .enumerate()
                .all(|(index, id)| is_id(id) && !self.runtimes[..index].contains(id))
    }
}

/// The name of a runtime, as the system writes it.
pub fn is_id(id: &str) -> bool {
    id.len() <= 40
        && !id.starts_with('-')
        && !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Runtime {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub state: String,
    /// Whether somebody wants it, also when it does not work or has not started.
    pub chosen: bool,
    /// Why it does not work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<Needs>,
    /// Why this machine cannot have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Needs {
    pub virtualization: bool,
    #[serde(rename = "memoryMiB")]
    pub memory_mib: u64,
    #[serde(rename = "diskMiB")]
    pub disk_mib: u64,
}

impl Runtime {
    /// Whether this fits the API contract.
    pub fn valid(&self) -> bool {
        let text = |text: &Option<String>, most| text.as_deref().is_none_or(|t| fits(t, most));
        is_id(&self.id)
            && fits(&self.state, 64)
            && text(&self.title, 64)
            && text(&self.reason, 512)
            && text(&self.unavailable, 512)
            && self
                .needs
                .is_none_or(|needs| needs.memory_mib < 1 << 53 && needs.disk_mib < 1 << 53)
    }
}

#[cfg(target_os = "linux")]
pub(super) use machine::{Has, populated, read};

#[cfg(target_os = "linux")]
mod machine {
    use super::{super::plain, CONTAINERS, MOST, Needs, Runtime, VMS, is_id};
    use serde::Deserialize;
    use std::{fs, path::Path};

    /// What the system writes about its runtimes.
    #[derive(Deserialize)]
    struct Report {
        runtimes: Vec<Entry>,
    }

    #[derive(Deserialize)]
    struct Entry {
        id: String,
        state: String,
        reason: Option<String>,
        description: Option<Description>,
    }

    #[derive(Deserialize)]
    struct Description {
        #[serde(default)]
        title: String,
        #[serde(default)]
        needs: Needs,
    }

    /// What this machine has, in MiB where it is an amount.
    #[derive(Clone, Copy)]
    pub(crate) struct Has {
        pub(crate) virtualization: bool,
        pub(crate) memory: u64,
        pub(crate) disk: u64,
    }

    pub(crate) fn read(
        report: &str,
        choice: Option<&str>,
        has: Has,
    ) -> serde_json::Result<Vec<Runtime>> {
        let report: Report = serde_json::from_str(report)?;
        let mut runtimes: Vec<_> = report
            .runtimes
            .into_iter()
            .filter(|entry| is_id(&entry.id))
            .map(|entry| {
                let chosen = match choice {
                    // A power cut can leave the file empty, which takes nothing out.
                    Some("") => entry.state != "available",
                    choice => chosen(choice).any(|id| id == entry.id),
                };
                let needs = entry.description.as_ref().map(|about| about.needs);
                Runtime {
                    title: entry.description.map(|about| plain(&about.title, 64)),
                    state: plain(&entry.state, 64),
                    chosen,
                    reason: entry.reason.map(|reason| plain(&reason, 512)),
                    needs,
                    // What is there already needs no more room.
                    unavailable: needs
                        .filter(|_| !chosen && entry.state != "active")
                        .and_then(|needs| lacks(needs, has)),
                    id: entry.id,
                }
            })
            .collect();
        // A choice that the system has not looked at yet.
        for id in chosen(choice) {
            if is_id(id) && !runtimes.iter().any(|runtime| runtime.id == id) {
                runtimes.push(Runtime {
                    id: id.into(),
                    title: None,
                    state: "chosen".into(),
                    chosen: true,
                    reason: None,
                    needs: None,
                    unavailable: None,
                });
            }
        }
        runtimes.truncate(MOST);
        Ok(runtimes)
    }

    /// The ids in the file with the choice.
    fn chosen(choice: Option<&str>) -> impl Iterator<Item = &str> {
        choice
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.is_empty())
    }

    /// Why a machine cannot have a runtime, in words that the Console and the
    /// command line show as they are.
    fn lacks(needs: Needs, has: Has) -> Option<String> {
        let mut reasons = Vec::new();
        if needs.virtualization && !has.virtualization {
            reasons.push(
                "It needs hardware virtualization. This machine has none, or its firmware has it turned off."
                    .to_owned(),
            );
        }
        if needs.memory_mib > has.memory {
            reasons.push(format!(
                "It needs {} MiB of memory, and this machine has {} MiB.",
                needs.memory_mib, has.memory
            ));
        }
        if needs.disk_mib > has.disk {
            reasons.push(format!(
                "It needs {} MiB of free disk space, and this machine has {} MiB.",
                needs.disk_mib, has.disk
            ));
        }
        (!reasons.is_empty()).then(|| reasons.join(" "))
    }

    /// What still runs in this runtime, in the words of a message.
    pub(crate) fn populated(root: &Path, id: &str) -> Option<&'static str> {
        let (what, groups): (_, &[_]) = match id {
            CONTAINERS => ("A container", &["canaveral-executor"]),
            VMS => (
                "A virtual machine",
                &["canaveral.slice/canaveral-vm.slice", "canaveral-microvm"],
            ),
            _ => return None,
        };
        groups
            .iter()
            .any(|group| {
                let events = root.join("sys/fs/cgroup").join(group).join("cgroup.events");
                match fs::read_to_string(events) {
                    Ok(text) => text.lines().any(|line| line == "populated 1"),
                    // Without the group nothing runs. What cannot be read may.
                    Err(error) => error.kind() != std::io::ErrorKind::NotFound,
                }
            })
            .then_some(what)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_machine_says_what_it_lacks_for_a_runtime() {
            let report = r#"{"schema":1,"version":"1","runtimes":[
                {"id":"containers","state":"active","description":{"title":"Containers","needs":{"memoryMiB":9000}}},
                {"id":"old","state":"failed","reason":"It broke."},
                {"id":"vms","state":"available","description":{"title":"Virtual\u001b machines","needs":{"virtualization":true,"memoryMiB":1000,"diskMiB":500}}},
                {"id":"../x","state":"available"}]}"#;
            let has = Has {
                virtualization: false,
                memory: 2000,
                disk: 400,
            };
            let found = read(report, Some("containers\nlater\n"), has).unwrap();
            assert!(found.iter().all(Runtime::valid));
            let seen: Vec<_> = found
                .iter()
                .map(|r| (&*r.id, &*r.state, r.chosen))
                .collect();
            assert_eq!(
                seen,
                [
                    ("containers", "active", true),
                    ("old", "failed", false),
                    ("vms", "available", false),
                    ("later", "chosen", true),
                ]
            );
            assert_eq!(found[0].unavailable, None);
            assert_eq!(found[2].title.as_deref(), Some("Virtual  machines"));
            assert_eq!(
                found[2].unavailable.as_deref(),
                Some(
                    "It needs hardware virtualization. This machine has none, or its firmware has it turned off. It needs 500 MiB of free disk space, and this machine has 400 MiB."
                )
            );
            let able = Has {
                virtualization: true,
                disk: 500,
                ..has
            };
            assert_eq!(read(report, None, able).unwrap()[2].unavailable, None);
            // An empty file is what a power cut leaves.
            let kept = read(report, Some(""), able).unwrap();
            assert_eq!(
                kept.iter().map(|r| r.chosen).collect::<Vec<_>>(),
                [true, true, false]
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_is_a_short_list_of_different_ids() {
        let valid = |ids: &[&str]| {
            Choice {
                boot_id: Uuid::nil(),
                operation_id: Uuid::nil(),
                runtimes: ids.iter().map(|&id| id.into()).collect(),
            }
            .valid()
        };
        assert!(valid(&[]));
        assert!(valid(&["containers", "vms", "gpu-2"]));
        let long = "a".repeat(41);
        for refused in [
            &["a", "a"][..],
            &[""],
            &["-a"],
            &["a\nb"],
            &["A"],
            &["../a"],
            &[&long],
            &["a b"],
        ] {
            assert!(!valid(refused), "{refused:?}");
        }
        let many: Vec<_> = (0..=MOST).map(|n| format!("r{n}")).collect();
        let many: Vec<_> = many.iter().map(String::as_str).collect();
        assert!(!valid(&many));
        assert!(valid(&many[1..]));
    }
}
