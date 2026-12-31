//! What a model publisher says about one exact revision, before any model
//! file is downloaded.

use crate::Digest;
use reqwest::{Client, StatusCode, header::CONTENT_LENGTH};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

/// Where models are looked up and downloaded.
pub const PUBLISHER: &str = "huggingface.co";
/// The hosts that model files come from unless the settings of a node say
/// otherwise. The publisher keeps large files on hosts under `hf.co` and
/// redirects to them. A longer list is a decision for the owner of the project.
pub const DOWNLOAD_HOSTS: &[&str] = &[PUBLISHER, ".hf.co"];
pub const MAX_LISTED_FILES: usize = 512;

/// The largest size that every client of the API reads exactly.
const MAX_FILE_BYTES: u64 = (1 << 53) - 1;
const LISTING_BYTES: usize = 4 << 20;
const LISTING_TIME: Duration = Duration::from_secs(10);
const MAX_TEXT: usize = 256;
const COMMIT_HEX: usize = 40;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LookupError {
    /// The name or the revision is not in its exact published form.
    Invalid,
    /// The publisher does not know it, or does not show it without an account.
    NotFound,
    /// No answer, or one that cannot be trusted.
    Unavailable,
}

/// A published name and the commit that fixes its contents.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelName {
    repository: String,
    revision: String,
}

impl ModelName {
    /// `repository` is `owner/name`. `revision` is a full commit: a branch or
    /// tag can move to other files, so it cannot name an exact version.
    pub fn new(repository: &str, revision: &str) -> Result<Self, LookupError> {
        let part = |part: &str| {
            (1..=96).contains(&part.len())
                && part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                && !part.contains("..")
        };
        let valid = repository
            .split_once('/')
            .is_some_and(|(owner, name)| part(owner) && part(name))
            && revision.len() == COMMIT_HEX
            && revision
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !valid {
            return Err(LookupError::Invalid);
        }
        Ok(Self {
            repository: repository.into(),
            revision: revision.into(),
        })
    }

    pub fn repository(&self) -> &str {
        &self.repository
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedFile {
    pub path: String,
    pub size: u64,
    pub sha256: Digest,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Listing {
    pub name: ModelName,
    /// As published. `None` when the publisher states no licence. A licence
    /// of the publisher's own always starts with `other`, so its name cannot
    /// pass for a standard licence.
    pub license: Option<String>,
    /// Downloading needs an account that has accepted the publisher's terms.
    pub needs_account: bool,
    /// GGUF files with a published checksum, in path order. GGUF holds
    /// weights and metadata, never code. Other files are left out.
    pub files: Vec<ListedFile>,
    /// GGUF files with a checksum that `files` leaves out, because the name
    /// is not supported or there are more than `MAX_LISTED_FILES`.
    pub omitted_files: usize,
}

/// Reads listings from the allowed publisher. It follows no redirect.
#[derive(Clone)]
pub struct Hub {
    client: Client,
    origin: String,
}

impl Hub {
    pub fn new() -> Result<Self, LookupError> {
        let client = client().https_only(true).build();
        Ok(Self {
            client: client.map_err(|_| LookupError::Unavailable)?,
            origin: format!("https://{PUBLISHER}"),
        })
    }

    /// A publisher on this machine, for tests.
    #[cfg(any(test, feature = "testing"))]
    pub fn loopback(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        Self {
            client: client().build().unwrap(),
            origin: format!("http://{address}"),
        }
    }

    pub async fn look_up(&self, name: ModelName) -> Result<Listing, LookupError> {
        let url = format!(
            "{}/api/models/{}/revision/{}?blobs=true",
            self.origin, name.repository, name.revision
        );
        let mut response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|_| LookupError::Unavailable)?;
        match response.status() {
            StatusCode::OK => {}
            // The publisher answers 401 for a name that does not exist too.
            StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(LookupError::NotFound);
            }
            // The publisher redirects a name that moved or that it spells
            // with other capitals. Asking again would not help.
            status if status.is_redirection() => return Err(LookupError::NotFound),
            _ => return Err(LookupError::Unavailable),
        }
        if response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok()?.parse::<usize>().ok())
            .is_some_and(|length| length > LISTING_BYTES)
        {
            return Err(LookupError::Unavailable);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| LookupError::Unavailable)?
        {
            if chunk.len() > LISTING_BYTES - body.len() {
                return Err(LookupError::Unavailable);
            }
            body.extend_from_slice(&chunk);
        }
        read_listing(name, &body)
    }
}

fn client() -> reqwest::ClientBuilder {
    Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .tls_built_in_native_certs(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(LISTING_TIME)
        .user_agent("canaverald")
}

#[derive(Deserialize)]
struct Published {
    sha: String,
    /// `false`, or how the publisher grants access.
    #[serde(default)]
    gated: Value,
    #[serde(rename = "cardData")]
    card: Option<Card>,
    siblings: Vec<Sibling>,
}

/// A model card is free-form, so nothing in it can make a listing fail.
#[derive(Deserialize)]
struct Card {
    #[serde(default)]
    license: Value,
    #[serde(default)]
    license_name: Value,
}

#[derive(Deserialize)]
struct Sibling {
    rfilename: String,
    lfs: Option<Stored>,
}

#[derive(Deserialize)]
struct Stored {
    sha256: String,
    size: u64,
}

fn read_listing(name: ModelName, body: &[u8]) -> Result<Listing, LookupError> {
    let published: Published =
        serde_json::from_slice(body).map_err(|_| LookupError::Unavailable)?;
    if published.sha != name.revision {
        return Err(LookupError::Unavailable);
    }
    let mut files = Vec::new();
    let mut omitted_files = 0;
    for file in published.siblings {
        let Some(stored) = file.lfs.filter(|_| file.rfilename.ends_with(".gguf")) else {
            continue;
        };
        if !safe_path(&file.rfilename) {
            omitted_files += 1;
            continue;
        }
        if !(1..=MAX_FILE_BYTES).contains(&stored.size) {
            return Err(LookupError::Unavailable);
        }
        let mut digest = [0; 32];
        hex::decode_to_slice(&stored.sha256, &mut digest).map_err(|_| LookupError::Unavailable)?;
        files.push(ListedFile {
            path: file.rfilename,
            size: stored.size,
            sha256: Digest(digest),
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    if files.windows(2).any(|pair| pair[0].path == pair[1].path) {
        return Err(LookupError::Unavailable);
    }
    omitted_files += files.len().saturating_sub(MAX_LISTED_FILES);
    files.truncate(MAX_LISTED_FILES);
    Ok(Listing {
        name,
        license: published.card.and_then(license),
        needs_account: !matches!(published.gated, Value::Null | Value::Bool(false)),
        files,
        omitted_files,
    })
}

/// A publisher's own licence is published as `other` with its name beside it.
/// A licence that is stated but cannot be shown safely is `other` too: saying
/// that there is none would be wrong.
fn license(card: Card) -> Option<String> {
    const CUSTOM: &str = "other";
    let text = |value: &Value| {
        let text = value.as_str()?.trim();
        let shown = (1..=MAX_TEXT).contains(&text.len())
            && text.bytes().all(|byte| (b' '..=b'~').contains(&byte));
        shown.then(|| text.to_owned())
    };
    if card.license.is_null() || card.license.as_str().is_some_and(|it| it.trim().is_empty()) {
        return None;
    }
    let license = text(&card.license).unwrap_or_else(|| CUSTOM.into());
    if license != CUSTOM {
        return Some(license);
    }
    let named = text(&card.license_name).map(|name| format!("{CUSTOM}: {name}"));
    Some(named.filter(|it| it.len() <= MAX_TEXT).unwrap_or(license))
}

fn safe_path(path: &str) -> bool {
    path.len() <= MAX_TEXT
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-+".contains(&byte))
        })
}

#[cfg(test)]
mod tests;
