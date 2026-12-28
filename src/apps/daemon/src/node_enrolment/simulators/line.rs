//! The line a worker holds open to control for a simulator it lends. Control writes what
//! the borrower asks and the worker writes each answer when it is there.

use super::*;
use canaveral_capability::{Advertisement, Operation, Reply as Outcome, Request as Call};
use canaveral_mobile_control::SimulatorControl;
use canaverald::capability_lines::{contract_error, Answer, Ask, Carrier, DISPLAY_FRAME_BYTES};
use std::{
    path::PathBuf,
    sync::{Mutex, PoisonError},
};
use tokio::{
    io::split,
    sync::{mpsc, oneshot, Semaphore},
    time::{sleep, timeout},
};

/// A call and its answer hold at most one frame of the guest protocol.
const MESSAGE: usize = 192 * 1024;
/// The largest picture the API passes on.
const PICTURE: usize = DISPLAY_FRAME_BYTES;
/// Both sides write something this often, so that each notices when the other is gone.
const BEAT: Duration = Duration::from_secs(5);
const SILENT: Duration = Duration::from_secs(20);
/// How many calls of one simulator run at once.
const PARALLEL: usize = 8;
/// How long a call may take. Control has given up on it by then, so that one the
/// companion never answers does not keep its place.
const LONGEST: Duration = Duration::from_secs(35);
/// An app goes on being installed after control has given up, because its upload is gone.
const LONGEST_INSTALL: Duration = Duration::from_secs(300);
/// The wait before a line is opened again. An older control does not know the request.
const RETRY: Duration = Duration::from_secs(2);
/// How long a look at the lease counts. Its supervisor ends the companion in time
/// whatever happens here.
const LOOK: Duration = Duration::from_secs(1);

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Down {
    Beat,
    Call {
        id: u64,
        channel: Uuid,
        request: Call,
        width: u32,
        height: u32,
    },
    Picture {
        id: u64,
        width: u32,
        height: u32,
    },
    Release {
        id: u64,
        channel: Uuid,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Up {
    Beat,
    Reply {
        id: u64,
        reply: Outcome,
    },
    /// This many bytes of PNG follow.
    Picture {
        id: u64,
        width: u32,
        height: u32,
        bytes: usize,
    },
    Released {
        id: u64,
    },
    Failed {
        id: u64,
        code: ErrorCode,
    },
}

type Waiting = Mutex<BTreeMap<u64, oneshot::Sender<Result<Answer, ErrorCode>>>>;

/// Control's end: passes on what borrowers ask until the worker goes away.
pub(in crate::node_enrolment) async fn serve(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    mut carrier: Carrier,
) {
    let (mut read, mut write) = split(stream);
    // Dropping it answers every caller that still waits.
    let waiting = Waiting::default();
    let asks = async {
        for id in 1u64.. {
            let down = match timeout(BEAT, carrier.next()).await {
                Err(_) => Down::Beat,
                Ok(None) => return Ok(()),
                Ok(Some(job)) if job.answer.is_closed() => continue,
                Ok(Some(job)) => {
                    let channel = job.channel;
                    lock(&waiting).insert(id, job.answer);
                    match job.ask {
                        Ask::Call { request, view } => Down::Call {
                            id,
                            channel,
                            request,
                            width: view.0,
                            height: view.1,
                        },
                        Ask::Picture { width, height } => Down::Picture { id, width, height },
                        Ask::Release => Down::Release { id, channel },
                    }
                }
            };
            timeout(SILENT, write_frame(&mut write, &down, MESSAGE))
                .await
                .map_err(|_| Failure::Network)??;
        }
        Ok(())
    };
    let answers = async {
        loop {
            let up = timeout(SILENT, read_frame(&mut read, MESSAGE))
                .await
                .map_err(|_| Failure::Network)??;
            let (id, answer) = match up {
                Up::Beat => continue,
                Up::Reply { id, reply } => (id, Ok(Answer::Reply(reply))),
                Up::Released { id } => (id, Ok(Answer::Released)),
                Up::Failed { id, code } => (id, Err(code)),
                Up::Picture {
                    id,
                    width,
                    height,
                    bytes,
                } => {
                    if bytes > PICTURE {
                        return Err(crypto_error());
                    }
                    let mut png = vec![0; bytes];
                    timeout(SILENT, read.read_exact(&mut png))
                        .await
                        .map_err(|_| Failure::Network)?
                        .map_err(|_| Failure::Network)?;
                    let picture = Answer::Picture {
                        width,
                        height,
                        bytes: png,
                    };
                    (id, Ok(picture))
                }
            };
            let caller = lock(&waiting).remove(&id);
            if let Some(caller) = caller {
                let _ = caller.send(answer);
            }
        }
    };
    let ended: Result<(), Failure> = tokio::select! {
        ended = asks => ended,
        ended = answers => ended,
    };
    if let Err(error) = ended {
        tracing::debug!(%error, "the line to a borrowed simulator ended");
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The worker's end: opens the line again whenever it breaks, until it is dropped.
/// What a borrower started, such as a recording, outlasts a line.
pub(super) async fn hold(state_dir: PathBuf, subject: SubjectId, host: Arc<Host>, lease: Uuid) {
    let mut known = String::new();
    let mut found = None;
    loop {
        let held = async {
            if found.is_none() {
                let opened = Arc::clone(&host);
                let control = blocking(move || opened.control(lease)).await?;
                let control = control.map_err(|error| Failure::Startup(error.message))?;
                found = Some(Arc::new(control));
            }
            let control = found.clone().ok_or_else(crypto_error)?;
            let state = MemberState::read(&state_dir)?.ok_or_else(crypto_error)?;
            let stream = open(&state, subject, lease).await?;
            carry(stream, control, Arc::clone(&host), lease).await
        };
        if let Err(error) = held.await {
            let error = error.to_string();
            if error != known {
                tracing::debug!(%lease, error, "a borrowed simulator cannot be controlled yet");
                known = error;
            }
        }
        sleep(RETRY).await;
    }
}

async fn open(
    state: &MemberState,
    subject: SubjectId,
    lease: Uuid,
) -> Result<impl AsyncRead + AsyncWrite + Unpin, Failure> {
    let opened = async {
        let mut stream = super::super::member::connect_as(state, subject).await?;
        let offer: Advertisement = SimulatorControl::advertisement();
        let request = Request::SimulatorLineV1 { lease, offer };
        write_frame(&mut stream, &request, REQUEST_LIMIT).await?;
        match read_frame(&mut stream, REPLY_LIMIT).await? {
            Reply::SimulatorLineV1 => Ok(stream),
            Reply::Rejected { code } => Err(Failure::Api(code)),
            _ => Err(crypto_error()),
        }
    };
    timeout(DEADLINE, opened)
        .await
        .unwrap_or(Err(Failure::Network))
}

struct Simulator {
    control: Arc<SimulatorControl>,
    host: Arc<Host>,
    lease: Uuid,
    looked: Mutex<Option<Instant>>,
}

impl Simulator {
    async fn lent(&self) -> Result<(), ErrorCode> {
        let looked = *lock(&self.looked);
        if looked.is_some_and(|at| at.elapsed() < LOOK) {
            return Ok(());
        }
        let (host, lease) = (Arc::clone(&self.host), self.lease);
        match blocking(move || host.lent(lease)).await {
            Ok(Ok(())) => {
                *lock(&self.looked) = Some(Instant::now());
                Ok(())
            }
            Ok(Err(error)) if error.code == canaveral_mobile::Code::LeaseEnded => {
                Err(ErrorCode::CapabilityLeaseEnded)
            }
            _ => Err(ErrorCode::CapabilityUnavailable),
        }
    }

    async fn answer(&self, down: Down) -> (Up, Vec<u8>) {
        let id = match &down {
            Down::Beat => return (Up::Beat, Vec::new()),
            Down::Call { id, .. } | Down::Picture { id, .. } | Down::Release { id, .. } => *id,
        };
        let code = ErrorCode::CapabilityDeadlineExceeded;
        let longest = match &down {
            Down::Call { request, .. } if request.operation == Operation::AppsInstall => {
                LONGEST_INSTALL
            }
            _ => LONGEST,
        };
        timeout(longest, self.carry_out(id, down))
            .await
            .unwrap_or((Up::Failed { id, code }, Vec::new()))
    }

    async fn carry_out(&self, id: u64, down: Down) -> (Up, Vec<u8>) {
        if let Err(code) = self.lent().await {
            return (Up::Failed { id, code }, Vec::new());
        }
        match down {
            Down::Beat => (Up::Beat, Vec::new()),
            Down::Call {
                channel,
                request,
                width,
                height,
                ..
            } => {
                let view = (width, height);
                let reply = self.control.call(channel, &request, view).await;
                (Up::Reply { id, reply }, Vec::new())
            }
            Down::Release { channel, .. } => {
                self.control.release(channel).await;
                (Up::Released { id }, Vec::new())
            }
            Down::Picture { width, height, .. } => {
                match self.control.picture(width, height).await {
                    Ok(picture) => {
                        let up = Up::Picture {
                            id,
                            width: picture.width,
                            height: picture.height,
                            bytes: picture.png.len(),
                        };
                        (up, picture.png)
                    }
                    Err(error) => {
                        let code = contract_error(error);
                        (Up::Failed { id, code }, Vec::new())
                    }
                }
            }
        }
    }
}

/// Answers what comes over one line until it breaks. Then nothing stays held down.
pub(super) async fn carry(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    control: Arc<SimulatorControl>,
    host: Arc<Host>,
    lease: Uuid,
) -> Result<(), Failure> {
    let simulator = Arc::new(Simulator {
        control,
        host,
        lease,
        looked: Mutex::new(None),
    });
    let (mut read, mut write) = split(stream);
    let (answers, mut ready) = mpsc::channel(PARALLEL);
    let slots = Arc::new(Semaphore::new(PARALLEL));
    // Calls still running when the line breaks end with it.
    let mut running = JoinSet::new();
    let asks = async {
        loop {
            let down: Down = timeout(SILENT, read_frame(&mut read, MESSAGE))
                .await
                .map_err(|_| Failure::Network)??;
            while running.try_join_next().is_some() {}
            let slot = Arc::clone(&slots).acquire_owned().await;
            let (simulator, answers) = (Arc::clone(&simulator), answers.clone());
            running.spawn(async move {
                let _slot = slot;
                let _ = answers.send(simulator.answer(down).await).await;
            });
        }
    };
    let replies = async {
        loop {
            let (up, bytes) = timeout(BEAT, ready.recv())
                .await
                .ok()
                .flatten()
                .unwrap_or((Up::Beat, Vec::new()));
            let written = async {
                write_frame(&mut write, &up, MESSAGE).await?;
                write
                    .write_all(&bytes)
                    .await
                    .map_err(|_| Failure::Network)?;
                write.flush().await.map_err(|_| Failure::Network)
            };
            timeout(SILENT, written)
                .await
                .map_err(|_| Failure::Network)??;
        }
    };
    let ended = tokio::select! {
        ended = asks => ended,
        ended = replies => ended,
    };
    running.shutdown().await;
    let _ = timeout(SILENT, simulator.control.release_all()).await;
    ended
}
