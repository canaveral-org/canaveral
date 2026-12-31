//! A control node that a restore replaced stops, and only then.

use super::*;
use crate::node_enrolment::{lock_state, superseded::Fence};
use canaverald::control_proof::{CheckpointEvidence, Position, Refusal, attest};
use std::future::Future;

struct Committed(Checkpoint);

impl CheckpointEvidence for Committed {
    async fn committed_trust_evidence(&self, _: Position) -> Result<Option<Checkpoint>, Refusal> {
        Ok(Some(self.0.clone()))
    }
}

async fn signed(checkpoint: Checkpoint, authority: &Authority) -> Proof {
    let key = key_from_base64(&authority.private_key).unwrap();
    let node = authority.node.node_id;
    let signature = attest(&Committed(checkpoint.clone()), &checkpoint, node, &key)
        .await
        .unwrap();
    Proof {
        checkpoint,
        signatures: BTreeMap::from([(node, signature)]),
    }
}

#[tokio::test]
async fn a_control_node_stops_for_good_only_when_a_restored_one_took_its_place() {
    let fixture = RenewalFixture::start().await;
    let state = crate::node_enrolment::private_scratch();
    let fence = Fence::new(state.path(), None);
    let own = &fixture.authority;
    let running = || drop(lock_state(state.path()).expect("the node may still start"));

    // It finds itself.
    let same = signed(fixture.checkpoint.clone(), own).await;
    let answer = fence
        .answer(&fixture.store, own, &same, || Ok(()))
        .await
        .unwrap();
    assert_eq!(answer.checkpoint, fixture.checkpoint);
    running();

    // One term is enough: two restores may be a second apart.
    let mut newer = fixture.checkpoint.clone();
    newer.position.term += 1;

    // Somebody else's key, or another installation, proves nothing.
    let stranger = Authority::generate(own.node, newer.installation_id).unwrap();
    let mut forged = newer.clone();
    let node = own.node.node_id;
    forged
        .authorities
        .insert(node, stranger.certificate.clone());
    let forged = signed(forged, &stranger).await;
    let unasked = || panic!("a stranger takes no turn");
    let answer = fence.answer(&fixture.store, own, &forged, unasked).await;
    assert!(answer.is_err());
    running();
    let mut elsewhere = newer.clone();
    elsewhere.installation_id = Uuid::from_u128(1);
    for peer in elsewhere.peers.values_mut() {
        peer.identity.installation_id = elsewhere.installation_id;
    }
    let elsewhere = signed(elsewhere, own).await;
    let _ = fence
        .answer(&fixture.store, own, &elsewhere, || Ok(()))
        .await;
    running();

    // Too many questions from one place wait for a later turn.
    let restored = signed(newer, own).await;
    let full = || Err(Failure::Api(ErrorCode::RateLimited));
    let answer = fence.answer(&fixture.store, own, &restored, full).await;
    assert!(matches!(answer, Err(Failure::Api(ErrorCode::RateLimited))));
    running();

    // The restored node also learns where the lost one stands.
    let answer = fence
        .answer(&fixture.store, own, &restored, || Ok(()))
        .await
        .unwrap();
    assert_eq!(answer.checkpoint, fixture.checkpoint);
    let said = tokio::time::timeout(Duration::from_secs(1), fence.stopped())
        .await
        .expect("a replaced control node stops")
        .to_string();
    assert!(said.contains("took the place of this one"), "{said}");
    assert!(lock_state(state.path()).is_err());
}

/// Answers one proof at the address of `fixture` with `proof`, as the node
/// that has it now.
async fn answers(fixture: &RenewalFixture, proof: Proof) -> impl Future<Output = ()> + use<> {
    let captured = Arc::new(cluster_for(&fixture.store, true).await.unwrap());
    let acceptor = Authority::listener(captured, fixture.authority.server_key().unwrap()).unwrap();
    let listener = fixture.listener.local_addr().unwrap();
    // The fixture keeps its own handle of the socket.
    let socket = std::net::TcpListener::from(
        std::os::fd::AsFd::as_fd(&fixture.listener)
            .try_clone_to_owned()
            .unwrap(),
    );
    let socket = TcpListener::from_std(socket).unwrap();
    assert_eq!(socket.local_addr().unwrap(), listener);
    async move {
        let (stream, _) = socket.accept().await.unwrap();
        let mut stream = acceptor.accept(stream).await.unwrap();
        let shown = read_frame(&mut stream, REQUEST_LIMIT).await.unwrap();
        assert!(matches!(shown, Request::ControlV1 { .. }));
        let reply = Reply::Checkpoint { proof: Some(proof) };
        write_frame(&mut stream, &reply, REPLY_LIMIT).await.unwrap();
        let _ = stream.shutdown().await;
    }
}

#[tokio::test]
async fn a_control_node_asks_at_its_address_before_anything_runs() {
    let fixture = RenewalFixture::start().await;
    let state = fixture.directory.path();
    let fence = Fence::new(state, None);

    // Nothing but itself is there, so it goes on.
    let same = signed(fixture.checkpoint.clone(), &fixture.authority).await;
    tokio::join!(answers(&fixture, same).await, fence.clear(&fixture.store));
    assert!(!state.join("superseded.json").exists());

    // It does not wait for an answer from its own listener.
    let listening = fixture.listener.local_addr().unwrap();
    let start = std::time::Instant::now();
    Fence::new(state, Some(listening))
        .clear(&fixture.store)
        .await;
    assert!(start.elapsed() < std::time::Duration::from_secs(2));

    // Its replacement has the address now.
    let mut newer = fixture.checkpoint.clone();
    newer.position.term += 1;
    let restored = signed(newer, &fixture.authority).await;
    let answered = answers(&fixture, restored).await;
    tokio::select! {
        ((), ()) = async { tokio::join!(answered, fence.clear(&fixture.store)) } => {
            panic!("a replaced control node goes on")
        }
        _ = fence.stopped() => {}
    }
    assert!(state.join("superseded.json").exists());
}
