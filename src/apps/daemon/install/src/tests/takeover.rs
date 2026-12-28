//! Taking over a node that was set up by hand, and giving it back.
use super::*;

/// A node set up by hand, with two volumes that no other copy may have.
fn by_hand(host: &Fake) -> Takeover {
    host.directory("/srv/node/state", 0o750, 7, 7);
    host.file("/srv/node/state/identity.json", b"identity", 0o600, 7, 7);
    host.directory("/srv/node/volumes", 0o700, 0, 0);
    host.file("/srv/node/volumes/one", b"rows", 0o600, 0, 0);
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
            host.state.borrow_mut().fail_after = Some(step);
            if installer.uninstall(Removal::GiveBack).is_err() {
                installer.uninstall(Removal::KeepState).unwrap();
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
        state: "/srv/node/volumes/one".into(),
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
        assert!(host.snapshot() == before);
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
