//! A video of the screen. A simulator keeps one at a time, in the lease's own directory.

use super::*;
use canaveral_capability::{
    ByteRange, Bytes, Manifest, Recording, RecordingId, RecordingRead, RecordingReady, CHUNK_BYTES,
};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// A recording that nobody stops ends after this. It takes about 300 MB.
const LONGEST: Duration = Duration::from_secs(600);
const BITS_PER_SECOND: f64 = 4e6;
/// A simulator that cannot record says so at once.
const REFUSED: Duration = Duration::from_millis(500);

pub(super) struct Film {
    id: u64,
    path: PathBuf,
    state: State,
}

enum State {
    Running {
        /// Dropping it stops the recording too.
        stop: oneshot::Sender<()>,
        done: JoinHandle<std::result::Result<Vec<w::Empty>, Fault>>,
    },
    Ready(Manifest),
    Failed,
}

impl SimulatorControl {
    pub(super) async fn record(&self, request: &Request) -> Result<serde_json::Value> {
        let value = |value: serde_json::Result<_>| value.map_err(|_| Error::Io);
        match request.args()? {
            Recording::Start(_) => value(serde_json::to_value(self.start().await?)),
            Recording::Stop(RecordingId { recording }) => {
                value(serde_json::to_value(self.finish(recording).await?))
            }
            Recording::Read(read) => value(serde_json::to_value(self.watch(read).await?)),
            Recording::Unknown => Err(Error::CapabilityUnsupported),
        }
    }

    async fn start(&self) -> Result<RecordingId> {
        let mut film = self.film.lock().await;
        if let Some(Film {
            state: State::Running { done, .. },
            ..
        }) = &*film
        {
            if !done.is_finished() {
                return Err(Error::Conflict);
            }
        }
        let id = film.as_ref().map_or(1, |film| film.id + 1);
        if let Some(before) = film.take() {
            let _ = std::fs::remove_file(before.path);
        }
        let io = |_: std::io::Error| Error::Io;
        let folder = &self.recordings;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)
            .map_err(io)?;
        let path = folder.join(format!("{}.mp4", Uuid::new_v4()));
        let start = w::RecordStart {
            file_path: path.to_str().ok_or(Error::Io)?.into(),
            bits_per_second: BITS_PER_SECOND,
        };
        let (stop, stopped) = oneshot::channel();
        let companion = self.companion.clone();
        let mut done = tokio::spawn(async move {
            let control = |control| w::Record {
                control: Some(control),
            };
            companion
                .call("record", async move |sender| {
                    sender
                        .send(&control(w::record::Control::Start(start)))
                        .await?;
                    let _ = tokio::time::timeout(LONGEST, stopped).await;
                    sender
                        .send(&control(w::record::Control::Stop(w::Empty {})))
                        .await
                })
                .await
        });
        if let Ok(ended) = tokio::time::timeout(REFUSED, &mut done).await {
            ended.map_err(|_| Error::Io)??;
            return Err(Error::Io);
        }
        *film = Some(Film {
            id,
            path,
            state: State::Running { stop, done },
        });
        Ok(RecordingId { recording: id })
    }

    async fn finish(&self, recording: u64) -> Result<RecordingReady> {
        let mut film = self.film.lock().await;
        let film = film
            .as_mut()
            .filter(|film| film.id == recording)
            .ok_or(Error::NotFound)?;
        let ready = |manifest| RecordingReady {
            recording,
            manifest,
        };
        let done = match std::mem::replace(&mut film.state, State::Failed) {
            State::Ready(manifest) => {
                film.state = State::Ready(manifest.clone());
                return Ok(ready(manifest));
            }
            State::Running { stop, done } => {
                let _ = stop.send(());
                done
            }
            State::Failed => return Err(Error::Io),
        };
        done.await.map_err(|_| Error::Io)??;
        let path = film.path.clone();
        let manifest = tokio::task::spawn_blocking(move || measure(&path))
            .await
            .map_err(|_| Error::Io)?
            .map_err(|_| Error::Io)?;
        film.state = State::Ready(manifest.clone());
        Ok(ready(manifest))
    }

    async fn watch(&self, read: RecordingRead) -> Result<ByteRange> {
        let film = self.film.lock().await;
        let film = film.as_ref().filter(|film| film.id == read.recording);
        let film = film.ok_or(Error::NotFound)?;
        let State::Ready(manifest) = &film.state else {
            return Err(Error::Conflict);
        };
        let rest = manifest
            .bytes
            .checked_sub(read.offset)
            .ok_or(Error::InvalidRequest)?;
        let count = rest.min(read.limit.into()).min(CHUNK_BYTES as u64);
        let mut data = vec![0; count as usize];
        let io = |_: std::io::Error| Error::Io;
        let mut file = File::open(&film.path).map_err(io)?;
        file.seek(SeekFrom::Start(read.offset)).map_err(io)?;
        file.read_exact(&mut data).map_err(io)?;
        Ok(ByteRange {
            offset: read.offset,
            data: Bytes::new(data)?,
            eof: count == rest,
        })
    }
}

fn measure(path: &Path) -> std::io::Result<Manifest> {
    let (mut file, mut digest, mut bytes) = (File::open(path)?, Sha256::new(), 0);
    let mut block = vec![0; 1 << 20];
    loop {
        let count = file.read(&mut block)?;
        if count == 0 {
            break;
        }
        digest.update(&block[..count]);
        bytes += count as u64;
    }
    let sha256 = digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(Manifest { bytes, sha256 })
}
