//! One control node asks another: who may, who hears it, and what a question
//! cannot do.

use super::*;
use std::sync::Weak;

/// Says who asked, and what.
#[derive(Default)]
struct Echo(StateLock<Vec<Uuid>>);

impl AnswerPeers for Echo {
    fn answer<'a>(
        &'a self,
        peer: PeerIdentity,
        question: Vec<u8>,
    ) -> Task<'a, io::Result<Vec<u8>>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(peer.node_id);
            match question.as_slice() {
                b"refuse" => Err(refused()),
                b"too much" => Ok(vec![7; 4097]),
                b"never" => std::future::pending().await,
                _ => Ok(question),
            }
        })
    }
}

fn listen(group: &Group, index: usize) -> Arc<Echo> {
    let echo = Arc::new(Echo::default());
    let answers: Weak<Echo> = Arc::downgrade(&echo);
    group.node(index).answer_peers(answers);
    echo
}

#[tokio::test(start_paused = true)]
async fn control_nodes_ask_each_other_and_know_who_asks() {
    let group = Group::start_members(911, 4, 3, GateMode::Test).await;
    let echoes = [0, 1, 2, 3].map(|index| listen(&group, index));
    // Voters and learners, in every direction.
    for (from, to) in [(0, 1), (1, 0), (2, 1), (0, 3), (3, 0)] {
        let question = format!("{from} to {to}").into_bytes();
        let answer = group.node(from).ask_peer(group.id(to), question.clone());
        assert_eq!(answer.await.unwrap(), question, "{from} to {to}");
        assert_eq!(
            echoes[to].0.lock().unwrap().pop(),
            Some(group.id(from)),
            "{from} to {to}"
        );
    }
    // The answer to one question never reaches another one.
    let both = tokio::join!(
        group.node(0).ask_peer(group.id(1), b"one".to_vec()),
        group.node(2).ask_peer(group.id(1), b"two".to_vec()),
    );
    assert_eq!(
        (both.0.unwrap(), both.1.unwrap()),
        (b"one".to_vec(), b"two".to_vec())
    );
}

#[tokio::test(start_paused = true)]
async fn a_question_without_an_answer_is_an_error_and_nothing_else() {
    let group = Group::start(912, 3).await;
    let ask = |to: usize, question: &[u8]| group.node(0).ask_peer(group.id(to), question.to_vec());
    ask(1, b"nobody listens").await.unwrap_err();
    let echo = listen(&group, 1);
    for question in [&b"refuse"[..], b"too much", b"never"] {
        ask(1, question).await.unwrap_err();
    }
    let heard = echo.0.lock().unwrap().len();
    for question in [vec![], vec![7; 4097]] {
        ask(1, &question).await.unwrap_err();
    }
    ask(0, b"itself").await.unwrap_err();
    let stranger = Uuid::from_u128(9_999);
    let answer = group.node(0).ask_peer(stranger, b"stranger".to_vec());
    answer.await.unwrap_err();
    assert_eq!(echo.0.lock().unwrap().len(), heard);
    // An earlier version refuses the channel, and still replicates.
    group.network.set_legacy_vm_peer(group.id(1), true);
    ask(1, b"earlier version").await.unwrap_err();
    group.network.set_legacy_vm_peer(group.id(1), false);
    assert_eq!(ask(1, b"after").await.unwrap(), b"after");
    drop(echo);
    ask(1, b"stopped").await.unwrap_err();
    group.converge(0).await;
}

/// A daemon that stops needs its store back at once, not after the answer.
#[tokio::test(start_paused = true)]
async fn a_node_that_stops_drops_the_answer_it_is_working_on() {
    let group = Group::start(914, 3).await;
    let echo = listen(&group, 1);
    let started = tokio::time::Instant::now();
    let stop = async {
        while echo.0.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        assert_eq!(Arc::strong_count(&echo), 2);
        group.node(1).stop_answering().await;
        assert_eq!(Arc::strong_count(&echo), 1);
    };
    let ask = group.node(0).ask_peer(group.id(1), b"never".to_vec());
    let (answer, ()) = tokio::join!(ask, stop);
    answer.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    let later = group.node(0).ask_peer(group.id(1), b"later".to_vec());
    later.await.unwrap_err();
    group.converge(0).await;
}

/// Answers that hang must not take the workers that replication needs.
#[tokio::test(start_paused = true)]
async fn waiting_questions_leave_replication_alone() {
    let group = Group::start(913, 3).await;
    let _echoes = [0, 1, 2].map(|index| listen(&group, index));
    let hanging = futures_util::future::join_all((0..40).map(|index| {
        let (from, to) = (index % 3, (index + 1) % 3);
        group.node(from).ask_peer(group.id(to), b"never".to_vec())
    }));
    let work = async {
        for sequence in [1, 2] {
            group.node(0).propose(edit(sequence)).await.unwrap();
            group.converge(0).await;
        }
    };
    let (answers, ()) = tokio::join!(hanging, work);
    assert!(answers.iter().all(Result::is_err));
    let answer = group.node(0).ask_peer(group.id(1), b"after".to_vec());
    assert_eq!(answer.await.unwrap(), b"after");
}
