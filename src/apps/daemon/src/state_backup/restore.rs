//! Turn a backup into the state of a new machine.

use super::{
    Contents, IDENTITY, OPTIONAL, PREVIOUS_SECRETS_KEY, Part, SECRETS_KEY, STORE, WRAPPING_KEYS,
    missing_key, sealed, secrets_query,
};
use crate::{
    config, local,
    local_cli::Failure,
    node_enrolment::{self, BootstrapReplica, lock_directory, mesh},
    private_file,
};
use canaveral_domain::{
    Actor, CredentialKind, Query, QueryKind, View, parse_backup_unlock, recovery_key_fingerprint,
};
use canaveral_store::{
    STATE_FORMAT_VERSION, StoreMarker,
    backup::{read_stopped, restore_backup_image},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use zeroize::Zeroizing;

/// Holds the new state until every file is in place. While it exists the
/// daemon does not start, and another restore replaces what is there.
const STAGING: &str = "restore-in-progress";
/// Left by a restore for the first start, which removes it.
const RESTORED: &str = "restored.json";
const LOCK: &str = "daemon-state.lock";
/// How long a restored node waits before it lets anything run: the 90 seconds
/// of a lease, and time for clocks that differ. Everything the lost node
/// allowed to run has stopped by then.
const HOLD: Duration = Duration::from_secs(105);
const UNLOCK_LIMIT: u64 = 1024;

#[derive(clap::Args)]
pub(crate) struct Restore {
    /// The backup, as made by the lost control node.
    file: PathBuf,
    #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    system: bool,
}

impl Restore {
    pub(crate) async fn run(self) -> Result<Value, Failure> {
        let state = config::state_path(self.system, self.state_dir)?;
        let _lock = lock_directory(&state)?;
        // A restore clears the state directory.
        if self
            .file
            .canonicalize()
            .and_then(|file| Ok(file.starts_with(state.canonicalize()?)))
            .map_err(|_| local("could not open the backup file"))?
        {
            return Err(local(
                "move the backup out of the state directory first; a restore replaces what is there",
            ));
        }
        let file = File::open(&self.file).map_err(|_| local("could not open the backup file"))?;
        let mut file = BufReader::new(file);
        let (header, bytes) = sealed::read_header(&mut file).map_err(startup)?;
        if header.state_format > STATE_FORMAT_VERSION {
            return Err(local(
                "a newer version made this backup; restore it with that version or a later one",
            ));
        }
        let replaced = replaceable(&state).await?;
        let request = header.request;
        let _ = writeln!(
            io::stderr(),
            "This brings the cluster back as it was at {}.\n\
             It does not bring back:\n\
             - anything created, changed or deleted after that. A service created later is\n  \
               removed from its machine, and a service deleted later runs again;\n\
             - volumes on the lost machine itself. Volumes on other machines keep their data;\n\
             - the move of a volume to another machine that finished after that, also one that\n  \
               had already started. The volume is back on its old machine, and its service can\n  \
               start there without what was written since the move. What a service wrote since\n  \
               is still on the other machine. If a move finished after that time, stop here and\n  \
               use a backup made after it finished. If there is none, first read\n  \
               \"If a volume moved after the backup\" in the README of canaverald;\n\
             - machines that joined later. Join them again. A machine removed later is back.\n\
             Every service stops on all machines before it starts again. Allow a few minutes.\n\n\
             Once you start this machine, it takes over for good: if the original control node\n\
             still runs and they reach each other, the original stops and cannot start again.\n\
             To try a restore, use a machine without a network to the cluster.\n\n\
             To unlock this backup, run this on the machine that has the recovery key\n\
             {}:\n\n  canaveral backup unlock --key-file FILE {}\n\n\
             Then paste the unlock code here:",
            made(request.created_at),
            recovery_key_fingerprint(&request.recipient),
            request.encode(),
        );
        let mut code = Zeroizing::new(String::new());
        io::stdin()
            .lock()
            .take(UNLOCK_LIMIT)
            .read_line(&mut code)
            .map_err(|_| local("could not read the unlock code"))?;
        let key = Zeroizing::new(
            parse_backup_unlock(&code).ok_or_else(|| local("that is not an unlock code"))?,
        );
        let age = node_enrolment::now()
            .checked_sub(request.created_at)
            .ok_or_else(|| {
                local("this machine's clock is behind the time of the backup; set the clock first")
            })?;
        let content = sealed::Opener::new(file, bytes, &key);
        let (restored, warnings) =
            restore(&state, replaced, content, request.installation_id, age).await?;
        let mut report = json!({
            "installationId": request.installation_id,
            "backupMadeAt": request.created_at,
            "addresses": restored,
        });
        // Their places are settings, which this command does not read.
        let mut keys = Vec::new();
        for key in WRAPPING_KEYS.map(|name| state.join(name)) {
            if key.try_exists().map_err(startup)? {
                keys.push(key);
            }
        }
        if !keys.is_empty() {
            report["wrappingKeyFiles"] = json!(keys);
        }
        if !warnings.is_empty() {
            report["warnings"] = json!(warnings);
        }
        Ok(report)
    }
}

fn made(at: u64) -> String {
    i64::try_from(at)
        .ok()
        .and_then(|at| time::OffsetDateTime::from_unix_timestamp(at).ok())
        .and_then(|at| {
            at.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| "an unknown time".into())
}

fn startup(error: io::Error) -> Failure {
    Failure::Startup(error.to_string())
}

fn unwritable(error: io::Error) -> Failure {
    Failure::Startup(format!("could not write the restored state: {error}"))
}

/// What a restore replaces in the state directory. Refuse when it holds
/// something worth keeping: it must be empty, or hold a restore that did not
/// finish, or an installation nobody set up, as after `canaverald install`.
async fn replaceable(state: &Path) -> Result<Vec<PathBuf>, Failure> {
    let mut found = Vec::new();
    for entry in fs::read_dir(state).map_err(startup)? {
        let entry = entry.map_err(startup)?;
        if ![LOCK, STAGING, "lost+found"]
            .iter()
            .any(|kept| entry.file_name() == *kept)
        {
            found.push(entry.path());
        }
    }
    if found.is_empty() || unfinished(state) || never_set_up(state).await {
        Ok(found)
    } else {
        Err(local(
            "this machine already belongs to an installation; restore onto a new one",
        ))
    }
}

fn unfinished(state: &Path) -> bool {
    // Assume the worst when it cannot be told.
    !matches!(state.join(STAGING).try_exists(), Ok(false))
}

fn remove(path: &Path) -> io::Result<()> {
    if path.symlink_metadata()?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Whether the setup credential in `state` still waits for its first
/// operator. Nobody can have put anything into such an installation.
async fn never_set_up(state: &Path) -> bool {
    let Ok(token) = private_file::read_owned_credential(&state.join("operator-setup.token")) else {
        return false;
    };
    let (Ok(verifier), Some(identity)) = (
        CredentialKind::Setup.verifier(&token),
        private_file::read(&state.join("identity.json"))
            .ok()
            .and_then(|marker| serde_json::from_str::<StoreMarker>(&marker).ok()),
    ) else {
        return false;
    };
    let query = Query {
        actor: Actor::Internal,
        kind: QueryKind::LocalInstallationStatus {
            setup: Some(verifier),
        },
        // Also when the credential has expired since.
        at: 0,
    };
    matches!(
        read_stopped(state.join(STORE), identity, query).await,
        Ok(View::LocalInstallationStatus {
            setup_active: true,
            ..
        })
    )
}

fn sync(directory: &Path) -> io::Result<()> {
    File::open(directory)?.sync_all()
}

/// Unpack `content` into `state` and return the addresses this machine needs.
/// Until everything is ready, a failure leaves `state` as it was.
async fn restore(
    state: &Path,
    replaced: Vec<PathBuf>,
    content: impl Read,
    installation: uuid::Uuid,
    age: u64,
) -> Result<(Vec<Value>, Vec<String>), Failure> {
    let staging = state.join(STAGING);
    let interrupted = unfinished(state);
    if interrupted {
        fs::remove_dir_all(staging.join("new"))
            .or_else(|error| match error.kind() {
                io::ErrorKind::NotFound => Ok(()),
                _ => Err(error),
            })
            .map_err(unwritable)?;
    }
    let new = staging.join("new");
    private_file::private_state_dir(&new).map_err(unwritable)?;
    let prepared = prepare(&new, content, installation, age).await;
    let (contents, addresses, warnings) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            // An earlier attempt may have replaced files already. Then the
            // directory stays marked until a restore succeeds.
            if !interrupted {
                let _ = fs::remove_dir_all(&staging);
            }
            return Err(error);
        }
    };

    // The daemon refuses to start while the staging directory is there, so
    // an interruption from here on leaves nothing half restored in use.
    sync(state).map_err(unwritable)?;
    for path in replaced {
        remove(&path).map_err(unwritable)?;
    }
    let names = contents.files.iter().map(|part| part.name.as_str());
    for name in names
        .filter(|name| *name != STORE)
        .chain([RESTORED, "store"])
    {
        fs::rename(new.join(name), state.join(name)).map_err(unwritable)?;
    }
    sync(state).map_err(unwritable)?;
    fs::remove_dir_all(&staging).map_err(unwritable)?;
    sync(state).map_err(unwritable)?;
    Ok((addresses, warnings))
}

/// Build the complete new state in `new`.
async fn prepare(
    new: &Path,
    content: impl Read,
    installation: uuid::Uuid,
    age: u64,
) -> Result<(Contents, Vec<Value>, Vec<String>), Failure> {
    let mut contents = unpack(content, new)?;
    if contents.state.identity.installation_id != installation {
        return Err(local("the backup is damaged"));
    }
    restore_backup_image(new.join(STORE), contents.state.identity, age)
        .await
        .map_err(|error| Failure::Startup(format!("could not restore the state: {error}")))?;
    let secrets = read_stopped(new.join(STORE), contents.state.identity, secrets_query())
        .await
        .map_err(|_| local("could not check the project secrets in the restored state"))?;
    let View::SecretsBackupKeys(keys) = secrets else {
        return Err(local(
            "could not check the project secrets in the restored state",
        ));
    };
    let mut warnings = Vec::new();
    let canonical = new.join(SECRETS_KEY);
    for (name, (id, values)) in [SECRETS_KEY, PREVIOUS_SECRETS_KEY].into_iter().zip(keys) {
        let path = new.join(name);
        let mut bytes = Zeroizing::new(Vec::new());
        let present = contents.files.iter().any(|part| part.name == name);
        let usable = present
            && private_file::open_private(&path, false)
                .and_then(|file| file.take(256).read_to_end(&mut bytes))
                .is_ok()
            && crate::service_secrets::backup_key_matches(&bytes, id);
        if !usable {
            warnings.push(missing_key(name, values));
            contents.files.retain(|part| part.name != name);
            continue;
        }
        // Keep versioned copies of both keys so a restored in-progress
        // replacement can resume even if the previous key was unavailable.
        let version = crate::service_secrets::versioned_key_path(&canonical, id);
        fs::hard_link(&path, &version).map_err(unwritable)?;
        let version_name = version.file_name().unwrap().to_string_lossy().into_owned();
        contents.files.push(Part {
            name: version_name,
            size: bytes.len() as u64,
        });
    }
    contents
        .files
        .retain(|part| part.name != PREVIOUS_SECRETS_KEY);
    // The lost node may come back with the old key. Other nodes must not send
    // their traffic to it, wherever it is.
    if new.join(mesh::KEY_FILE).try_exists().map_err(unwritable)? {
        mesh::IdentityFile::rotate_restored(new)?;
    }
    let addresses = BootstrapReplica::addresses(new)?;
    private_file::write_durable(&new.join(RESTORED), b"{}", true).map_err(unwritable)?;
    Ok((contents, addresses, warnings))
}

fn unpack(mut content: impl Read, new: &Path) -> Result<Contents, Failure> {
    let damaged = || local("the backup is damaged");
    let mut size = [0; 4];
    content.read_exact(&mut size).map_err(startup)?;
    let size = u32::from_be_bytes(size);
    if size > 64 * 1024 {
        return Err(damaged());
    }
    let mut manifest = vec![0; size as usize];
    content.read_exact(&mut manifest).map_err(startup)?;
    let contents: Contents = serde_json::from_slice(&manifest).map_err(|_| damaged())?;
    let known = |name: &str| {
        IDENTITY.contains(&name)
            || OPTIONAL.contains(&name)
            || WRAPPING_KEYS.contains(&name)
            || name == PREVIOUS_SECRETS_KEY
            || name == STORE
    };
    let complete = IDENTITY
        .iter()
        .chain([&STORE])
        .all(|name| contents.files.iter().any(|part| part.name == *name));
    if !complete || !contents.files.iter().all(|part| known(&part.name)) {
        return Err(damaged());
    }
    private_file::private_state_dir(&new.join("store")).map_err(unwritable)?;
    for part in &contents.files {
        let path = new.join(&part.name);
        let mut out = private_file::open_private(&path, true).map_err(unwritable)?;
        let copied = io::copy(&mut (&mut content).take(part.size), &mut out).map_err(startup)?;
        if copied != part.size {
            return Err(damaged());
        }
        out.sync_all().map_err(unwritable)?;
    }
    // Reading to the end also authenticates it.
    if content.read(&mut [0]).map_err(startup)? != 0 {
        return Err(damaged());
    }
    Ok(contents)
}

/// Refuse to use a state directory in which a restore did not finish.
pub(crate) fn refuse_unfinished(state: &Path) -> Result<(), Failure> {
    if unfinished(state) {
        return Err(local(
            "a restore did not finish in this state directory; run `canaverald restore` again",
        ));
    }
    Ok(())
}

/// At the first start after a restore, wait until everything the lost node
/// allowed to run has stopped. A stop before that starts the wait again.
pub(crate) async fn hold(state: &Path) {
    let path = state.join(RESTORED);
    if matches!(path.try_exists(), Ok(false)) {
        return;
    }
    tracing::warn!(
        condition = "restored_state_hold",
        seconds = HOLD.as_secs(),
        "this control node was restored from a backup; services start after a wait"
    );
    tokio::time::sleep(HOLD).await;
    if let Err(error) = private_file::remove_durable(&path) {
        // Harmless: the next start waits once more.
        tracing::warn!(condition = "restored_state_marker_kept", %error, "could not finish the restore");
    }
    tracing::info!(
        condition = "restored_state_active",
        "the restored control node is active"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{service_secrets::Custody, state_backup::Settings};
    use canaveral_domain::{
        Applied, Command, CommandV2, Fingerprint, Mutation, Operation, Outcome, ProjectScope,
        SealedServiceSecret, ServiceSecrets, Store, secret_object, testing::journal,
    };
    use canaveral_store::{SnapshotLimits, SqliteStore};
    use canaverald::{SecretCustody, SecretIntent};
    use curve25519_dalek::montgomery::MontgomeryPoint;
    use ed25519_dalek::SigningKey;
    use std::{net::SocketAddr, sync::Arc};
    use uuid::Uuid;

    async fn open_control(state: &Path, bind: SocketAddr) -> SqliteStore {
        let database = state.join(STORE);
        let mut replica = BootstrapReplica::prepare(state, &database, Some(bind))
            .unwrap()
            .unwrap();
        let (store, _) = replica
            .open(
                state,
                &database,
                SnapshotLimits::default(),
                3_600,
                Vec::new(),
                Some(bind),
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !matches!(store.local_raft_role_term(), Some(("leader", _))) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the sole voter became leader");
        store
    }

    async fn write_secret(
        store: &SqliteStore,
        custody: &Custody,
        project: ProjectScope,
        name: &str,
    ) -> SealedServiceSecret {
        let id = Uuid::new_v4();
        let operation_id = Uuid::new_v4();
        let (sealed, fingerprint) = custody
            .seal(SecretIntent {
                project,
                secret_id: id,
                operation_id,
                revision: 1,
                name: Some(name),
                value: name.as_bytes(),
            })
            .await
            .unwrap();
        let created = store
            .propose(Command::V2(CommandV2 {
                actor: journal::owner_session(),
                at: journal::START,
                operation: Some(Operation {
                    id: operation_id,
                    fingerprint,
                }),
                if_match: None,
                mutation: Mutation::CreateSecret {
                    object: secret_object(project, id),
                    name: name.into(),
                    sealed: sealed.clone(),
                },
            }))
            .await
            .unwrap();
        assert!(matches!(created, Outcome::V1(Applied::Resource(_))));
        SealedServiceSecret {
            id,
            name: name.into(),
            revision: 1,
            sealed,
        }
    }

    #[tokio::test]
    async fn a_backup_during_replacement_restores_both_values_and_finishes_resealing() {
        let source = tempfile::tempdir().unwrap();
        let bind = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let store = Arc::new(open_control(source.path(), bind).await);
        let project = {
            let mut project = None;
            for step in journal::first_release_journal() {
                let Command::V2(mut command) = step.command;
                command.at = journal::START;
                match &mut command.mutation {
                    Mutation::Initialise {
                        installation_id,
                        node_id,
                        ..
                    } => {
                        *installation_id = store.identity().installation_id;
                        *node_id = store.identity().node_id;
                    }
                    Mutation::CreateProject { project: scope, .. } => project = Some(*scope),
                    _ => {}
                }
                let applied = store.propose(Command::V2(command)).await.unwrap();
                if project.is_some() {
                    assert!(matches!(applied, Outcome::V1(Applied::Resource(_))));
                    break;
                }
            }
            project.unwrap()
        };
        let recovery = SigningKey::from_bytes(&[7; 32]);
        let request = Uuid::new_v4();
        let propose = async |id: Uuid, mutation| {
            assert_eq!(
                store
                    .propose(Command::V2(CommandV2 {
                        actor: journal::operator_session(),
                        at: journal::START,
                        operation: Some(Operation {
                            id,
                            fingerprint: Fingerprint::of(id.as_bytes()),
                        }),
                        if_match: None,
                        mutation,
                    }))
                    .await
                    .unwrap(),
                Applied::Empty.into()
            );
        };
        propose(
            Uuid::new_v4(),
            Mutation::RegisterRecoveryKey {
                public_key: recovery.verifying_key().to_bytes(),
            },
        )
        .await;
        let keys = source.path().join(SECRETS_KEY);
        let custody = Custody::new(store.clone(), keys.clone());
        let old = write_secret(&store, &custody, project, "before").await;
        propose(request, Mutation::ReplaceSecretsKey).await;
        custody.rotate_once().await.unwrap();
        custody.rotate_once().await.unwrap();
        let new = write_secret(&store, &custody, project, "during").await;
        assert_ne!(old.sealed.key_id(), new.sealed.key_id());
        let keys_before = read(&store, secrets_query()).await;
        assert_eq!(
            keys_before,
            View::SecretsBackupKeys(vec![(new.sealed.key_id(), 1), (old.sealed.key_id(), 1)])
        );
        let (backup, warning) = super::super::create(
            &store,
            &Settings {
                state: source.path().into(),
                wrapping_keys: [source.path().join(WRAPPING_KEYS[0]), keys],
                folder: None,
                every: Duration::ZERO,
            },
            journal::START,
        )
        .await
        .unwrap();
        assert!(warning.is_none());
        drop(custody);
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();

        let destination = tempfile::tempdir().unwrap();
        let mut file = BufReader::new(File::open(backup).unwrap());
        let (header, bytes) = sealed::read_header(&mut file).unwrap();
        let key = Zeroizing::new(
            header
                .request
                .key(
                    &MontgomeryPoint(header.request.ephemeral)
                        .mul_clamped(recovery.to_scalar_bytes())
                        .to_bytes(),
                )
                .unwrap(),
        );
        let (_, warnings) = restore(
            destination.path(),
            Vec::new(),
            sealed::Opener::new(file, bytes, &key),
            header.request.installation_id,
            0,
        )
        .await
        .unwrap();
        assert!(warnings.is_empty());
        let store = Arc::new(open_control(destination.path(), bind).await);
        let custody = Custody::new(store.clone(), destination.path().join(SECRETS_KEY));
        assert_eq!(read(&store, secrets_query()).await, keys_before);
        let current = new.sealed.key_id();
        let opened = custody
            .open(&ServiceSecrets {
                project,
                revisions: [(old.id, old.revision), (new.id, new.revision)].into(),
                values: vec![old, new],
            })
            .await
            .unwrap();
        assert_eq!(opened.len(), 2);
        assert_eq!(opened[0].value.expose(), b"before");
        assert_eq!(opened[1].value.expose(), b"during");
        for _ in 0..4 {
            custody.rotate_once().await.unwrap();
        }
        let View::SecretsKeyStatus(status) = read(
            &store,
            Query {
                actor: journal::operator_session(),
                at: journal::START,
                kind: QueryKind::SecretsKeyStatus,
            },
        )
        .await
        else {
            panic!("missing replacement status");
        };
        assert_eq!(status.request, Some(request));
        assert!(status.old_key_retired);
        assert!(status.reentry.is_empty());
        assert_eq!(
            read(&store, secrets_query()).await,
            View::SecretsBackupKeys(vec![(current, 2)])
        );
        drop(custody);
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }

    async fn read(store: &SqliteStore, query: Query) -> View {
        store.read(query).await.unwrap().unwrap().value
    }

    fn names(state: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(state)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    async fn restore_damaged(state: &Path) -> Failure {
        let replaced = replaceable(state).await.unwrap();
        let content = [0, 0, 0, 2, b'{', b'}'].as_slice();
        restore(state, replaced, content, uuid::Uuid::from_u128(1), 0)
            .await
            .unwrap_err()
    }

    #[tokio::test]
    async fn a_failed_restore_changes_nothing_and_an_unfinished_one_can_be_repeated() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path();
        fs::write(state.join(LOCK), b"").unwrap();
        restore_damaged(state).await;
        assert_eq!(names(state), [LOCK]);
        refuse_unfinished(state).unwrap();

        // An installation in use is never replaced.
        fs::write(state.join("identity.json"), b"{}").unwrap();
        assert!(replaceable(state).await.is_err());

        // Unless a restore stopped half way while putting its files there.
        fs::create_dir_all(state.join(STAGING).join("new")).unwrap();
        assert!(refuse_unfinished(state).is_err());
        restore_damaged(state).await;
        assert!(refuse_unfinished(state).is_err());
        assert_eq!(
            replaceable(state).await.unwrap(),
            [state.join("identity.json")]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_start_waits_out_the_leases_of_the_lost_node() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join(RESTORED);
        let start = tokio::time::Instant::now();
        hold(directory.path()).await;
        assert_eq!(start.elapsed(), Duration::ZERO);

        fs::write(&marker, b"{}").unwrap();
        // A stop during the wait starts it again.
        assert!(
            tokio::time::timeout(HOLD - Duration::from_secs(1), hold(directory.path()))
                .await
                .is_err()
        );
        assert!(marker.exists());
        let start = tokio::time::Instant::now();
        hold(directory.path()).await;
        assert!(start.elapsed() >= HOLD);
        assert!(!marker.exists());
    }
}
