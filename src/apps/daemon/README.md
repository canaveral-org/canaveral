# Canaveral daemon

`canaverald` serves the [Canaveral API](../../core/api/openapi.yaml) and
reports the local node's inventory. It keeps its state in SQLite. It runs on
Linux and macOS.

A single node is the supported setup. Clustering, joined machines, the mesh,
virtual machines, containers and failover are previews with fixture evidence
only. See the [evidence](../../../docs/evidence.md).

To run it as a system service, see the [installer](install/README.md).

## Run locally

```sh
cargo build -p canaverald --locked
canaverald serve
```

By default it listens on `http://127.0.0.1:8080`.

## First setup

On first start the daemon writes `operator-setup.token` (mode 0600) in the
state directory. A foreground daemon prints its path. Redeem it with the
[CLI](../cli/README.md#first-setup). It expires within 24 hours. The file is
removed once it is redeemed or expired. `canaverald setup-credential` prints a
pending credential. Treat it as a password.

A CLI newer than 0.10.0-rc.1 also creates the installation recovery key file
during setup. Move it offline and keep it secret.

## TLS and network

- A listener that is not on loopback requires TLS. Set both `tls_cert` and
  `tls_key` (PEM).
- Set `origin` to the exact address browsers use, with scheme and any
  non-default port.
- To reach a loopback listener from another machine, use an SSH port forward.

## Console in a browser

The daemon serves the Console at the address of its API, so nothing else has to
run: open `http://127.0.0.1:8080` and sign in with an account ID and password.
Every release carries it. A build of your own does when
`CANAVERAL_CONSOLE_WEB` names [the page](../console/README.md#build-it-for-a-browser)
while `cargo` builds; without it, only the API answers.

- Use exactly the address in `origin`. At another one, the daemon shows a link
  to it, because a browser cannot sign in there. A proxy in front has to pass
  the `Host` header on unchanged.
- An SSH port forward has to use the same port on both sides:
  `ssh -L 8080:127.0.0.1:8080 HOST`.
- Give the cluster a host name of its own. Browsers share sign-ins between the
  ports of a host, so another service on that name could read them.
- It needs a current browser with WebGPU or WebGL 2.

## Commands

| Command | Does |
| --- | --- |
| `serve` | Run the daemon. `--system` uses the system paths. |
| `install`, `uninstall` | Manage the [system service](install/README.md). |
| `status --local` | Read local state through filesystem permissions, without the network. |
| `setup-credential` | Print the pending operator setup credential. |
| `join` | Enrol this machine with a join string from stdin or `--offer-file`. |
| `restore` | [Restore a lost control node](#restore-a-lost-control-node) from a backup. |
| `control-request` | Create a control learner request for this enrolled node. |
| `mesh-worker` | Run the WireGuard mesh worker (Linux). |
| `mesh-link` | Create or remove the WireGuard link for `mesh-worker --host-socket`, as root (Linux). |
| `host-network` | Check, set up, close or remove the network namespace, BPF file system and link for the mesh and project containers, as root (Linux). |
| `host-runtime` | Check, fetch, run, configure or release Canaveral's own container runtime on this host, as root (Linux). |
| `mesh-rotate-local` | Replace this node's mesh key. Stop the daemon first. |
| `host-executor` | Run the container supervisor (Linux). |
| `host-keeper` | End containers at their deadline when no executor does, or end them all, as root (Linux). |
| `host-executor-clear-namespace` | Remove a stale container namespace. Stop the executor first. |
| `host-executor-trust-control` | Accept this host's control nodes for an executor behind a socket. Stop the executor first. |
| `microvm-host` | Run [microVMs](#microvms) on this enrolled worker (Linux, as root). |
| `simulators` | Lend this Mac's iPhone and iPad [simulators](#simulators), or stop it (macOS). |
| `vm-placement` | Export this host's VM supervisor placement pins. |

`--output json` works with every command. `--version` prints the version,
`--state-format-version` the state formats and `--openapi` the API contract.
The last two read no state or configuration.

## Configuration

Settings come from one JSON file, environment variables and flags. A flag
wins over the environment, which wins over the file. Choose the file with
`serve --config PATH` or `CANAVERAL_CORE_CONFIG`. Unknown fields are refused.

Each field below has the flag `--field-with-dashes` and the variable
`CANAVERAL_CORE_FIELD`. For example `tls_cert` is `--tls-cert` and
`CANAVERAL_CORE_TLS_CERT`.

| Field | Meaning (default) |
| --- | --- |
| `bind` | API listen address (`127.0.0.1:8080`) |
| `origin` | Exact address browsers use |
| `tls_cert`, `tls_key` | PEM paths |
| `state_dir`, `runtime_dir` | See [state](#state-and-backups) |
| `control`, `host` | Node roles, `true` or `false` (both `true`) |
| `installation_name` | `Canaveral` |
| `node_name` | `Local node` |
| `api_advertise` | API address other control nodes use |
| `enrolment_bind`, `enrolment_advertise` | Join listener and the address members reach (off) |
| `replication_bind` | Creates a replica. Fixed at creation (off) |
| `backup_minutes` | Minutes between [backups](#state-and-backups), 1 to 1440 (15) |
| `backup_dir` | An existing folder that gets a copy of every backup (none) |
| `node_certificate_seconds` | 60 to 86400 (12 hours) |
| `node_renew_before_seconds` | 15 to 86400 (2 hours) |
| `mesh_advertise` | WireGuard address, or `auto` for the node's address on its path to control. Unset disables the mesh |
| `mesh_listen_port`, `mesh_interface` | `51820`, `cnvwg0` |
| `mesh_socket` | `mesh.sock` in the runtime directory |
| `acme_directory` | Let's Encrypt production (default) or staging URL |
| `acme_accept_terms` | Enables certificate orders (`false`) |
| `acme_wrapping_key_file` | 32-byte key you provide (`hostname-wrapping-key` in state) |
| `model_download_hosts` | Hosts AI model files may come from (`huggingface.co` and `.hf.co`). A leading dot stands for every name under it |
| `model_download_bytes_per_second` | 50000000 |
| `service_secrets_key_file` | Key that seals project secrets, created with the first one (`service-secrets-wrapping-key` in state) |
| `registry_imports` | Registry import catalogue path |
| `max_connections` | 512 |
| `max_connections_per_prefix` | 64 per IPv4 /24 or IPv6 /64, loopback exempt |
| `max_watch_streams` | 128 |
| `max_watches_per_principal` | 8 |
| `watch_ping_seconds`, `watch_missed_pongs` | 30, 2 |
| `snapshot_total_bytes`, `snapshot_frame_bytes` | Snapshot size limits |
| `ordinary_renewal` | Execution lease renewal. Automatically renews when every replicated control voter is ready, with an enrolment listener configured. |
| `protected_host_failover` | Chosen when a replicated installation is created |
| `renewal_freshness_seconds` | 5, below the 90-second lease |
| `loss_timing_profile` | JSON loss timing profile path |
| `loss_timing_lab` | Lab builds only |

Other variables:

| Variable | Meaning |
| --- | --- |
| `CANAVERAL_CORE_DIAGNOSTIC_LOG` | `service-names` adds DEBUG lines about service names |
| `CANAVERAL_HOST_EXECUTOR_QUEUE` | Queue directory of `host-executor`, when it runs under the daemon's account |
| `CANAVERAL_HOST_EXECUTOR_SOCKET` | Socket of `host-executor`, when it runs under an account of its own |

Logs are JSON lines on stderr.

## MicroVMs

A worker with `/dev/kvm` runs sandbox requests as microVMs while
`canaverald microvm-host` runs beside its daemon, as root. The process
downloads the engine this version pins and checks its digest. `--state-dir` is
the [state directory](#state-and-backups) of the daemon. It reads
`/etc/canaveral/microvm.json`, or the file from `--config`. Only root may be
able to change it:

```json
{
  "vcpus": 4,
  "memoryMib": 8192,
  "images": [
    {
      "project": { "organisationId": "…", "projectId": "…" },
      "name": "small",
      "directory": "/var/lib/canaveral-images/small"
    }
  ]
}
```

`vcpus` and `memoryMib` are the largest microVM the node starts. The node's
ephemeral budget bounds all of them together. An image directory is the output
of `tools/build/microvm-image/build.sh`. A request uses the image by its name
and asks for whole processors and whole mebibytes. Without internet access, set
`engineArchive` to a local copy of the engine's release archive.

Restart the process after you change the file or an image, and after the node
joins again. Running microVMs stay when the node is still the same.

A paused microVM keeps its disk on its node, and only that node can start it
again. Together, paused microVMs use at most a fifth of the node's disk. Build
your images again after an upgrade: with an older image, a pause stops the
programs as a power cut does.

A node without KVM logs `microvm_host_kvm_missing` and gets no requests.
The worker polls every control endpoint. The control leader hands out requests.
The worker must be able to reach the current leader to start a sandbox.

## Simulators

A Mac that joined as a worker can lend iPhone and iPad simulators. It needs
Xcode with an iOS version, and `idb` with `idb_companion`. Its daemon has to run
in the account that uses Xcode, not as the system service, and the Mac may not
be a control node.

An app in a simulator is an ordinary program of that account: it can reach the
Mac's files and network. So this is off until someone in that account runs:

```sh
canaverald simulators enable
```

The command first shows the risk and changes nothing. With `--accept-risk` it
lends every device the Mac has; `--only iPhone-17e@iOS-27-3` lends one, and
`canaverald simulators status` lists the names. `canaverald simulators disable`
stops it and removes what is borrowed, also while the daemon or the control
node is down. A Mac that lends does not start as a control node. An operator gives the node the role
`mobile-device`, an ephemeral budget and one organisation of its own.

A simulator starts only while the Mac has 6 GiB free for it and that is left in
the node's ephemeral budget; other requests wait. It is removed with its apps
and data when it is given back or its time is up. Simulators that Canaveral did
not make are left alone.

## State and backups

| Mode | Configuration file | State directory |
| --- | --- | --- |
| macOS foreground | `~/Library/Application Support/Canaveral Core/config.json` | `.../Canaveral Core/state` |
| macOS system | `/Library/Application Support/Canaveral Core/config.json` | `.../Canaveral Core/state` |
| Linux foreground | `$XDG_CONFIG_HOME/canaveral-core/config.json` | `$XDG_STATE_HOME/canaveral-core` |
| Linux system | `/etc/canaveral-core/config.json` | `/var/lib/canaveral-core` |

Unset XDG variables fall back to `~/.config` and `~/.local/state`. The runtime
directory is `runtime` beside the macOS state, `/run/canaveral-core` for the
Linux system service, and otherwise `$XDG_RUNTIME_DIR/canaveral-core`, or
`runtime` in the state directory.

The database is in `store/` under the state directory. `identity.json` marks
the installation. A marker without its matching database stops startup.

**A copy of the state directory is a secret.** It holds private keys, such as
`control-ca.json`, `node-enrolment.json` and `mesh-key.json`, and
credentials. To copy it yourself, stop the daemon, copy the whole directory and
encrypt the copy.

Project secrets are sealed with a key stored in `service-secrets-wrapping-key`
and, on some controls, a file with the same prefix and a `.offered`,
`.key-<id>`, or `.candidate-<request>` suffix. A raw state copy may contain
these keys, including the current key after replacement. To keep the keys
separate from a raw copy, exclude the canonical file and every file with that
prefix. Keep a separate encrypted copy of the key files you excluded. Restore
them with the daemon's account as owner and mode 0600.

Run `canaveral installation replace-secrets-key` to replace the key, and add
`--status` to check progress. If all copies of the previous key were lost,
re-enter the values listed in the replacement status. Re-enter any individual
value that the status says could not be opened. If an absent voter blocks the
replacement, remove it from the voter set. Remove multiple absent voters
together in one membership change.

If every copy of the new key is lost while values are being resealed, recover
that key to finish the replacement. Recover it from a control node or a
backup that includes it.

A daemon that you start yourself can keep project secrets keys outside the
state directory. Stop the daemon, move the canonical file and its companion
files together, set `service_secrets_key_file` to the canonical path, and
restart. The daemon needs write access to that directory to create, exchange
and replace these keys. Use persistent storage. The installed service does
not support this setting yet. Its configuration belongs to the installer,
which refuses to upgrade a changed one.

Encrypted cluster backups continue during replacement and include each key
needed by the snapshot that the daemon can read. A backup can be restored
when a key is missing. Backup and restore report how many secret values need
re-entry if the key cannot be recovered. If a restored replacement is in
progress and its current key is missing, recover that key to resume the
replacement. The backup retries at the next check, about 20 seconds later, if
the node's identity files change during capture.

A machine that runs a service with secrets keeps their values in memory only.
The host executor locks its memory, the installed service may not swap, and
neither writes core dumps. A daemon that you start yourself can still swap.
**Do not let these machines hibernate**: that writes the memory to disk.

A control node with `replication_bind` backs up its cluster's state while it
runs: every `backup_minutes`, at each start, and when a control node's
certificate or keys change. Each backup is one file in `backups/` under the
state directory, encrypted for the installation's recovery key. Every other
machine of the cluster fetches a copy into `backups/` under its own state
directory within a minute. It cannot read it.

**In a cluster of one machine, set `backup_dir` to a folder on another disk or
machine**, or a lost disk takes the backups with it. The Linux service may
write only to its own directories, so add `ReadWritePaths=FOLDER` with
`systemctl edit canaveral-core`.

Each place keeps the newest four backups and the last of each day for a week.
`status --local` on the control node shows when the last backup was made
(`lastBackupAt`), when the newest one that another machine also has was made
(`lastCopyAt`), and any problem.

Backups cover a cluster with one control node. They hold services, settings,
accounts, certificates and secrets, with the keys that open them, not the data
in volumes.

### Restore a lost control node

You need the recovery key and a backup, for example the newest file in
`backups/` on another machine of the cluster. The new machine takes over the lost
one's identity and addresses, so give it the same IP addresses and settings,
and **do not start the old machine again**. If it does come back, it stops and
stays stopped as soon as it reaches the new one or another machine shows it that
it was replaced. Until then it runs its own services again, next to the new ones.

**To try a restore, use a machine that cannot reach the cluster.** Once started,
it replaces the original for good, also one that still works.

1. [Install](install/README.md) the same release or a later one, with the
   lost node's configuration, and stop the service. With `--managed-mesh`, also
   stop `canaveral-network`, which takes `canaveral-mesh` with it. Do not set
   the node up.
2. As the service account, run `canaverald restore FILE --system`. It prints a
   request.
3. Where the recovery key is, run
   `canaveral backup unlock --key-file KEY REQUEST`. This works offline. Paste
   the code it prints into the restore.
4. Start what you stopped. Your services start after about two minutes, when
   everything the lost node allowed to run has stopped.

If the lost node's configuration set `acme_wrapping_key_file` or
`service_secrets_key_file`, move the files that the restore names in
`wrappingKeyFiles` there before step 4.

Other machines reconnect by themselves. Upgrade one that runs an older release:
until then, a service with a volume can stay down there. **Everything changed
after the backup is lost.** A machine that joined after it must join again, and one removed
after it is back in the list. Volumes on the lost machine itself are gone.

#### If a volume moved after the backup

A backup knows where each volume was when it was made. If the move of a volume
to another machine **finished** after that, also one that had already started,
the volume is back on its old machine. Its old copy is kept there for seven days
after the move, or as long as the move was told to keep it. Until then its
service starts with that copy, **without what was written since the move**, and
nothing reports it. Once the old copy is gone, the service does not start. The
restore cannot tell which volumes these are: check every volume whose move
finished after the time that it prints.

- **Use a backup made after the move finished if there is one.** Then nothing of
  this happens.
- Otherwise stop the volume's service as soon as the restored node answers. If a
  service has used the volume since the move, the newer data is still on the
  machine it had moved to, also after the seven days: Canaveral no longer uses
  that copy and does not remove it.
- If nothing has used the volume since the move, and the backup was made while it
  was moving, then the new copy can be removed after the restore. That matters
  only when the old copy is gone already. In that case copy the file below
  before you start the restored node.
- The copy is a file `volume-…` in `/var/lib/canaveral-containers/data/volumes`
  on that machine, a disk image with an ext4 file system. Its name does not have
  the ID of the volume, so compare the size and the time of the last change. Run
  `sync`, leave the file where it is, copy it to another folder and take your
  files out of that copy. Canaveral cannot turn it into a volume again.

## Upgrade

Upgrade an installed service with the newer release's
[installer](install/README.md#upgrade). Upgrades are one way: the installer
refuses a downgrade, and an older release cannot open newer state.

Do not:

- edit, move or delete files in the state directory, or put credentials, TLS
  files or runtime files in `store/`;
- delete `store/` or `identity.json` to get past a startup error;
- run two daemons on one state directory;
- change `replication_bind` after the replica is created;
- upgrade a replicated cluster node by node across a replication protocol
  change (database schema 63 to 64 is one). Old and new voters cannot
  replicate. Plan for loss of quorum.

## Joining more machines (preview)

Start the control daemon with `--enrolment-bind`, create a join string with
`canaveral join-token create`, then on the new machine run `canaverald join`
and `canaverald serve` with the same state directory. The join string is a
secret. Keep clocks within 60 seconds of each other.

A voter set of one or two cannot lose a voter. The mesh needs Linux 6.6 or
later and a separate network namespace, which you provision yourself (see
[`provision-linux.sh`](../../../tools/lab/mesh/provision-linux.sh)). The host
firewall and IP forwarding stay your responsibility.

## Develop

```sh
cargo test -p canaverald -p canaveral-cli --locked
```
