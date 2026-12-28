//! Where updates come from: the releases of Canaveral's public repository.
//! Nothing can send one. The Console asks, and says nothing about the person,
//! the Mac or the installation.

use std::{fs, path::Path, process::Command};

use serde_json::Value;

use super::{Offer, Problem, Track};

pub const MANIFEST: &str = "update.json";
pub const SIGNATURE: &str = "update.json.sig";
const LIST: &str = "https://api.github.com/repos/canaveralorg/canaveral/releases?per_page=100";
const DOWNLOADS: &str = "https://github.com/canaveralorg/canaveral/releases/download";
const LARGEST_LIST: u64 = 32 << 20;
const LARGEST_MANIFEST: u64 = 64 << 10;

/// Reads releases. Tests have one of their own.
pub trait Source: Send + Sync {
    /// The list of releases, as GitHub's API gives it.
    fn list(&self) -> Result<Vec<u8>, Problem>;
    /// Puts a file of a release at `path`, and stops above `limit` bytes.
    fn fetch(&self, tag: &str, name: &str, limit: u64, path: &Path) -> Result<(), Problem>;
}

/// GitHub, over https. This uses the `curl` of macOS: the only HTTP library of
/// the Console is the SDK's, which speaks to an installation and nothing else.
pub struct GitHub;

impl GitHub {
    fn curl(address: &str, limit: u64, path: &Path) -> Result<(), Problem> {
        let status = Command::new("/usr/bin/curl")
            // First, so that a .curlrc of the person changes nothing.
            .arg("--disable")
            .args(["--fail", "--silent", "--location", "--max-redirs", "5"])
            .args(["--proto", "=https", "--proto-redir", "=https", "--tlsv1.2"])
            .args(["--connect-timeout", "20", "--max-time", "1800"])
            // Gives up on a download that has all but stopped.
            .args(["--speed-limit", "1000", "--speed-time", "60"])
            .args(["--user-agent", "canaveral-console"])
            .args(["--max-filesize", &limit.to_string()])
            .arg("--output")
            .arg(path)
            .args(["--url", address])
            .status()
            .map_err(|_| Problem::Unreachable)?;
        status.success().then_some(()).ok_or(Problem::Unreachable)
    }
}

impl Source for GitHub {
    fn list(&self) -> Result<Vec<u8>, Problem> {
        let directory = tempfile::tempdir().map_err(|_| Problem::Unreachable)?;
        let path = directory.path().join("releases.json");
        Self::curl(LIST, LARGEST_LIST, &path)?;
        fs::read(path).map_err(|_| Problem::Unreachable)
    }

    fn fetch(&self, tag: &str, name: &str, limit: u64, path: &Path) -> Result<(), Problem> {
        Self::curl(&format!("{DOWNLOADS}/{tag}/{name}"), limit, path)
    }
}

/// The number of the newest build of `track` in a list of releases.
fn newest(list: &[u8], track: Track) -> Result<Option<u64>, Problem> {
    let list: Value = serde_json::from_slice(list).map_err(|_| Problem::Unreachable)?;
    let releases = list.as_array().ok_or(Problem::Unreachable)?;
    let prefix = tag_prefix(track);
    Ok(releases
        .iter()
        .filter(|release| release["draft"] != true)
        .filter_map(|release| release["tag_name"].as_str()?.strip_prefix(&prefix))
        .filter_map(|number| number.parse().ok())
        .max())
}

fn tag_prefix(track: Track) -> String {
    format!("console-{}-", track.name())
}

pub fn tag(offer: &Offer) -> String {
    format!("{}{}", tag_prefix(offer.track), offer.number)
}

/// A manifest and its signature, not yet checked.
pub struct Found {
    pub manifest: Vec<u8>,
    pub signature: Vec<u8>,
}

/// The manifest and signature of the newest build of `track`, if it is newer
/// than `current`. The list is not signed, so it only says where to look.
pub fn look(source: &dyn Source, track: Track, current: u64) -> Result<Option<Found>, Problem> {
    let Some(number) = newest(&source.list()?, track)?.filter(|&number| number > current) else {
        return Ok(None);
    };
    let directory = tempfile::tempdir().map_err(|_| Problem::Unreachable)?;
    let read = |name: &str| {
        let path = directory.path().join(name);
        let tag = format!("{}{number}", tag_prefix(track));
        source.fetch(&tag, name, LARGEST_MANIFEST, &path)?;
        fs::read(path).map_err(|_| Problem::Unreachable)
    };
    Ok(Some(Found {
        manifest: read(MANIFEST)?,
        signature: read(SIGNATURE)?,
    }))
}
