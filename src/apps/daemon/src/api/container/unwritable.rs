//! Which folder a container wanted to write to, from what it printed last.
//!
//! A container's own files are read-only. The kernel tells only the process,
//! so its message is the one place that names the folder. The text belongs to
//! the workload: the answer is a suggestion for a person and decides nothing.
use crate::container_output::{ReplicaOutput, Tail};
use canaveral_domain::service_volume_destination_valid as usable;

/// One entry for each member that stopped for this reason.
pub(super) fn folders(outputs: &[ReplicaOutput]) -> Vec<serde_json::Value> {
    let mut found = Vec::new();
    for output in outputs {
        let Tail::Exited { members } = &output.tail else {
            continue;
        };
        for member in members {
            if let Some(folder) =
                folder(&member.stderr.text).or_else(|| folder(&member.stdout.text))
            {
                found.push(serde_json::json!({
                    "replica": output.replica, "member": member.member, "folder": folder,
                }));
            }
        }
    }
    found
}

fn folder(text: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        // ASCII case only, so the positions are those of the line itself.
        let lower = line.to_ascii_lowercase();
        let at = lower
            .find("read-only file system")
            .or_else(|| lower.find("erofs"))?;
        // "open /a/b: read-only file system" or "read-only file system: '/a/b'"
        let path = paths(&line[..at])
            .last()
            .or_else(|| paths(&line[at..]).next())?;
        let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
        // Only a message about a folder may name the path itself: a file such
        // as `/etc/passwd` can't be replaced by a folder.
        let itself = lower.contains("mkdir") || lower.contains("directory");
        [Some(parent), itself.then_some(path)]
            .into_iter()
            .flatten()
            .find(|path| usable(path))
            .map(Into::into)
    })
}

fn paths(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || "/-._".contains(c)))
        .filter(|word| word.starts_with('/'))
        .map(|word| word.trim_end_matches(['/', '.']))
        .filter(|word| !word.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_folder_is_named_from_the_messages_programs_print() {
        for (text, expected) in [
            (
                "nginx: [emerg] mkdir() \"/var/cache/nginx/client_temp\" failed (30: Read-only file system)\n",
                Some("/var/cache/nginx"),
            ),
            (
                "Error: EROFS: read-only file system, mkdir '/app/data/uploads'\n    at Object.mkdirSync (node:fs:1364:26)",
                Some("/app/data"),
            ),
            (
                "OSError: [Errno 30] Read-only file system: '/srv/state/db.sqlite'",
                Some("/srv/state"),
            ),
            (
                "/entrypoint.sh: line 4: can't create /var/lib/app/pid: Read-only file system",
                Some("/var/lib/app"),
            ),
            // Its parent is a system directory, so the folder itself is named.
            (
                "mkdir: can't create directory '/var/app/': Read-only file system",
                Some("/var/app"),
            ),
            ("mkdir /data: read-only file system", Some("/data")),
            // The last message counts.
            (
                "open /one/a: read-only file system\nopen /two/b: read-only file system\nstopped",
                Some("/two"),
            ),
            ("open /etc/passwd: read-only file system", None),
            ("open /proc/1/mem: read-only file system", None),
            ("open data/file: read-only file system", None),
            ("Read-only file system", None),
            ("open /data/x: permission denied", None),
            ("é İ open /data/x: READ-ONLY FILE SYSTEM", Some("/data")),
            ("", None),
        ] {
            assert_eq!(folder(text).as_deref(), expected, "{text}");
        }
    }

    #[test]
    fn only_a_stopped_container_gets_the_suggestion() {
        let output = |state: &str| -> ReplicaOutput {
            let stream = |text: &str| json!({"text": text, "truncated": false});
            serde_json::from_value(json!({"replica": 3, "state": state, "members": [
                {"member": "job", "stdout": stream("done"), "stderr": stream("")},
                {"member": "web", "stdout": stream("open /b/x: read-only file system"),
                    "stderr": stream("open /a/x: read-only file system")},
            ]}))
            .unwrap()
        };
        assert_eq!(
            folders(&[output("running"), output("exited")]),
            [json!({"replica": 3, "member": "web", "folder": "/a"})]
        );
    }
}
