use super::*;
use crate::node_enrolment::control::renewal_tests::heartbeat_tls;
use canaverald::control_proof::{CheckpointEvidence, Refusal, attest};

struct Committed(Checkpoint);

impl CheckpointEvidence for Committed {
    async fn committed_trust_evidence(&self, _: Position) -> Result<Option<Checkpoint>, Refusal> {
        Ok(Some(self.0.clone()))
    }
}

struct Node {
    directory: tempfile::TempDir,
    queue: PathBuf,
    state: MemberState,
    voter: KeyPair,
    identity: Identity,
}

fn own() -> u32 {
    rustix::process::geteuid().as_raw()
}

impl Node {
    async fn enrolled() -> Self {
        let fixture = heartbeat_tls().await;
        let directory = tempfile::tempdir().unwrap();
        let (endpoints, _) = fixture.checkpoint.enrolment_material();
        let state = MemberState::enrolled_fixture(
            directory.path(),
            &fixture.key,
            fixture.issued,
            &fixture.checkpoint,
            endpoints,
        );
        let queue = directory.path().join("queue");
        std::fs::create_dir(&queue).unwrap();
        Self {
            identity: Identity::pinned(directory.path().to_owned(), own(), &queue),
            queue,
            state,
            voter: fixture.signer,
            directory,
        }
    }

    fn pin(&self, replace: bool) -> Result<Pin, Failure> {
        let state = self.directory.path();
        Pin::accept(state, own())?.store(&self.queue, state, own(), replace)
    }

    fn pinned_index(&self) -> u64 {
        load::<Pin>(&self.queue.join(PIN))
            .unwrap()
            .unwrap()
            .checkpoint
            .position
            .index
    }

    /// The daemon writes whatever it likes into its own file.
    fn claims(&self, change: impl FnOnce(&mut MemberState)) {
        let mut state = self.state.clone();
        change(&mut state);
        state.write(self.directory.path(), true).unwrap();
    }
}

fn next(from: &Checkpoint) -> Checkpoint {
    let mut next = from.clone();
    next.position.index += 1;
    next.predecessor = Some(from.id().unwrap());
    let voter = *next.voter_sets[0].first().unwrap();
    next.endpoints
        .insert(voter, vec!["192.0.2.7:7443".parse().unwrap()]);
    next
}

async fn signed(checkpoint: Checkpoint, voter: &KeyPair) -> Proof {
    let id = *checkpoint.voter_sets[0].first().unwrap();
    let signature = attest(&Committed(checkpoint.clone()), &checkpoint, id, voter)
        .await
        .unwrap();
    Proof {
        checkpoint,
        signatures: [(id, signature)].into(),
    }
}

fn refused<T>(result: Result<T, Failure>, condition: &str) {
    match result {
        Err(Failure::Local(named)) => assert_eq!(named, condition),
        Err(other) => panic!("expected {condition}, got {other}"),
        Ok(_) => panic!("expected {condition}"),
    }
}

#[tokio::test]
async fn nothing_is_trusted_until_the_owner_accepts_it() {
    let node = Node::enrolled().await;
    refused(node.identity.member(), UNPINNED);
    let summary = node.pin(false).unwrap().summary().unwrap();
    assert_eq!(summary["nodeId"], node.state.node_id.to_string());
    let certificates = summary["controlCertificates"].as_object().unwrap();
    assert_eq!(certificates.len(), 1);
    let member = node.identity.member().unwrap();
    assert_eq!(member.checkpoint, node.state.checkpoint);
    assert_eq!(member.authorities, node.state.authorities);
    // A second acceptance of the same enrolment changes nothing.
    assert_eq!(node.pin(false).unwrap().summary().unwrap(), summary);
}

#[tokio::test]
async fn a_daemon_cannot_point_the_executor_at_other_control_nodes() {
    let node = Node::enrolled().await;
    node.pin(false).unwrap();
    let pinned = node.pinned_index();
    let other = Node::enrolled().await;

    // Loose fields beside the checkpoint are ignored.
    node.claims(|state| {
        state.authorities = other.state.authorities.clone();
        state.endpoints = vec!["192.0.2.66:7443".parse().unwrap()];
    });
    let member = node.identity.member().unwrap();
    assert_eq!(member.authorities, node.state.authorities);
    assert_eq!(
        member.endpoints,
        node.state
            .checkpoint
            .as_ref()
            .unwrap()
            .enrolment_material()
            .0
    );

    // A substituted checkpoint, alone or with a chain another control signed.
    let checkpoint = node.state.checkpoint.clone().unwrap();
    let foreign = other.state.checkpoint.clone().unwrap();
    let mut same_place = checkpoint.clone();
    same_place.authorities = foreign.authorities.clone();
    // A stranger's certificate in the voter's place, properly signed by it.
    let voter = *checkpoint.voter_sets[0].first().unwrap();
    let mut taken_over = next(&checkpoint);
    taken_over
        .authorities
        .insert(voter, other.state.authorities[0].clone());
    let forged = signed(taken_over, &other.voter).await;
    let foreign_step = signed(next(&foreign), &other.voter).await;
    for (offered, handoff) in [
        (same_place, None),
        (next(&checkpoint), None),
        (
            forged.checkpoint.clone(),
            Some(RosterHandoff {
                anchor: checkpoint.clone(),
                steps: vec![forged],
            }),
        ),
        (
            foreign_step.checkpoint.clone(),
            Some(RosterHandoff {
                anchor: foreign,
                steps: vec![foreign_step],
            }),
        ),
    ] {
        node.claims(|state| {
            state.checkpoint = Some(offered);
            state.renewal_handoff = handoff;
        });
        refused(node.identity.member(), UNPROVEN);
        assert_eq!(node.pinned_index(), pinned);
    }
    node.claims(|state| state.checkpoint = None);
    refused(node.identity.member(), UNPROVEN);
    // The honest file works again.
    node.claims(|_| {});
    node.identity.member().unwrap();
}

#[tokio::test]
async fn signed_control_changes_move_the_trust_and_never_back() {
    let node = Node::enrolled().await;
    node.pin(false).unwrap();
    let first = node.state.checkpoint.clone().unwrap();
    let second = signed(next(&first), &node.voter).await;
    let third = signed(next(&second.checkpoint), &node.voter).await;
    let handoff = |steps: &[&Proof]| RosterHandoff {
        anchor: first.clone(),
        steps: steps.iter().map(|step| (*step).clone()).collect(),
    };

    // A chain that stops short of the claimed checkpoint proves nothing.
    node.claims(|state| {
        state.checkpoint = Some(third.checkpoint.clone());
        state.renewal_handoff = Some(handoff(&[&second]));
    });
    refused(node.identity.member(), UNPROVEN);

    node.claims(|state| {
        state.checkpoint = Some(second.checkpoint.clone());
        state.renewal_handoff = Some(handoff(&[&second]));
    });
    // The steps come along, now and on every later read: a running container
    // follows them from its own pin.
    let steps = |member: &MemberState| {
        let path = member.renewal_handoff.as_ref()?;
        let index = |checkpoint: &Checkpoint| checkpoint.position.index;
        let ends = path.steps.iter().map(|step| index(&step.checkpoint));
        Some((index(&path.anchor), ends.collect::<Vec<_>>()))
    };
    let index = first.position.index;
    let member = node.identity.member().unwrap();
    assert_eq!(member.endpoints, ["192.0.2.7:7443".parse().unwrap()]);
    assert_eq!(node.pinned_index(), second.checkpoint.position.index);
    assert_eq!(steps(&member), Some((index, vec![index + 1])));
    let member = node.identity.member().unwrap();
    assert_eq!(steps(&member), Some((index, vec![index + 1])));

    // The pin now lies inside the chain instead of at its anchor.
    node.claims(|state| {
        state.checkpoint = Some(third.checkpoint.clone());
        state.renewal_handoff = Some(handoff(&[&second, &third]));
    });
    let member = node.identity.member().unwrap();
    assert_eq!(node.pinned_index(), third.checkpoint.position.index);
    assert_eq!(steps(&member), Some((index, vec![index + 1, index + 2])));

    // An older file, such as a restored one, keeps the newer trust. Its steps
    // do not lead there.
    node.claims(|state| {
        state.checkpoint = Some(second.checkpoint.clone());
        state.renewal_handoff = Some(handoff(&[&second]));
    });
    let member = node.identity.member().unwrap();
    assert_eq!(member.checkpoint, Some(third.checkpoint.clone()));
    assert_eq!(steps(&member), None);
    assert_eq!(node.pinned_index(), third.checkpoint.position.index);
}

#[tokio::test]
async fn another_enrolment_needs_the_owner_again() {
    let node = Node::enrolled().await;
    node.pin(false).unwrap();
    let other = Node::enrolled().await;
    let mut moved: Pin = load(&node.queue.join(PIN)).unwrap().unwrap();
    moved.subject.incarnation += 1;
    save(&node.queue.join(PIN), &moved, true).unwrap();
    refused(node.identity.member(), CHANGED);
    refused(node.pin(false), CHANGED);
    node.pin(true).unwrap();
    node.identity.member().unwrap();

    // Another node's identity file, complete and valid, is still refused.
    node.claims(|state| {
        *state = other.state.clone();
        state.node_id = Uuid::from_u128(5);
    });
    assert!(node.identity.member().is_err());
}

#[tokio::test]
async fn only_the_daemon_accounts_own_private_file_is_read() {
    let node = Node::enrolled().await;
    let state = node.directory.path();
    assert!(Pin::accept(state, own() + 1).is_err());
    let file = state.join(MEMBER_FILE);
    let kept = state.join("kept.json");
    std::fs::rename(&file, &kept).unwrap();
    std::os::unix::fs::symlink(&kept, &file).unwrap();
    assert!(Pin::accept(state, own()).is_err());
    std::fs::remove_file(&file).unwrap();
    std::fs::rename(&kept, &file).unwrap();
    Pin::accept(state, own()).unwrap();
}
