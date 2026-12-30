//! The promises that every plugin is held to, and two small plugins of
//! different kinds that keep them.

use crate::{
    name, Action, Blob, Capacity, Data, Endpoint, Image, Plugin, Ready, Requirement, Room, Server,
    State, Stop,
};

/// Panics with the promise that `plugin` breaks.
pub fn check(plugin: &Plugin) {
    let name = plugin.name;
    assert!(name::valid(name), "{name:?} is not a valid name");
    assert!(name::valid(plugin.group), "{name}: its group is no word");
    assert!(
        !plugin.title.is_empty() && !plugin.summary.is_empty(),
        "{name}: a person cannot tell what it is"
    );
    for action in Action::ALL {
        let can = plugin.actions.contains(&action);
        let cannot = plugin
            .cannot
            .iter()
            .filter(|(refused, _)| *refused == action)
            .count();
        assert_eq!(
            usize::from(can) + cannot,
            1,
            "{name}: it must say once whether {action:?} works"
        );
    }
    assert!(
        plugin.cannot.iter().all(|(_, reason)| !reason.is_empty()),
        "{name}: a refusal needs a reason"
    );
    for (index, end) in plugin.endpoints.iter().enumerate() {
        assert!(end.port != 0, "{name}: endpoint {} has no port", end.name);
        assert!(name::valid(end.speaks), "{name}: {} is no word", end.speaks);
        assert!(
            plugin.endpoints[..index]
                .iter()
                .all(|other| other.name != end.name && other.port != end.port),
            "{name}: two endpoints are the same"
        );
    }
    for need in plugin.needs {
        let (Requirement::Endpoint(word) | Requirement::Feature(word)) = need;
        assert!(name::valid(word), "{name}: {word} is no word");
    }
    if let Some(capacity) = plugin.capacity {
        assert!(
            capacity.least.fits_in(capacity.usual),
            "{name}: its usual room is less than the least"
        );
    }
    let Some(server) = plugin.server else {
        assert!(
            !matches!(plugin.data, Data::OneWriter { .. }) && plugin.endpoints.is_empty(),
            "{name}: without a server nothing can write its data or be reached"
        );
        return;
    };
    assert!(plugin.capacity.is_some(), "{name}: its server takes room");
    assert!(
        !plugin.endpoints.is_empty(),
        "{name}: nothing can reach its server"
    );
    if let Data::OneWriter { folder } = plugin.data {
        assert!(
            folder.len() > 1 && folder.starts_with('/') && !folder.ends_with('/'),
            "{name}: {folder} is not a folder for data"
        );
    }
    check_server(name, server);
}

fn check_server(name: &str, server: &Server) {
    assert!(!server.version.is_empty(), "{name}: it has no version");
    assert!(
        server
            .command
            .first()
            .is_some_and(|program| program.starts_with('/')),
        "{name}: its command does not start with the path of a program"
    );
    let image = &server.image;
    for blob in [image.index, image.amd64, image.arm64] {
        let pinned = blob.digest.strip_prefix("sha256:").is_some_and(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        });
        assert!(pinned && blob.size > 0, "{name}: its image is not pinned");
    }
    // Longer than this and an update or a move would wait on one server.
    assert!(
        (1..=120).contains(&server.stop.seconds) && matches!(server.stop.signal, 1..=31),
        "{name}: it does not say how it ends"
    );
    assert!(
        server.stop.signal != 9,
        "{name}: it has to end by itself first"
    );
    assert_eq!(
        (server.ready.answer)(b""),
        None,
        "{name}: it has decided before the server answered"
    );
}

const fn blob(digest: &'static str) -> Blob {
    Blob { digest, size: 1 }
}

/// A server with data that others can reach.
pub static QUEUE: Plugin = Plugin {
    name: "test_queue",
    title: "Test queue",
    summary: "Keeps messages for a test.",
    group: "database",
    capacity: Some(Capacity {
        least: Room {
            cpu_millicores: 100,
            memory_bytes: 256 << 20,
            disk_bytes: 512 << 20,
        },
        usual: Room {
            cpu_millicores: 500,
            memory_bytes: 512 << 20,
            disk_bytes: 10 << 30,
        },
    }),
    endpoints: &[Endpoint {
        name: "queue",
        speaks: "test_queue",
        port: 4000,
    }],
    data: Data::OneWriter { folder: "/data" },
    needs: &[],
    actions: &[Action::Stop],
    cannot: &[(Action::Pause, "Its memory is not kept.")],
    server: Some(&Server {
        version: "1.0",
        image: Image {
            registry: "docker.io",
            endpoint: "registry-1.docker.io",
            repository: "test/queue",
            tag: "1.0",
            index: blob("sha256:1111111111111111111111111111111111111111111111111111111111111111"),
            amd64: blob("sha256:2222222222222222222222222222222222222222222222222222222222222222"),
            arm64: blob("sha256:3333333333333333333333333333333333333333333333333333333333333333"),
        },
        command: &["/bin/queue"],
        stop: Stop {
            signal: 2,
            seconds: 60,
        },
        ready: Ready {
            question: || b"ready?".to_vec(),
            answer: |reply| match reply.first()? {
                b'y' => Some(State::Healthy),
                b's' => Some(State::Starting),
                _ => Some(State::Failed),
            },
        },
        system_calls: &[],
    }),
};

/// Something without a server that needs what the queue provides.
pub static NOTES: Plugin = Plugin {
    name: "test_notes",
    title: "Test notes",
    summary: "Writes notes into a queue for a test.",
    group: "test",
    capacity: None,
    endpoints: &[],
    data: Data::WithItsUser,
    needs: &[
        Requirement::Endpoint("test_queue"),
        Requirement::Feature("test_feature"),
    ],
    actions: &[],
    cannot: &[
        (Action::Stop, "It runs nothing."),
        (Action::Pause, "It runs nothing."),
    ],
    server: None,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_plugins_keep_every_promise() {
        check(&QUEUE);
        check(&NOTES);
    }

    fn refused(plugin: Plugin) -> String {
        let failure = std::panic::catch_unwind(|| check(&plugin)).unwrap_err();
        failure.downcast_ref::<String>().unwrap().clone()
    }

    fn queue() -> Plugin {
        Plugin { ..QUEUE }
    }

    #[test]
    fn a_broken_promise_is_named() {
        let silent = refused(Plugin {
            cannot: &[],
            ..queue()
        });
        assert!(silent.contains("whether Pause works"), "{silent}");
        let both = refused(Plugin {
            actions: &[Action::Stop, Action::Pause],
            ..queue()
        });
        assert!(both.contains("whether Pause works"), "{both}");
        let unreachable = refused(Plugin {
            endpoints: &[],
            ..queue()
        });
        assert!(unreachable.contains("nothing can reach"), "{unreachable}");
        let homeless = refused(Plugin {
            server: None,
            ..queue()
        });
        assert!(homeless.contains("without a server"), "{homeless}");
    }
}
