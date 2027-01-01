//! The optional runtimes of a machine: what its release offers, what somebody
//! chose, and why it cannot have one.

use super::fits;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// More than a release offers, and few enough for every report.
pub const MOST: usize = 16;
/// The runtime that runs containers: services, jobs and databases.
pub const CONTAINERS: &str = "containers";
/// The runtime that runs virtual machines, also those of sandboxes.
pub const VMS: &str = "vms";

/// Replaces the whole choice. It names the start that was seen, so that a late
/// or repeated request does nothing, and the choice that was seen, so that
/// nobody undoes what someone else chose meanwhile.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Choice {
    pub boot_id: Uuid,
    pub operation_id: Uuid,
    pub replaces: Vec<String>,
    pub runtimes: Vec<String>,
}

impl Choice {
    /// Every id becomes a line of a file, so nothing else gets in.
    pub fn valid(&self) -> bool {
        [&self.runtimes, &self.replaces].into_iter().all(|ids| {
            ids.len() <= MOST
                && ids
                    .iter()
                    .enumerate()
                    .all(|(index, id)| is_id(id) && !ids[..index].contains(id))
        })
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
pub(super) use machine::{Has, is_chosen, populated, read};

#[cfg(target_os = "linux")]
mod machine {
    use super::{super::plain, CONTAINERS, MOST, Needs, Runtime, VMS, is_id};
    use serde::Deserialize;
    use std::{fs, path::Path};

    /// The room in the report of a machine, which goes to control in one small
    /// message.
    const MOST_BYTES: usize = 10 * 1024;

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
        /// The file system for images from an earlier choice, which the
        /// runtime for containers uses again. It needs no more room then.
        pub(crate) images: bool,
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
                // The report can be about the choice before this one.
                let state = match entry.state.as_str() {
                    "chosen" if !chosen => "available",
                    state => state,
                };
                let needs = entry.description.as_ref().map(|about| about.needs);
                Runtime {
                    title: entry.description.map(|about| plain(&about.title, 64)),
                    state: plain(state, 64),
                    chosen,
                    reason: entry.reason.map(|reason| plain(&reason, 512)),
                    needs,
                    // What works lacks nothing. What is chosen can have its
                    // room already, but the machine can have changed since.
                    unavailable: needs.filter(|_| entry.state != "active").and_then(|needs| {
                        let disk = if chosen || (has.images && entry.id == CONTAINERS) {
                            u64::MAX
                        } else {
                            has.disk
                        };
                        lacks(needs, Has { disk, ..has })
                    }),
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
                    state: "available".into(),
                    chosen: true,
                    reason: None,
                    needs: None,
                    unavailable: None,
                });
            }
        }
        // What somebody chose has to be known before anything is taken out.
        if runtimes.len() > MOST {
            runtimes.sort_by_key(|runtime| !runtime.chosen && runtime.state != "active");
            runtimes.truncate(MOST);
        }
        for most in [240, 80, 20, 0] {
            if serde_json::to_string(&runtimes)?.len() <= MOST_BYTES {
                break;
            }
            for runtime in &mut runtimes {
                for text in [
                    &mut runtime.title,
                    &mut runtime.reason,
                    &mut runtime.unavailable,
                ] {
                    *text = text.take().map(|text| plain(&text, most));
                }
            }
        }
        Ok(runtimes)
    }

    /// Whether `seen` is all that is chosen, also what does not fit in a
    /// report. `known` comes from `read`. `None` when a power cut emptied the
    /// file and nobody can tell before the system has looked at it.
    pub(crate) fn is_chosen(
        seen: &[String],
        choice: Option<&str>,
        known: &[Runtime],
    ) -> Option<bool> {
        let mut now: Vec<&str> = match choice {
            Some("") if known.is_empty() => return None,
            Some("") => known
                .iter()
                .filter(|runtime| runtime.chosen)
                .map(|runtime| &*runtime.id)
                .collect(),
            choice => chosen(choice).collect(),
        };
        now.sort_unstable();
        now.dedup();
        Some(now.len() == seen.len() && now.iter().all(|id| seen.iter().any(|seen| seen == id)))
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
                images: false,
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
                    ("later", "available", true),
                ]
            );
            assert_eq!(found[0].unavailable, None);
            // What somebody took back since does not start at the next restart.
            let staged = r#"{"runtimes":[{"id":"vms","state":"chosen"}]}"#;
            assert_eq!(read(staged, Some("vms\n"), has).unwrap()[0].state, "chosen");
            assert_eq!(read(staged, Some("\n"), has).unwrap()[0].state, "available");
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
            // Someone can take containers out and choose them again. Their file
            // system stays, so that takes no more room. Others get nothing of it.
            let large = r#"{"runtimes":[
                {"id":"containers","state":"available","description":{"needs":{"diskMiB":7680}}},
                {"id":"vms","state":"available","description":{"needs":{"diskMiB":7680}}}]}"#;
            let lacks = |images| {
                let found = read(large, Some("\n"), Has { images, ..able }).unwrap();
                found
                    .iter()
                    .map(|runtime| runtime.unavailable.is_some())
                    .collect::<Vec<_>>()
            };
            assert_eq!(lacks(false), [true, true]);
            assert_eq!(lacks(true), [false, true]);
            // However much the system says, the report still fits.
            let many: Vec<_> = (0..40)
                .map(|n| {
                    serde_json::json!({"id": format!("r{n}"), "state": "failed", "reason": "\"é".repeat(300),
                        "description": {"title": "\"é".repeat(40), "needs": {"virtualization": true}}})
                })
                .collect();
            let many = serde_json::json!({ "runtimes": many }).to_string();
            let found = read(&many, Some("r39\nr38\n"), has).unwrap();
            assert!(found.iter().all(Runtime::valid));
            assert_eq!(found.len(), MOST);
            assert!(serde_json::to_string(&found).unwrap().len() <= MOST_BYTES);
            let chosen = found.iter().filter(|r| r.chosen).map(|r| &*r.id);
            assert_eq!(chosen.collect::<Vec<_>>(), ["r38", "r39"]);
            assert!(found[2].unavailable.is_some());
            // Nobody replaces a choice that no report can show.
            let all: String = (0..20).map(|n| format!("r{n}\n")).collect();
            let found = read(&many, Some(&all), has).unwrap();
            let seen: Vec<_> = found.iter().map(|r| r.id.clone()).collect();
            assert_eq!(is_chosen(&seen, Some(&all), &found), Some(false));
            assert_eq!(is_chosen(&[], Some(""), &[]), None);
            assert_eq!(is_chosen(&[], Some("\n"), &[]), Some(true));
            // Somebody turned virtualization off after the choice.
            let off = read(report, Some("vms\n"), has).unwrap();
            assert_eq!(
                off[2].unavailable.as_deref(),
                Some(
                    "It needs hardware virtualization. This machine has none, or its firmware has it turned off."
                )
            );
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
                replaces: Vec::new(),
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
