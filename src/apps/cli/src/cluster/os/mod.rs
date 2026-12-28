//! Makes install media for Canaveral OS. Works without a cluster, because the
//! first machine of a cluster needs one too.

mod disks;
mod medium;

use super::{Failure, ProfileStore};
use clap::Subcommand;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub(super) enum Os {
    /// List the disks of this computer, and which ones can become an install
    /// medium.
    Disks,
    /// Make an install medium from the image of a release. It gets no login,
    /// join code or secret of a cluster.
    Medium {
        /// The file canaveral-install_VERSION.raw of the release.
        #[arg(long)]
        image: PathBuf,
        /// The id of a disk, from `canaveral os disks`.
        #[arg(long, required_unless_present = "file", conflicts_with = "file")]
        disk: Option<String>,
        /// Agree to lose everything on that disk.
        #[arg(long, requires = "disk")]
        erase: bool,
        /// Write the medium to a new file instead, for a virtual machine or
        /// another program that writes disks.
        #[arg(long)]
        file: Option<PathBuf>,
    },
}

impl Os {
    pub(super) fn run_offline(self) -> Result<Value, Failure> {
        match self {
            Self::Disks => disks::list()
                .map(|disks| json!({ "items": disks }))
                .map_err(|error| {
                    problem(format!("cannot list the disks of this computer: {error}"))
                }),
            Self::Medium {
                image,
                disk,
                erase,
                file,
            } => {
                let target = match (disk, file) {
                    (Some(id), _) => medium::Target::Disk { id, erase },
                    (None, Some(path)) => medium::Target::File(path),
                    (None, None) => unreachable!("clap asks for one of them"),
                };
                medium::create(&image, target, &kept("install-media")?)
            }
        }
    }
}

/// Where this user keeps the keys that this program made for them.
fn kept(what: &str) -> Result<PathBuf, Failure> {
    #[cfg(unix)]
    if rustix::process::geteuid().is_root() {
        use std::os::unix::fs::MetadataExt;
        // sudo may set the home of root, where the user would not find the key.
        let user = std::env::var("SUDO_UID")
            .ok()
            .and_then(|id| id.parse().ok());
        let home = std::env::var_os("HOME").and_then(|home| std::fs::metadata(home).ok());
        if user.is_some_and(|user: u32| user != 0 && home.is_none_or(|home| home.uid() != user)) {
            return Err(problem(
                "use `sudo --preserve-env=HOME`, so that your keys are kept in your own \
                 home directory"
                    .to_owned(),
            ));
        }
    }
    let profiles = ProfileStore::shared()?;
    let state = profiles.root().parent().unwrap_or(profiles.root());
    Ok(state.join(what))
}

/// Writes a new file that only this user can read.
fn save_private(path: &Path, contents: &impl Serialize) -> io::Result<()> {
    if let Some(directory) = path.parent() {
        let mut folder = fs::DirBuilder::new();
        folder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        folder.create(directory)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(&serde_json::to_vec(contents)?)?;
    file.sync_all()
}

fn problem(message: String) -> Failure {
    Failure::Guide(message)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}
