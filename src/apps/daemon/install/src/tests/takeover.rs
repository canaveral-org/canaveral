//! Taking over a node that was set up by hand, and giving it back.
use super::*;

/// A node set up by hand, with two volumes that no other copy may have.
fn by_hand(host: &Fake) -> Takeover {
    host.directory("/srv/node/state", 0o750, 7, 7);
    host.file("/srv/node/state/identity.json", b"identity", 0o600, 7, 7);
    host.directory("/srv/node/volumes", 0o700, 0, 0);
    host.file("/srv/node/volumes/volume-1", b"rows", 0o600, 0, 0);
    host.file("/srv/node/images.ext4", b"images", 0o600, 0, 0);
    Takeover {
        state: "/srv/node/state".into(),
        containers: vec![
            ("/srv/node/volumes".into(), "data/volumes".into()),
            ("/srv/node/images.ext4".into(), "cache.ext4".into()),
        ],
        settings: Some(r#"{"cpuMillis":500}"#.into()),
    }
}

fn below<'a>(
    snapshot: &'a (BTreeMap<String, Entry>, BTreeMap<String, Vec<u8>>),
    root: &str,
) -> Vec<(&'a String, &'a Entry, Option<&'a Vec<u8>>)> {
    snapshot
        .0
        .iter()
        .filter(|(name, _)| name.starts_with(root))
        .map(|(name, entry)| (name, entry, snapshot.1.get(name)))
        .collect()
}

#[test]
fn an_interrupted_takeover_goes_on_or_gives_everything_back() {
    let options = |takeover: &Takeover| InstallOptions {
        deployment: Some(containers()),
        takeover: Some(takeover.clone()),
        ..InstallOptions::default()
    };
    let mut step = 1;
    loop {
        let host = Fake::new(Platform::Linux);
        host.state.borrow_mut().join_verified = true;
        let takeover = by_hand(&host);
        let before = host.snapshot();
        let installer = host.installer();
        host.state.borrow_mut().fail_after = Some(step);
        let first = installer.install_with_options("1.0.0", options(&takeover));
        let finished = host.state.borrow_mut().fail_after.take().is_some();

        // One copy exists at every moment, under one of its two names.
        for (old, new) in [
            ("/srv/node/state", "/var/lib/canaveral-core"),
            (
                "/srv/node/volumes",
                "/var/lib/canaveral-containers/data/volumes",
            ),
            (
                "/srv/node/images.ext4",
                "/var/lib/canaveral-containers/cache.ext4",
            ),
        ] {
            let there = |path| host.entry(path).unwrap().is_some();
            assert!(there(old) != there(new), "{old} at step {step}");
        }
        if finished {
            first.unwrap();
        } else if step % 2 == 0 && installer.load().unwrap().is_some() {
            // A plain retry goes on with what the first run journaled.
            first.unwrap_err();
            installer.install("1.0.0").unwrap();
        } else if installer.load().unwrap().is_some() {
            first.unwrap_err();
        }
        if finished || step % 2 == 0 && installer.load().unwrap().is_some() {
            let state = host
                .entry("/var/lib/canaveral-core/identity.json")
                .unwrap()
                .unwrap();
            assert_eq!((state.uid, state.gid), (host.uid(), host.gid()));
            let kept = format!("{}/{KEPT_SETTINGS}", layout::CONTAINERS);
            assert_eq!(
                host.read(&kept, DOCUMENT_LIMIT).unwrap(),
                br#"{"cpuMillis":500}"#
            );
            // Taking over again is a retry. Another setup is refused.
            installer
                .install_with_options("1.0.0", options(&takeover))
                .unwrap();
            let mut other = takeover.clone();
            other.state = "/srv/other".into();
            assert!(matches!(
                installer.install_with_options("1.0.0", options(&other)),
                Err(Error::Invalid(_))
            ));
        }
        if installer.load().unwrap().is_some() {
            // The way back can be interrupted too.
            let start = host.state.borrow().mutations;
            host.state.borrow_mut().fail_after = Some(start + step);
            if installer.uninstall(Removal::GiveBack).is_err() {
                let manifest = installer.load().unwrap();
                // Any removal goes on with one that is recorded.
                installer
                    .uninstall(
                        if manifest.as_ref().is_none_or(Installer::<Fake>::returning) {
                            Removal::KeepState
                        } else {
                            Removal::GiveBack
                        },
                    )
                    .unwrap();
            }
            host.state.borrow_mut().fail_after = None;
            let after = host.snapshot();
            let (mut returned, original) = (below(&after, "/srv/"), below(&before, "/srv/"));
            // The daemon wrote its own state meanwhile, which goes along.
            returned.retain(|(name, ..)| before.0.contains_key(*name));
            assert_eq!(returned, original, "step {step}");
            for left in ["/var/lib/canaveral-core", layout::CONTAINERS] {
                assert!(host.entry(left).unwrap().is_none(), "{left} at step {step}");
            }
            assert!(installer.load().unwrap().is_none());
        }
        if finished {
            break;
        }
        step += 1;
    }
    assert!(step > 20, "the takeover has more steps than {step}");
}

#[test]
fn a_takeover_is_refused_before_anything_changes() {
    let host = Fake::new(Platform::Linux);
    let installer = host.installer();
    let good = by_hand(&host);
    let before = host.snapshot();
    let install = |deployment, takeover| {
        installer.install_with_options(
            "1.0.0",
            InstallOptions {
                deployment: Some(deployment),
                takeover: Some(takeover),
                ..InstallOptions::default()
            },
        )
    };
    let without = Takeover {
        containers: Vec::new(),
        settings: None,
        ..good.clone()
    };
    let nested = Takeover {
        state: "/srv/node/volumes/volume-1".into(),
        ..good.clone()
    };
    let missing = Takeover {
        state: "/srv/nothing".into(),
        ..good.clone()
    };
    for (deployment, takeover) in [
        (containers(), without),
        (containers(), nested),
        (containers(), missing),
        (
            Deployment {
                mode: InstallMode::HostJoin,
                ..Deployment::default()
            },
            good.clone(),
        ),
    ] {
        assert!(install(deployment, takeover).is_err());
        assert_eq!(host.snapshot(), before);
    }

    // Data goes back only where nothing took its place, and only if it came
    // from somewhere.
    host.state.borrow_mut().join_verified = true;
    install(containers(), good).unwrap();
    host.directory("/srv/node/state", 0o700, 0, 0);
    assert!(matches!(
        installer.uninstall(Removal::GiveBack),
        Err(Error::Foreign(path)) if path == "/srv/node/state"
    ));
    assert!(host.state.borrow().running);
    installer.uninstall(Removal::DeleteAllState).unwrap();
    installer.install("1.0.0").unwrap();
    assert!(matches!(
        installer.uninstall(Removal::GiveBack),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn a_node_keeps_what_the_earlier_setup_could_not_continue() {
    let host = Fake::new(Platform::Linux);
    host.state.borrow_mut().join_verified = true;
    let installer = host.installer();
    let mut takeover = by_hand(&host);
    takeover.containers.remove(0);
    installer
        .install_with_options(
            "1.0.0",
            InstallOptions {
                deployment: Some(containers()),
                takeover: Some(takeover),
                ..InstallOptions::default()
            },
        )
        .unwrap();
    let volumes = format!("{}/data/volumes", layout::CONTAINERS);
    let volume = format!("{volumes}/volume-2");
    host.directory(&format!("{}/data", layout::CONTAINERS), 0o700, 0, 0);
    host.directory(&volumes, 0o700, 0, 0);
    // The executor writes its own list also without any volume.
    host.file(&format!("{volumes}/.journal"), b"", 0o600, 0, 0);
    let running = host.state.borrow().mesh_running.clone();
    let refused = |removal| {
        let before = host.snapshot();
        assert!(matches!(
            installer.uninstall(removal),
            Err(Error::Invalid(_))
        ));
        assert_eq!(host.snapshot(), before);
    };

    // The setup it came from had no volumes, so nothing would take this one.
    host.file(&volume, b"rows", 0o600, 0, 0);
    refused(Removal::GiveBack);
    host.remove_file(&volume).unwrap();
    // A snapshot outlives its volume.
    let snapshots = format!("{volumes}/.snapshots");
    host.directory(&snapshots, 0o700, 0, 0);
    host.directory(&format!("{snapshots}/snapshot-2"), 0o700, 0, 0);
    refused(Removal::GiveBack);
    host.remove_directory(&format!("{snapshots}/snapshot-2"), true)
        .unwrap();
    // The executor started one after the command line had looked.
    host.state.borrow_mut().containers_left = true;
    refused(Removal::GiveBack);
    assert!(host.state.borrow().running);
    assert_eq!(host.state.borrow().mesh_running, running);

    // The node ran again after an interruption. A plain retry looks again.
    host.state.borrow_mut().containers_left = false;
    let mut step = 1;
    while !installer
        .load()
        .unwrap()
        .is_some_and(|manifest| Installer::<Fake>::returning(&manifest))
    {
        let start = host.state.borrow().mutations;
        host.state.borrow_mut().fail_after = Some(start + step);
        installer.uninstall(Removal::GiveBack).unwrap_err();
        step += 1;
    }
    host.state.borrow_mut().containers_left = true;
    refused(Removal::KeepState);
    host.file(&volume, b"rows", 0o600, 0, 0);
    host.state.borrow_mut().containers_left = false;
    refused(Removal::KeepState);
    host.remove_file(&volume).unwrap();
    installer.uninstall(Removal::KeepState).unwrap();
    assert!(
        host.entry("/srv/node/state/identity.json")
            .unwrap()
            .is_some()
    );
    assert!(host.entry(layout::CONTAINERS).unwrap().is_none());
}

#[test]
fn an_interrupted_takeover_names_what_it_still_moves() {
    let host = Fake::new(Platform::Linux);
    host.state.borrow_mut().join_verified = true;
    let installer = host.installer();
    let takeover = by_hand(&host);
    let all: Vec<_> = std::iter::once(takeover.state.clone())
        .chain(takeover.containers.iter().map(|(from, _)| from.clone()))
        .collect();
    let left = || {
        let left = installer.unfinished_takeover().unwrap();
        left.into_iter().map(|(from, _)| from).collect::<Vec<_>>()
    };
    assert!(left().is_empty());
    let mut seen = std::collections::BTreeSet::new();
    let mut options = InstallOptions {
        deployment: Some(containers()),
        takeover: Some(takeover),
        ..InstallOptions::default()
    };
    // One more effect each time, so that it stops at each of the moves.
    loop {
        let start = host.state.borrow().mutations;
        host.state.borrow_mut().fail_after = Some(start + seen.len() * 3 + 12);
        let done = installer
            .install_with_options("1.0.0", std::mem::take(&mut options))
            .is_ok();
        let left = left();
        assert_eq!(left, all[all.len() - left.len()..]);
        for path in &all {
            assert_eq!(host.entry(path).unwrap().is_some(), left.contains(path));
        }
        seen.insert(left.len());
        if done {
            break;
        }
    }
    host.state.borrow_mut().fail_after = None;
    assert!(left().is_empty() && seen.len() > 1, "{seen:?}");
}
