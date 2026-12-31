//! Large checked downloads that continue after an interruption or a restart.
//!
//! A download is identified by its published checksum. Its bytes collect in one
//! file in the caller's private folder until they match. The checksum alone
//! decides whether they are right, so nothing a server says has to be
//! remembered between attempts.

use crate::Cancellation;
use reqwest::header::{CONTENT_ENCODING, CONTENT_RANGE, RANGE};
use reqwest::{Client, Response, StatusCode, Url, redirect};
use rustix::fs::{self, FlockOperation, Mode, OFlags};
use sha2::{Digest as _, Sha256, Sha512};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::watch;

mod policy;
pub use policy::Options;
use policy::{Pace, Policy, Refusal};

const MAX_REDIRECTS: usize = 5;
const ATTEMPTS: u32 = 5;
/// Only this much new data makes a connection count as progress, so a server
/// that sends a few bytes and hangs up cannot keep a download alive forever.
const PROGRESS: u64 = 1 << 20;

/// The checksum a publisher lists for one exact file.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Checksum {
    Sha256([u8; 32]),
    Sha512([u8; 64]),
}

impl std::fmt::Display for Checksum {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sha256(bytes) => write!(out, "sha256:{}", hex::encode(bytes)),
            Self::Sha512(bytes) => write!(out, "sha512:{}", hex::encode(bytes)),
        }
    }
}

impl std::str::FromStr for Checksum {
    type Err = DownloadError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = |_| DownloadError::Invalid("the checksum is not valid hexadecimal");
        match text.split_once(':') {
            Some(("sha256", digest)) => {
                let mut bytes = [0; 32];
                hex::decode_to_slice(digest, &mut bytes).map_err(invalid)?;
                Ok(Self::Sha256(bytes))
            }
            Some(("sha512", digest)) => {
                let mut bytes = [0; 64];
                hex::decode_to_slice(digest, &mut bytes).map_err(invalid)?;
                Ok(Self::Sha512(bytes))
            }
            _ => Err(DownloadError::Invalid(
                "the checksum must start with sha256: or sha512:",
            )),
        }
    }
}

impl Checksum {
    fn hasher(self) -> Hasher {
        match self {
            Self::Sha256(_) => Hasher::Sha256(Sha256::new()),
            Self::Sha512(_) => Hasher::Sha512(Sha512::new()),
        }
    }

    pub(crate) fn file_name(self) -> String {
        format!("{}.part", self.to_string().replace(':', "-"))
    }
}

#[derive(Clone)]
enum Hasher {
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Hasher {
    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha256(hash) => hash.update(bytes),
            Self::Sha512(hash) => hash.update(bytes),
        }
    }

    fn matches(&self, expected: Checksum) -> bool {
        let actual = match self {
            Self::Sha256(hash) => Checksum::Sha256(hash.clone().finalize().into()),
            Self::Sha512(hash) => Checksum::Sha512(hash.clone().finalize().into()),
        };
        actual == expected
    }
}

/// One exact file to download.
#[derive(Clone)]
pub struct Request {
    /// An `http` or `https` address without a user name or password.
    pub url: String,
    pub checksum: Checksum,
    /// The published length. A file of any other length is refused.
    pub size: Option<u64>,
    /// Refuse a larger file, whether or not its length was announced.
    pub max_bytes: u64,
    /// Leave at least this much room free on the filesystem of the folder.
    pub keep_free: u64,
    /// Sent only over `https`, and never to another host after a redirect.
    pub bearer_token: Option<String>,
}

// The address can carry a signature and the token is a secret.
impl std::fmt::Debug for Request {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Request")
            .field("checksum", &self.checksum)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Progress {
    /// Bytes present in the folder, including those of an earlier attempt.
    pub received: u64,
    /// Unknown until the server answers, unless the length was published.
    pub total: Option<u64>,
}

/// A file that matches its checksum. It keeps its name in the folder, and
/// a repeated download returns it without the network, until the caller moves
/// it or calls [`discard`].
#[derive(Debug)]
pub struct Downloaded {
    pub path: PathBuf,
    /// Open for reading at the start. It holds the lock on the file. Move the
    /// file before closing this, or another download may take the path.
    pub file: File,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DownloadError {
    Invalid(&'static str),
    /// Another download of the same file is running in this folder.
    Busy,
    Unreachable,
    /// See [`Downloader::refused_hosts`].
    HostNotAllowed,
    /// The address is not on the public internet.
    AddressNotAllowed,
    Refused {
        status: u16,
    },
    /// The server broke the protocol, for example with a wrong range.
    BadAnswer,
    TooLarge {
        limit: u64,
    },
    WrongSize {
        expected: u64,
        found: u64,
    },
    Changed,
    DiskFull {
        needed: u64,
        available: u64,
    },
    Cancelled,
    Io(std::io::ErrorKind),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => out.write_str(reason),
            Self::Busy => out.write_str("this file is already being downloaded"),
            Self::Unreachable => out.write_str(
                "the server could not be reached or kept dropping the connection; \
                 what was received is kept, so try again later",
            ),
            Self::HostNotAllowed => out
                .write_str("the download leads to a host that is not on the list of allowed hosts"),
            Self::AddressNotAllowed => {
                out.write_str("the download leads to an address that is not on the public internet")
            }
            Self::Refused { status } => {
                write!(out, "the server refused the download with status {status}")
            }
            Self::BadAnswer => out.write_str("the server gave an answer that makes no sense"),
            Self::TooLarge { limit } => {
                write!(out, "the file is larger than the limit of {limit} bytes")
            }
            Self::WrongSize { expected, found } => write!(
                out,
                "the file has {found} bytes but {expected} were published; \
                 it was changed or the address is wrong"
            ),
            Self::Changed => out.write_str(
                "the file does not match its checksum; \
                 it was changed or the address is wrong",
            ),
            Self::DiskFull { needed, available } => write!(
                out,
                "the disk has no room: {needed} bytes are needed and {available} may be used"
            ),
            Self::Cancelled => out.write_str("the download was cancelled"),
            Self::Io(kind) => write!(out, "the download could not be stored: {kind}"),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<std::io::Error> for DownloadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl From<rustix::io::Errno> for DownloadError {
    fn from(error: rustix::io::Errno) -> Self {
        std::io::Error::from(error).into()
    }
}

/// How one connection ended without completing the file.
enum Interrupted {
    /// Another attempt can continue from the bytes that arrived.
    Retry(DownloadError),
    Stop(DownloadError),
}

impl From<DownloadError> for Interrupted {
    fn from(error: DownloadError) -> Self {
        Self::Stop(error)
    }
}

impl From<std::io::Error> for Interrupted {
    fn from(error: std::io::Error) -> Self {
        Self::Stop(error.into())
    }
}

#[derive(Clone, Debug)]
pub struct Downloader {
    client: Client,
    policy: Arc<Policy>,
    pace: Option<Arc<Pace>>,
    /// Bytes are flushed to the disk at every multiple of this. After a
    /// restart, a download continues from the last one.
    flush_every: u64,
    first_wait: Duration,
    /// A connection that brings less than `PROGRESS` in this time is dropped.
    patience: Duration,
}

struct Partial {
    checksum: Checksum,
    file: tokio::fs::File,
    hash: Hasher,
    len: u64,
    /// Some of the bytes came from an earlier attempt.
    resumed: bool,
}

impl Partial {
    async fn restart(&mut self) -> Result<(), DownloadError> {
        self.file.flush().await?;
        self.file.set_len(0).await?;
        self.file.rewind().await?;
        self.hash = self.checksum.hasher();
        self.len = 0;
        self.resumed = false;
        Ok(())
    }
}

impl Downloader {
    /// Downloads from any address, as fast as it can.
    pub fn new() -> Result<Self, DownloadError> {
        Self::with(Options::default())
    }

    pub fn with(options: Options) -> Result<Self, DownloadError> {
        let pace = options
            .bytes_per_second
            .map(|rate| Arc::new(Pace::new(rate)));
        let policy = Arc::new(Policy::new(options));
        let checked = policy.clone();
        let redirect = redirect::Policy::custom(move |attempt| {
            let secure = attempt
                .previous()
                .last()
                .is_some_and(|from| from.scheme() == "https");
            if attempt.previous().len() > MAX_REDIRECTS
                || (secure && attempt.url().scheme() != "https")
            {
                attempt.stop()
            } else if let Err(refusal) = checked.check(attempt.url()) {
                attempt.error(refusal)
            } else {
                attempt.follow()
            }
        });
        let client = policy::guard(Client::builder(), &policy)
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .tls_built_in_native_certs(true)
            .redirect(redirect)
            .referer(false)
            .no_proxy()
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(|_| {
                DownloadError::Invalid("the system's trusted certificates are unusable")
            })?;
        Ok(Self {
            client,
            policy,
            pace,
            flush_every: 32 << 20,
            first_wait: Duration::from_secs(1),
            patience: Duration::from_secs(300),
        })
    }

    /// The latest hosts that [`Options::hosts`] refused, the last one last, for
    /// the message to the person who must decide about them.
    pub fn refused_hosts(&self) -> Vec<String> {
        self.policy.refused_hosts()
    }

    /// Downloads `request` into `folder`, or continues an earlier attempt.
    ///
    /// The folder must exist and be private to this process's user. An error or
    /// a dropped future keeps the bytes for the next call, except when they
    /// turned out to be wrong. Partial files stay until [`discard`].
    pub async fn fetch(
        &self,
        request: &Request,
        folder: &Path,
        progress: &watch::Sender<Progress>,
        cancellation: &Cancellation,
    ) -> Result<Downloaded, DownloadError> {
        let url = address(request)?;
        self.policy.check(&url)?;
        let path = folder.join(request.checksum.file_name());
        let work = self.run(url, request, folder, &path, progress, cancellation);
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(DownloadError::Cancelled),
            result = work => result,
        }
    }

    async fn run(
        &self,
        url: Url,
        request: &Request,
        folder: &Path,
        path: &Path,
        progress: &watch::Sender<Progress>,
        cancellation: &Cancellation,
    ) -> Result<Downloaded, DownloadError> {
        let checksum = request.checksum;
        let (opened, stop, every) = (path.to_owned(), cancellation.clone(), self.flush_every);
        let limit = request.size.unwrap_or(request.max_bytes);
        let (file, hash, len, complete) = tokio::task::spawn_blocking(move || {
            open_partial(&opened, checksum, limit, every, &stop)
        })
        .await
        .map_err(|_| DownloadError::Io(std::io::ErrorKind::Other))??;
        let mut partial = Partial {
            checksum,
            file: tokio::fs::File::from_std(file),
            hash,
            len,
            resumed: len != 0,
        };
        progress.send_replace(Progress {
            received: len,
            total: request.size,
        });
        if complete {
            // The process that wrote it may have died before its last flush.
            partial.file.sync_all().await?;
        } else {
            self.transfer(url, request, folder, &mut partial, progress)
                .await?;
        }
        let mut file = partial.file.into_std().await;
        file.rewind()?;
        progress.send_replace(Progress {
            received: partial.len,
            total: Some(partial.len),
        });
        Ok(Downloaded {
            path: path.to_owned(),
            file,
            size: partial.len,
        })
    }

    async fn transfer(
        &self,
        url: Url,
        request: &Request,
        folder: &Path,
        partial: &mut Partial,
        progress: &watch::Sender<Progress>,
    ) -> Result<(), DownloadError> {
        let mut failures = 0;
        let mut started_over = false;
        // Only bytes past this point count as progress, so a server that makes
        // the download start over cannot keep it going for ever.
        let mut reached = partial.len;
        loop {
            match self
                .connection(url.clone(), request, folder, partial, progress)
                .await
            {
                Ok(()) if partial.hash.matches(request.checksum) => {
                    partial.file.sync_all().await?;
                    return Ok(());
                }
                Ok(()) => {
                    // Bytes from different moments can disagree when the
                    // server changed the file or a crash damaged the disk copy.
                    // That earns one fresh start.
                    let again = partial.resumed && !started_over;
                    partial.restart().await?;
                    if !again {
                        return Err(DownloadError::Changed);
                    }
                    started_over = true;
                    (reached, failures) = (0, 0);
                }
                Err(Interrupted::Stop(error)) => return Err(error),
                Err(Interrupted::Retry(error)) => {
                    if partial.len >= reached.saturating_add(PROGRESS) {
                        reached = partial.len;
                        failures = 0;
                    }
                    failures += 1;
                    if failures == ATTEMPTS {
                        return Err(error);
                    }
                    tokio::time::sleep(self.first_wait * 2_u32.pow(failures - 1)).await;
                }
            }
        }
    }

    /// Reads one response to its end. `Ok` means the length is right.
    async fn connection(
        &self,
        url: Url,
        request: &Request,
        folder: &Path,
        partial: &mut Partial,
        progress: &watch::Sender<Progress>,
    ) -> Result<(), Interrupted> {
        let mut call = self.client.get(url);
        if partial.len != 0 {
            call = call.header(RANGE, format!("bytes={}-", partial.len));
        }
        if let Some(token) = &request.bearer_token {
            call = call.bearer_auth(token);
        }
        let mut response = call
            .send()
            .await
            .map_err(|error| match Refusal::find(&error) {
                Some(refusal) => Interrupted::Stop(refusal.into()),
                None => Interrupted::Retry(DownloadError::Unreachable),
            })?;
        let total = match self.accept(&response, partial).await? {
            Some(total) => total,
            None => return Err(Interrupted::Retry(DownloadError::BadAnswer)),
        };
        let total = match (total, request.size) {
            (Some(found), Some(expected)) if found != expected => {
                return Err(DownloadError::WrongSize { expected, found }.into());
            }
            (total, size) => total.or(size),
        };
        let too_large = DownloadError::TooLarge {
            limit: request.max_bytes,
        };
        if total.is_some_and(|total| total > request.max_bytes) {
            return Err(too_large.into());
        }
        progress.send_replace(Progress {
            received: partial.len,
            total,
        });
        let limit = total.unwrap_or(request.max_bytes);
        let mut flushed = partial.len;
        let mut pace = (Instant::now(), partial.len);
        room(folder, total.unwrap_or(0), partial.len, request.keep_free)?;
        loop {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => {
                    partial.file.flush().await?;
                    return Err(Interrupted::Retry(DownloadError::Unreachable));
                }
            };
            let len = partial.len + chunk.len() as u64;
            if len > limit {
                partial.restart().await?;
                return Err(match total {
                    Some(expected) => DownloadError::WrongSize {
                        expected,
                        found: len,
                    },
                    None => too_large,
                }
                .into());
            }
            partial.file.write_all(&chunk).await?;
            partial.hash.update(&chunk);
            partial.len = len;
            progress.send_modify(|progress| progress.received = len);
            if len / self.flush_every != flushed / self.flush_every {
                partial.file.sync_data().await?;
                room(folder, total.unwrap_or(0), len, request.keep_free)?;
                flushed = len;
            }
            if len - pace.1 >= PROGRESS {
                pace = (Instant::now(), len);
            } else if pace.0.elapsed() > self.patience {
                partial.file.flush().await?;
                return Err(Interrupted::Retry(DownloadError::Unreachable));
            }
            if let Some(limit) = &self.pace {
                // The connection is not slow while this side holds it back. A
                // wait for other downloads still counts: they must not keep a
                // connection alive that brings next to nothing.
                pace.0 += limit.pay(chunk.len()).await;
            }
        }
        partial.file.flush().await?;
        if total.is_some_and(|total| partial.len < total) {
            return Err(Interrupted::Retry(DownloadError::Unreachable));
        }
        Ok(())
    }

    /// Checks the head of a response and rewinds when the server starts over.
    /// Returns the announced length, or `None` when the range was not usable.
    async fn accept(
        &self,
        response: &Response,
        partial: &mut Partial,
    ) -> Result<Option<Option<u64>>, Interrupted> {
        if response
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|encoding| encoding != "identity")
        {
            return Err(DownloadError::BadAnswer.into());
        }
        match response.status() {
            StatusCode::OK => {
                // This server does not continue downloads.
                if partial.len != 0 {
                    partial.restart().await?;
                }
                Ok(Some(response.content_length()))
            }
            StatusCode::PARTIAL_CONTENT if partial.len != 0 => {
                let (start, total) = response
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|range| content_range(range.to_str().ok()?))
                    .ok_or(DownloadError::BadAnswer)?;
                if start != partial.len {
                    return Err(DownloadError::BadAnswer.into());
                }
                partial.resumed = true;
                Ok(Some(total))
            }
            StatusCode::RANGE_NOT_SATISFIABLE if partial.len != 0 => {
                // The file on the server is not longer than what is here, and
                // what is here is not the file.
                partial.restart().await?;
                Ok(None)
            }
            status
                if status.is_server_error()
                    || matches!(
                        status,
                        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                    ) =>
            {
                Err(Interrupted::Retry(DownloadError::Refused {
                    status: status.as_u16(),
                }))
            }
            status => Err(DownloadError::Refused {
                status: status.as_u16(),
            }
            .into()),
        }
    }
}

/// Forgets a download: removes its partial or finished file, if there is one.
/// Refused as busy while the download runs or its result is still open.
pub fn discard(folder: &Path, checksum: Checksum) -> Result<(), DownloadError> {
    let path = folder.join(checksum.file_name());
    match open_locked(&path, OFlags::empty()) {
        Ok(_file) => Ok(std::fs::remove_file(path)?),
        Err(DownloadError::Io(std::io::ErrorKind::NotFound)) => Ok(()),
        Err(error) => Err(error),
    }
}

fn address(request: &Request) -> Result<Url, DownloadError> {
    let url = Url::parse(&request.url)
        .map_err(|_| DownloadError::Invalid("the address is not a valid web address"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(DownloadError::Invalid(
            "the address must start with https:// or http://",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(DownloadError::Invalid(
            "the address must not contain a user name or password",
        ));
    }
    if request.bearer_token.is_some() && url.scheme() != "https" {
        return Err(DownloadError::Invalid(
            "an access token is only sent to an https:// address",
        ));
    }
    if request.size.is_some_and(|size| size > request.max_bytes) {
        return Err(DownloadError::TooLarge {
            limit: request.max_bytes,
        });
    }
    Ok(url)
}

/// Parses `bytes 10-99/100` into its start and total length. A range that
/// does not run to the end of the file is not usable.
fn content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let (start, end) = (start.parse().ok()?, end.parse::<u64>().ok()?);
    let total = match total {
        "*" => None,
        total => Some(
            total
                .parse()
                .ok()
                .filter(|total| end.checked_add(1) == Some(*total))?,
        ),
    };
    Some((start, total))
}

/// Refuses to start or continue when the rest does not fit.
fn room(folder: &Path, total: u64, received: u64, keep_free: u64) -> Result<(), DownloadError> {
    let mount = fs::statvfs(folder)?;
    let needed = total.saturating_sub(received);
    let available = mount
        .f_bavail
        .saturating_mul(mount.f_frsize)
        .saturating_sub(keep_free);
    if needed > available || available == 0 {
        return Err(DownloadError::DiskFull { needed, available });
    }
    Ok(())
}

/// Opens a file of the download folder and locks it.
fn open_locked(path: &Path, extra: OFlags) -> Result<File, DownloadError> {
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | extra;
    // A cancelled download can hold its file until its last write returns.
    for _ in 0..10 {
        let file = File::from(fs::open(path, flags, Mode::from_bits_truncate(0o600))?);
        let opened = file.metadata()?;
        if !opened.is_file() {
            return Err(DownloadError::Invalid(
                "the download folder contains something that is not a file",
            ));
        }
        match fs::flock(&file, FlockOperation::NonBlockingLockExclusive) {
            // The last holder may have moved or removed the file since it was
            // opened here. Only the file that is still at the path counts.
            Ok(()) => match std::fs::symlink_metadata(path) {
                Ok(found) if (found.dev(), found.ino()) == (opened.dev(), opened.ino()) => {
                    return Ok(file);
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            },
            Err(rustix::io::Errno::WOULDBLOCK) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(DownloadError::Busy)
}

/// Opens the partial file and hashes what an earlier attempt left. A power
/// loss can damage bytes that were not flushed, so a file that is not already
/// complete continues from the last flushed multiple.
fn open_partial(
    path: &Path,
    checksum: Checksum,
    limit: u64,
    flush_every: u64,
    stop: &Cancellation,
) -> Result<(File, Hasher, u64, bool), DownloadError> {
    let mut file = open_locked(path, OFlags::CREATE)?;
    let len = file.metadata()?.len();
    let durable = len - len % flush_every;
    let mut hash = checksum.hasher();
    let mut kept = (hash.clone(), 0);
    let mut buffer = vec![0; 256 * 1024];
    let mut done = 0;
    while done < len && len <= limit {
        if stop.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let end = if done < durable { durable } else { len };
        let want = buffer.len().min((end - done) as usize);
        let read = file.read(&mut buffer[..want])?;
        if read == 0 {
            return Err(DownloadError::Io(std::io::ErrorKind::UnexpectedEof));
        }
        hash.update(&buffer[..read]);
        done += read as u64;
        if done == durable {
            kept = (hash.clone(), done);
        }
    }
    if len != 0 && done == len && hash.matches(checksum) {
        return Ok((file, hash, len, true));
    }
    let (hash, len) = kept;
    file.set_len(len)?;
    file.seek(SeekFrom::Start(len))?;
    Ok((file, hash, len, false))
}

#[cfg(test)]
mod tests;
