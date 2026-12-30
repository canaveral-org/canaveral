# Install the Canaveral service

`canaverald install` sets up the daemon as a launchd job on Apple silicon
macOS or a systemd unit on Linux (x86-64 or arm64). It creates an
unprivileged service account and listens on `127.0.0.1:8080`. See the
[daemon](../README.md) for configuration.

## The install script

[`install.sh`](../../../../tools/release/install.sh) is published with every
release and covered by `SHA256SUMS`. The published 0.10.0-rc.1 script below
installs only the daemon. Its CLI remains in the archive.

```sh
version=0.10.0-rc.1
curl -fsSLo install.sh "https://github.com/canaveral-org/canaveral/releases/download/v$version/install.sh" &&
  sh install.sh --version "$version"
```

Without `--version` it takes the latest release. It checks the signature with
cosign, which you must install first, then the archive checksum, and runs
`canaverald install` with `sudo`. `--checksum-only` skips the signature. The
checksums then show the download is intact, not who made it.

The script in the current source tree also installs the CLI, as
`canaveral` and `cvl` under `/usr/local/bin`. Use `--prefix DIR` or
`CANAVERAL_PREFIX` for another place. It never replaces a file it did not
install. `sh install.sh --uninstall-cli` removes only the CLI.
`CANAVERAL_RELEASES_URL` names a mirror. `CANAVERAL_SUDO` names the command
that gains root (empty for none).

## Install from an archive

Run the verified executable from a directory outside the installation.

```sh
sudo ./canaverald install
```

It prints the path of the setup credential file when one is pending. Running
the same command again verifies or repairs the service. If it is interrupted,
run it again.

| | Linux | macOS |
| --- | --- | --- |
| Service | `canaveral-core.service` | `system/com.canaveral.core` |
| Account | `canaveral-core` | `_canaveral_core` |
| Binary | `/usr/lib/canaveral-core/canaverald` | `/Library/Application Support/Canaveral Core/canaverald` |
| State | `/var/lib/canaveral-core` | `/Library/Application Support/Canaveral Core/state` |
| Configuration | `/etc/canaveral-core/config.json` | `/Library/Application Support/Canaveral Core/config.json` |
| Logs | systemd journal | `/Library/Application Support/Canaveral Core/logs` |

## First setup

The CLI requires the caller to own the credential file, even under `sudo`, so
run setup as the service account. That account cannot reach your private
directories, so give it a copy of the verified CLI and a directory of its own
for the installation recovery key. Run this next to the extracted `canaveral`,
on Linux:

```sh
account=canaveral-core
state=/var/lib/canaveral-core
scratch=$(mktemp -d /tmp/canaveral-setup.XXXXXXXX)
install -m 755 ./canaveral "$scratch/canaveral"
chmod 711 "$scratch"
sudo install -d -m 700 -o "$account" "$scratch/keys"
sudo -u "$account" -- "$scratch/canaveral" --session-file "$scratch/unused" \
  setup --credential-file "$state/operator-setup.token" \
  --display-name "Operator" --recovery-key-file "$scratch/keys/recovery-key.txt"
```

On macOS use `account=_canaveral_core` and
`state="/Library/Application Support/Canaveral Core/state"`. The 0.10.0-rc.1
CLI has no `--recovery-key-file`: leave it out.

**Move `recovery-key.txt` offline, keep it secret and check the copy**, then
remove the scratch directory with `sudo rm -r`. Sign in with
`canaveral login <account-id>`.

## Upgrade

Before you upgrade from v0.10.0-rc.1, run the new CLI’s
`canaveral upgrade-preview` against the running daemon.

Run the newer release's executable.

```sh
sudo ./canaverald-next install
```

The installer compares the state formats of both releases. If the new release
does not start, it restores the previous binary and service definition.

A release that changes a state format needs
`--allow-state-format-change`. The installer then copies the stopped state
first, which needs free space equal to the state's size.

### Renewal on replicated control

Upgrade one control voter at a time. Wait for it to rejoin and catch up
before restarting the next one. With `ordinary_renewal` unset, renewal first
starts when every voter has enabled it and applied the current voter set.
After activation an enabled majority can continue renewing, including
after a leadership change. Ordinary control writes can continue during a
mixed-version upgrade. Upgrade all control nodes before starting containers.
Before changing the voter set, make sure all control nodes are updated and
reachable so the leader can check their renewal modes.

Setting `ordinary_renewal` to `false` opts that machine out after restart.
Set it on every control machine to disable renewal across the cluster.
An opted-out leader issues no grants. It passes leadership to a caught-up,
enabled voter when an enabled majority is available. If an opted-out
leader stays in charge, running work ends when its current leases expire.
Placement and cluster status identify that leader. An outstanding promise
keeps its original duration, and a committed sealed change can finish.
With `ordinary_renewal: true`, membership changes require seals, and
protected host failover can use protected-host promises.

## Roll back

If an upgrade of a **running service** fails, it rolls back by itself. With a
format change it also restores the state copy. **Writes the new release
accepted after the copy are lost.** A successful upgrade deletes the copy, and
the installer refuses a downgrade. Back up the state before an upgrade if you
may need to go back.

**There is no automatic copy or rollback when you install over state that an
uninstall kept.** A newer release can then change that state for good. Make
your own backup of the state directory first.

Replicated clusters: `--allow-state-format-change` permits a local change
only. It cannot keep a mixed group available or coordinate rollback across
nodes. A rolling upgrade across a replication protocol change, such as
database schema 63 to 64, is unsupported. Plan for loss of quorum.

One control node with host-only workers: only the control node holds the
cluster's database, and workers do not use the replication protocol, so there
is no quorum to lose. The installer compares releases without looking at the
node's role: give `--allow-state-format-change` on the workers too.

## Uninstall

To remove the service and keep its state and account:

```sh
sudo ./canaverald uninstall
```

**A purge permanently deletes the database and the configuration.** It asks you
to type the installation name, which needs a healthy daemon:

```sh
sudo ./canaverald uninstall --purge
```

If the daemon no longer runs, `--purge-all-state-without-confirmation` in
place of `--purge` deletes everything **without asking**.

While an unfinished format upgrade still needs its state copy, plain
`uninstall` refuses. Fix the reported error and run `install` again. If that
cannot work, only a purge removes the service, and it deletes the state and
the copy.

## Joining an existing cluster (preview)

The mode and network settings are fixed for a state directory. Remove a member
through the cluster before you delete its state. To add a host, on Linux:

```sh
sudo ./canaverald install --mode host-join --stage
sudo -u canaveral-core /usr/lib/canaveral-core/canaverald join --system < private-offer
sudo ./canaverald install
```

A control node needs more steps, because the cluster must admit it first:

1. Run `install --mode control-join --stage --network-config JSON`. The JSON
   sets `replication_bind` and `enrolment_bind`, two addresses that the other
   machines reach.
2. Enrol it with `join --system` as above, using an offer with control
   disabled, then grant it the control role through the existing cluster.
3. As the service account, run the staged executable with
   `control-request --system --replication-address ADDRESS:PORT
   --enrolment-address ADDRESS:PORT`, with the addresses of `replication_bind`
   and `enrolment_bind`. It prints an `AddLearner` change. While container
   services or VMs run, a node without the second address cannot be
   promoted.
4. On the existing cluster, commit that change in two calls of
   `canaveral --operation-id ID node membership REQUEST.json`. Choose one new
   UUID as `ID` and use it for both. `REVISION` is the `term`, `index` and
   `leader` of the current membership, from
   `canaveral node control-set --output json`. The first file holds
   `{"action":"prepare","expectedRevision":REVISION,"change":CHANGE}`, the
   second `{"action":"apply","expectedRevision":REVISION}`.
5. Run `sudo ./canaverald install` again. It checks the admission before it
   starts the service. Wait until the node has caught up before you promote it.
6. If the cluster orders certificates, give the new node the same settings for
   them, such as `acme_accept_terms`, and a copy of the first control node's
   `hostname-wrapping-key` in its state directory, with the daemon's account as
   its owner and mode 0600. Then restart the service. Certificates are not
   renewed while a control node without both leads.
7. Do not copy `service-secrets-wrapping-key`. If the cluster has secrets, the
   new node gets that key from the other control nodes, and it can only vote
   once it has it.

### The mesh network (Linux)

Add `--managed-mesh` next to `--mode` and the installer also sets up the
encrypted network between your machines. It needs a joining mode, or
`enrolment_bind` in the network settings of the first node.

```sh
sudo ./canaverald install --mode host-join --managed-mesh --stage
```

The machine needs Linux 6.6 or later with WireGuard, and UDP port 51820 open to
the other machines. The installer names what is missing and changes nothing
then. It adds two services that start with the machine:

- `canaveral-network.service` creates the network, as root.
- `canaveral-mesh.service` runs it, as the service account.

An upgrade keeps the network in place, and `uninstall` removes both.

### Containers (Linux)

Add `--runtime containers` as well, and the machine runs containers for
projects. It turns `--managed-mesh` on by itself and needs `--mode host-join`.

```sh
sudo ./canaverald install --mode host-join --runtime containers --stage
```

Control voters with replication and an enrolment listener enable ordinary renewal by default. Container hosts use the control leader to authorize each start.

Canaveral downloads the versions of containerd and runc that belong to its
release, checks them and keeps them in `/var/lib/canaveral-containers`. A new
release brings newer versions along. Docker or another runtime on the same
machine is neither used nor changed. The machine needs the memory controller of
cgroup v2, 8 GB of free disk space and a few common programs. The installer
names the packages that are missing and changes nothing then.

Three more services start with the machine, all as root:

- `canaveral-keeper.service` ends a container that no executor has renewed in
  time. If it stops, it ends every container. An upgrade leaves it running, so a
  new version of it starts with the machine's next restart. To start it earlier,
  drain the node and restart this service, which also restarts the executor.
  Drain it before you restart the machine too: the containers get no time to end
  by themselves then.
- `canaveral-containerd.service` runs the containers.
- `canaveral-executor.service` starts and stops them for the daemon. After an
  upgrade it takes over the containers that still run. It ends one that uses a
  volume or a secret, or that it can't fully account for, and the service gets a
  new copy.

The machine takes work once an administrator dedicates it to an organisation. It
then stays with that organisation. To give it to another one, remove it with its
data and install it again.
`uninstall` ends the containers and keeps their images and volumes. With
`--purge-all-state-without-confirmation` it deletes those too.

#### Take over a node you set up by hand

A Linux node that runs from your own services can become a managed one and
keep its identity and volumes. Use the version it runs today, and
upgrade afterwards. For a node with containers:

1. Stop every service with a container on this node, with
   `canaveral permanent … service stop`, and wait until it shows `stopped`.
   Its volumes and settings stay.
2. Stop and disable your own system services, then restart the machine.
3. Install, and name the directories your system services used:

   ```sh
   sudo ./canaverald install --mode host-join --runtime containers --adopt '{
     "state": "/srv/node/state",
     "executor": "/srv/node/executor.json",
     "queue": "/srv/node/queue",
     "imageDisk": "/srv/node/images.ext4"
   }'
   ```

`state` is what you pass as `--state-dir`, `executor` as `--config` and `queue`
as `--queue`. `imageDisk` is the file behind your directory for images. A node
without containers needs only `state`, and `--managed-mesh` in place of
`--runtime`. The node keeps its address range and the limits in `executor`.

A control node needs `--mode bootstrap`, or `control-join` if it joined an
existing cluster, and `--managed-mesh`. Put the settings it runs with today in
`--network-config`. The installer refuses a setting it doesn't know, before it
changes anything. Two kinds of files need attention:

- **Paths:** `state` becomes `/var/lib/canaveral-core`. If a certificate, key
  or list of registry images is in the old directory, give its new path. Copy
  a list from elsewhere into the old directory first, and set
  `registry_imports` to its new path.
- **Access:** the service runs as the account `canaveral-core`, which must be
  able to read the certificate and key. It can't read files in `/home`,
  `/root`, `/tmp` or `/var/tmp`. The list of registry images must belong to
  that account with mode 0600, also after you edit it. The service reads the
  list only when it starts, so restart it after a change.

The installer moves the data and makes no copy, so everything must be on the
file system that holds `/var/lib`. It refuses while something still uses the
data. It also refuses while the node has containers, and then prints the
command for each one. Afterwards, start the services again with
`canaveral permanent … service start`.

To go back, stop the services in the same way, run
`sudo ./canaverald uninstall --give-back` with the same version, and enable
your system services again.
If the earlier setup had no volumes, delete the volumes you made since then first.

## Verify a download

Use the tag of the release you downloaded. For the first release candidate,
follow these steps in the directory containing the files.

1. Check the signature in `SHA256SUMS.sigstore.json` over `SHA256SUMS`
   against the identity of the release workflow at the release tag. The
   install script runs the same command.

   ```sh
   cosign verify-blob --bundle SHA256SUMS.sigstore.json \
     --certificate-identity https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/tags/v0.10.0-rc.1 \
     --certificate-oidc-issuer https://token.actions.githubusercontent.com \
     SHA256SUMS
   ```

2. Check the archive against the signed checksums. Set `archive` to the exact
   name of the file you downloaded. It must print that name and `OK`.

   ```sh
   archive=canaveral-0.10.0-rc.1-linux-x86_64.tar.gz
   awk -v file="$archive" '$2 == file' SHA256SUMS | sha256sum --check        # Linux
   awk -v file="$archive" '$2 == file' SHA256SUMS | shasum -a 256 --check    # macOS
   ```

The checksums alone detect a damaged download. They do not show who made the
release.
