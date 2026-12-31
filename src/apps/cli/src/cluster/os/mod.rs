//! Installs Canaveral OS on a machine. Works without a cluster, because the
//! first machine of a cluster needs it too.

mod disks;
mod link;
mod machine;
mod medium;
mod reach;
mod recovery;

use super::Failure;
use canaveral_sdk::stored::state_directory;
use clap::Subcommand;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, ErrorKind, Read, Write},
    net::IpAddr,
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
        /// The id of a disk, from `canaveral os disks`. It is good until the
        /// disk is unplugged or its partitions change.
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
    /// List the machines on this network that started from a medium of yours,
    /// with their disks. This changes nothing on them.
    Machines {
        /// Look at this address only, also outside this network.
        #[arg(long)]
        address: Option<IpAddr>,
    },
    /// Install Canaveral OS on one disk of one machine, and restart it. The
    /// data of a machine with a security chip (TPM 2.0) is encrypted, and its
    /// recovery key is saved on this computer. So is a key that reaches the
    /// machine directly when its cluster is down.
    Install {
        /// The approval of the disk, from `canaveral os machines`. It is valid
        /// until the machine starts again or the disk changes.
        approval: String,
        /// What to call the machine.
        #[arg(long, required_unless_present = "keep_data")]
        name: Option<String>,
        /// Agree to lose everything on that disk.
        #[arg(long)]
        erase: bool,
        /// Join a cluster with the code in this file, or - for standard input.
        /// `canaveral join-token create` makes one.
        #[arg(long)]
        join_code_file: Option<PathBuf>,
        /// The releases that the machine gets its updates from.
        #[arg(long, value_enum, default_value = "stable")]
        track: Track,
        /// Replace only the system on that disk. The machine keeps its name,
        /// its place in the cluster and all its data.
        #[arg(long, conflicts_with_all = ["name", "erase", "join_code_file", "track"])]
        keep_data: bool,
        /// Open the encrypted data with the key in this file, instead of the
        /// keys that this computer saved for that disk.
        #[arg(long, requires = "keep_data")]
        recovery_key_file: Option<PathBuf>,
        #[arg(long)]
        address: Option<IpAddr>,
    },
}

/// Which releases a machine installs.
#[derive(Clone, Copy, Serialize, clap::ValueEnum)]
#[serde(rename_all = "camelCase")]
pub(super) enum Track {
    Dev,
    Nightly,
    Stable,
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
            Self::Machines { address } => machine::list(&kept("install-media")?, address),
            Self::Install {
                approval,
                name,
                erase,
                join_code_file,
                track,
                keep_data: _,
                recovery_key_file,
                address,
            } => {
                let data = match name {
                    Some(name) => machine::Data::New {
                        name,
                        join: join_code_file.as_deref().map(join_code).transpose()?,
                        track,
                    },
                    None => machine::Data::Keep {
                        recovery_key: recovery_key_file
                            .as_deref()
                            .map(recovery::read)
                            .transpose()?,
                    },
                };
                let order = machine::Order {
                    approval,
                    erase,
                    data,
                    address,
                    recovery_keys: kept("recovery-keys")?,
                    machines: kept("machines")?,
                };
                machine::install(&kept("install-media")?, &order)
            }
        }
    }
}

fn join_code(path: &Path) -> Result<String, Failure> {
    let mut text = String::new();
    let read = if path == Path::new("-") {
        std::io::stdin().take(1 << 20).read_to_string(&mut text)
    } else {
        std::fs::File::open(path).and_then(|file| file.take(1 << 20).read_to_string(&mut text))
    };
    read.map_err(|error| problem(format!("cannot read the join code: {error}")))?;
    let code = text.trim();
    if !code.starts_with("cnv1.") {
        return Err(problem(
            "this is not a join code. Use the `joinString` of `canaveral join-token create`"
                .to_owned(),
        ));
    }
    Ok(code.to_owned())
}

/// Keeps the keys in the place where the user looks for them without sudo.
const SUDO: &str = "sudo --preserve-env=HOME,XDG_STATE_HOME";

/// The user who called this program with sudo, and their group. What it makes
/// belongs to them and not to root: they need it later, without sudo.
#[cfg(unix)]
fn caller() -> Option<(u32, u32)> {
    if !rustix::process::geteuid().is_root() {
        return None;
    }
    let id = |name| std::env::var(name).ok()?.parse().ok();
    let user = id("SUDO_UID").filter(|&user| user != 0)?;
    Some((user, id("SUDO_GID")?))
}

/// Where this user keeps the keys that this program made for them.
fn kept(what: &str) -> Result<PathBuf, Failure> {
    #[cfg(unix)]
    if let Some((user, _)) = caller() {
        use std::os::unix::fs::MetadataExt;
        // sudo may set the home of root, where the user would not find the key.
        let home = std::env::var_os("HOME").and_then(|home| fs::metadata(home).ok());
        if home.is_none_or(|home| home.uid() != user) {
            return Err(problem(format!(
                "use `{SUDO}`, so that your keys are kept in your own home directory"
            )));
        }
    }
    Ok(state_directory()?.join(what))
}

/// Makes a folder that only this user can look into, and the ones above it.
fn private_folder(folder: &Path) -> io::Result<()> {
    if folder.is_dir() {
        return Ok(());
    }
    if let Some(above) = folder.parent() {
        private_folder(above)?;
    }
    let mut new = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
    match new.create(folder) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Ok(()),
        made => made?,
    }
    #[cfg(unix)]
    if let Some((user, group)) = caller() {
        std::os::unix::fs::lchown(folder, Some(user), Some(group))
            .inspect_err(|_| drop(fs::remove_dir(folder)))?;
    }
    Ok(())
}

/// Makes a new file that only this user can read.
fn private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path)?;
    #[cfg(unix)]
    if let Some((user, group)) = caller() {
        // Some file systems, such as FAT, have no owners.
        std::os::unix::fs::fchown(&file, Some(user), Some(group))
            .inspect_err(|_| drop(fs::remove_file(path)))?;
    }
    Ok(file)
}

/// Saves something in a new file that only this user can read.
fn save_private(path: &Path, contents: &impl Serialize) -> io::Result<()> {
    save_private_bytes(path, &serde_json::to_vec(contents)?)
}

fn save_private_bytes(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        private_folder(folder)?;
    }
    let mut file = private_file(path)?;
    let saved = file.write_all(contents).and_then(|()| file.sync_all());
    if saved.is_err() {
        // Half a key helps nobody.
        let _ = fs::remove_file(path);
    }
    saved
}

/// Parts of a message can come from a disk or from another computer.
fn problem(message: String) -> Failure {
    Failure::Guide(super::render::safe(&message))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}
