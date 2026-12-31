//! `vm`: a terminal in a virtual machine and its files, with the OpenSSH
//! programs of this computer. They reach the machine through the API: each
//! runs this program again as its proxy command.

use super::{Api, Failure};
use canaveral_sdk::{CanaveralClient, ListOptions, Url, collect_pages};
use clap::{Args, Subcommand};
use std::{
    io::Read,
    path::{Path, PathBuf},
    pin::Pin,
    process::Command as Program,
    sync::Arc,
    task::{Context, Poll, ready},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf, Stdout},
    sync::{Notify, mpsc},
};
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Command {
    /// Open a terminal in a virtual machine, or run one command in it.
    ///
    /// It uses the ssh program of this computer. Your public key has to be in
    /// the machine's "sshKeys", or in the machine itself.
    Ssh {
        /// The virtual machine's name or ID.
        vm: String,
        #[command(flatten)]
        login: Login,
        /// The command to run instead of a terminal.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Copy a file to or from a virtual machine.
    ///
    /// Start the path inside the machine with a colon:
    /// `copy web notes.txt :` or `copy web :/etc/hosts .`
    Copy {
        /// The virtual machine's name or ID.
        vm: String,
        source: String,
        destination: String,
        /// Copy a folder with everything in it.
        #[arg(short, long)]
        recursive: bool,
        #[command(flatten)]
        login: Login,
    },
    /// Carry one connection to the SSH server over stdin and stdout.
    #[command(hide = true)]
    Stream { id: Uuid },
}

#[derive(Args)]
pub(super) struct Login {
    /// The account in the machine.
    #[arg(short, long, default_value = "ubuntu")]
    user: String,
    /// The private key file, if ssh does not find yours by itself.
    #[arg(short, long)]
    identity: Option<PathBuf>,
}

/// The options that this program was started with. The proxy command gets
/// them as environment variables, which need no quoting.
pub(super) struct Given {
    pub api: Option<Url>,
    pub session_file: Option<PathBuf>,
    pub profile: Option<String>,
    pub ca_cert: Option<PathBuf>,
}

impl Given {
    fn pass_on(&self, program: &mut Program) {
        let path = |path: &Option<PathBuf>| path.as_ref().map(|path| path.as_os_str().to_owned());
        for (name, value) in [
            (
                "CANAVERAL_CORE_API",
                self.api.as_ref().map(|url| url.as_str().into()),
            ),
            ("CANAVERAL_CORE_SESSION_FILE", path(&self.session_file)),
            (
                "CANAVERAL_CORE_PROFILE",
                self.profile.as_ref().map(Into::into),
            ),
            ("CANAVERAL_CORE_CA_CERT", path(&self.ca_cert)),
        ] {
            match value {
                Some(value) => program.env(name, value),
                None => program.env_remove(name),
            };
        }
    }
}

impl Command {
    pub(super) async fn run(
        self,
        api: &Api,
        organisation: Uuid,
        project: Uuid,
        given: &Given,
    ) -> Result<(), Failure> {
        let client = api.client.with_credentials(api.session()?);
        let (name, vm, login) = match &self {
            Self::Stream { id } => {
                let stream = client.open_vm_ssh(organisation, project, *id).await?;
                let ended = Arc::new(Notify::new());
                let output = Output {
                    stdout: tokio::io::stdout(),
                    ended: ended.clone(),
                };
                let mut local = tokio::io::join(Input::open(), output);
                // ssh waits for this program to end, with its own side open.
                tokio::select! {
                    done = stream.relay(&mut local) => done?,
                    () = ended.notified() => {}
                }
                return Ok(());
            }
            Self::Ssh { vm, login, .. } => ("ssh", vm, login),
            Self::Copy { vm, login, .. } => ("scp", vm, login),
        };
        // Before the lookup, so that a mistake costs no request.
        let mut words = match &self {
            Self::Copy {
                source,
                destination,
                ..
            } => sides(source, destination)?,
            Self::Ssh { command, .. } => command.clone(),
            Self::Stream { .. } => unreachable!("returned above"),
        };
        let id = find(&client, organisation, project, vm).await?;
        let mut program = Program::new(name);
        given.pass_on(&mut program);
        let known = api.store.path().with_file_name("known_vms");
        program.args(options(organisation, project, id, login, &known)?);
        match &self {
            Self::Copy { recursive, .. } => {
                if *recursive {
                    program.arg("-r");
                }
                for word in &mut words {
                    if word.starts_with(':') {
                        word.insert_str(0, &id.to_string());
                    }
                }
            }
            _ => {
                // Without the dashes ssh takes options from the command too.
                program.arg("--").arg(id.to_string());
            }
        }
        Err(become_program(program.args(words)))
    }
}

/// The two paths of a copy, of which one is inside the machine.
fn sides(source: &str, destination: &str) -> Result<Vec<String>, Failure> {
    if source.starts_with(':') == destination.starts_with(':') {
        return Err(crate::local(
            "start the path inside the virtual machine with a colon, and only that one, \
             such as :/etc/hosts",
        ));
    }
    // scp takes a colon in a local name for a host, and a dash for an option.
    Ok([source, destination]
        .map(|path| {
            if path.starts_with(':') || Path::new(path).is_absolute() {
                path.to_owned()
            } else {
                format!("./{path}")
            }
        })
        .into())
}

/// What ssh and scp both need to reach this machine and no other.
fn options(
    organisation: Uuid,
    project: Uuid,
    id: Uuid,
    login: &Login,
    known: &Path,
) -> Result<Vec<String>, Failure> {
    let unusable = || crate::local("a path of this program or its settings is not valid text");
    let program = std::env::current_exe()
        .ok()
        .and_then(|path| Some(path.to_str()?.to_owned()))
        .ok_or_else(unusable)?;
    // ssh expands a percent sign, and gives the command to a shell.
    let quoted = if cfg!(windows) {
        format!("\"{program}\"")
    } else {
        format!("'{}'", program.replace('\'', r"'\''"))
    };
    let known = known.to_str().ok_or_else(unusable)?;
    let mut options = Vec::new();
    for option in [
        format!(
            "ProxyCommand={} vm --organisation {organisation} --project {project} stream {id}",
            quoted.replace('%', "%%")
        ),
        format!("User={}", login.user),
        // The ID names the machine, also after it is renamed. Its key is
        // remembered at the first connection and has to stay the same.
        format!("UserKnownHostsFile=\"{}\"", known.replace('%', "%%")),
        "StrictHostKeyChecking=accept-new".to_owned(),
    ] {
        options.extend(["-o".to_owned(), option]);
    }
    if let Some(identity) = &login.identity {
        let identity = identity.to_str().ok_or_else(unusable)?;
        options.extend(["-i".to_owned(), identity.to_owned()]);
    }
    Ok(options)
}

/// Lets `program` take this one's place, with its terminal and exit code.
fn become_program(program: &mut Program) -> Failure {
    #[cfg(unix)]
    let _ = std::os::unix::process::CommandExt::exec(program);
    #[cfg(not(unix))]
    if let Ok(status) = program.status() {
        std::process::exit(status.code().unwrap_or(1));
    }
    crate::local("this needs the ssh and scp programs of OpenSSH, which were not found")
}

/// The one virtual machine of the project with this name or ID.
async fn find(
    client: &CanaveralClient,
    organisation: Uuid,
    project: Uuid,
    wanted: &str,
) -> Result<Uuid, Failure> {
    if let Ok(id) = wanted.parse() {
        return Ok(id);
    }
    let lister = client.clone();
    let vms = collect_pages(move |cursor| {
        let limit = None;
        lister.list_vms(organisation, project, ListOptions { cursor, limit })
    })
    .await?;
    let mut matching = vms
        .items
        .iter()
        .filter(|vm| vm["spec"]["name"] == wanted)
        .filter_map(|vm| vm["id"].as_str()?.parse().ok());
    match (matching.next(), matching.next()) {
        (Some(id), None) => Ok(id),
        (None, _) => Err(crate::local(
            "the project has no virtual machine with that name",
        )),
        (Some(_), Some(_)) => Err(crate::local(
            "several virtual machines have that name; use the ID",
        )),
    }
}

/// Standard input, read by a thread that nobody waits for: the program ends
/// when the connection does, whatever ssh still has open.
struct Input {
    chunks: mpsc::Receiver<Vec<u8>>,
    chunk: Vec<u8>,
}

impl Input {
    fn open() -> Self {
        let (sender, chunks) = mpsc::channel(4);
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buffer = vec![0; 32 * 1024];
            loop {
                match stdin.read(&mut buffer) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Ok(0) | Err(_) => return,
                    Ok(read) => {
                        if sender.blocking_send(buffer[..read].to_vec()).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        Self {
            chunks,
            chunk: Vec::new(),
        }
    }
}

impl AsyncRead for Input {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        into: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.chunk.is_empty() {
            self.chunk = ready!(self.chunks.poll_recv(context)).unwrap_or_default();
        }
        let part = self.chunk.len().min(into.remaining());
        into.put_slice(&self.chunk[..part]);
        self.chunk.drain(..part);
        Poll::Ready(Ok(()))
    }
}

/// Standard output, which says so once it has the machine's last bytes.
struct Output {
    stdout: Stdout,
    ended: Arc<Notify>,
}

impl AsyncWrite for Output {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stdout).poll_write(context, bytes)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdout).poll_flush(context)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        ready!(Pin::new(&mut self.stdout).poll_flush(context))?;
        self.ended.notify_one();
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_has_one_side_in_the_machine() {
        assert_eq!(
            sides("-odd:name", ":/srv/").unwrap(),
            ["./-odd:name", ":/srv/"]
        );
        assert_eq!(
            sides(":notes", "/tmp/notes").unwrap(),
            [":notes", "/tmp/notes"]
        );
        for (source, destination) in [("a", "b"), (":a", ":b")] {
            assert!(matches!(
                sides(source, destination),
                Err(Failure::Local(problem)) if problem.contains("colon")
            ));
        }
    }
}
