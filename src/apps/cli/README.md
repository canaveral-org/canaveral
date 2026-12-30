# Canaveral CLI

`canaveral` manages an installation through the
[API](../../core/api/openapi.yaml). The current
[install script](../daemon/install/README.md#the-install-script) links it as
`canaveral` and `cvl`. The 0.10.0-rc.1 script installs only the daemon, so run
`canaveral` from that release's archive.

The CLI and its MCP server support Linux and macOS. Windows is not supported.

```sh
cargo build -p canaveral-cli --locked
```

## First setup

[Start the daemon](../daemon/README.md#run-locally). Replace `CREDENTIAL_FILE`
with the path it printed, and `ACCOUNT_ID` with the ID that `setup` prints:

```sh
canaveral setup --credential-file "CREDENTIAL_FILE" --display-name "Operator"
canaveral login "ACCOUNT_ID"
canaveral status
```

Operator setup writes a recovery key file named
`canaveral-recovery-key-<installation>-<revision>.txt` in the current
directory. **Move it offline and keep it secret.** Choose the path with
`--recovery-key-file`.

The next time, `canaveral login` alone signs in to the same account again. Give
it the same `--api` or `--profile` if you used one.

Passwords are prompted without echo. For automation use `--password-file` with
a user-only file. Commands that create setup credentials or project keys show
them once. Keep them private. `setup --accept` joins another organisation with
the account you are signed in to.

## Connection

| Option | Variable | Meaning |
| --- | --- | --- |
| `--api` | `CANAVERAL_CORE_API` | Origin without `/api/v1` |
| `--ca-cert` | `CANAVERAL_CORE_CA_CERT` | PEM CA to trust for HTTPS |
| `--profile` | `CANAVERAL_CORE_PROFILE` | Named sign-in (`default`) |
| `--session-file` | `CANAVERAL_CORE_SESSION_FILE` | A single session file |

To use a cluster for the first time, ask its admin for a link. They make it with
`canaveral cluster link`. It holds the cluster's address and certificate, works
for seven days and is not a sign-in:

```sh
canaveral cluster connect "canaveral://connect?..." --name "Home lab"
canaveral --profile home-lab login "ACCOUNT_ID"
```

The address is HTTPS, or HTTP on loopback only. Without a CA for HTTPS the
public authorities of your system are trusted. Without `--api` the CLI uses
the origin and CA of the profile you name with `--profile`, or else
`http://127.0.0.1:8080`. The default profile supplies only its sign-in. `--profile` and
`--session-file` cannot be combined. Sign-ins are stored in user-only files
and shared with the [Console](../console/README.md). A session works only with
the origin that issued it. To reach a loopback daemon on another machine, use
an SSH port forward.

## Organisation and project

```sh
canaveral use acme shop
canaveral service create --image nginx:1.29 --port 80 --wait
canaveral service list
```

`use` remembers an organisation and a project for your profile, so later
commands can leave out `--organisation` and `--project`. Both take a name or an
ID, and always win over what is remembered. `use` alone prints the choice and
`use --clear` forgets it. With `--session-file` nothing is remembered.

## Shell completion

Tab completes commands, options and the names of your organisations, projects,
services, VMs and routes. Add the line for your shell to its settings file:

| Shell | File | Line |
| --- | --- | --- |
| bash | `~/.bashrc` | `eval "$(canaveral completion bash)"` |
| zsh | `~/.zshrc`, after `compinit` | `eval "$(canaveral completion zsh)"` |
| fish | `~/.config/fish/config.fish` | `canaveral completion fish \| source` |

A name that a shell could read as more than one plain word is suggested by its
ID. Without an answer from the cluster within 1.5 seconds there are no names.

## Commands

| Command | For |
| --- | --- |
| `setup`, `login`, `logout`, `whoami`, `account` | Your account |
| `cluster connect`, `cluster link` | Connect to a cluster with a link |
| `status`, `installation`, `openapi` | The installation |
| `recovery-key` | Offline recovery key |
| `backup unlock` | Unlock a backup of the cluster state, offline |
| `upgrade-preview` | Preview project role changes before an upgrade |
| `org`, `member`, `project`, `key` | Organisations, projects and keys |
| `completion` | Tab completion for bash, zsh and fish |
| `use` | The organisation and project of later commands |
| `node`, `node-defaults`, `join-token` | Nodes (preview) |
| `settings` | Settings of the cluster, a project or a machine |
| `os` | Install Canaveral OS on a machine (preview) |
| `usage` | What machines and services really use |
| `environment`, `queue`, `placement` | Ephemeral environments |
| `simulator` | Borrow an iPhone or iPad simulator, and give it back |
| `permanent`, `service`, `ingress` | VMs, services and routes (preview) |
| `connect` | Reach a private service, or an app that is shown to you, from this computer (preview), as in `canaveral connect web` |
| `stack` | A whole app from one file (preview) |
| `vm` | A terminal in a VM, and its files (preview) |
| `database`, `volume` | Storage (preview) |
| `model` | AI models, and `model serve` to give a project one (preview) |
| `secret` | Passwords and keys (preview) |
| `mcp` | [MCP server](src/mcp/README.md) |

Run `canaveral <command> --help` for arguments. A terminal shows tables. In a
pipe or a file the same command writes JSON, and `--json` writes it on one line
everywhere. Only `connect` writes sentences in a pipe too, until it gets
`--json`. `--output table` keeps the tables in a pipe. Set `NO_COLOR` to turn
colors off. Changes to an existing resource take its `--version` or
`--generation` from the latest `show`. Page lists with `--limit` and
`--cursor`. `permanent` and `service` take the name of an existing VM, service
or route in place of its ID.

Run one command in a microVM of its own on a worker that
[runs microVMs](../daemon/README.md#microvms):

```sh
canaveral environment --organisation ID --project ID run --image small -- uname -a
```

The output and the exit code are those of the command. The microVM has no
network and gets no input. It is removed when the command ends, on Ctrl-C and
when `--seconds` are over.

A microVM that you requested with `environment request` can pause. It then keeps
its files for 14 days and holds no processor or memory. Its programs stop:

```sh
canaveral environment --organisation ID --project ID pause REQUEST
canaveral environment --organisation ID --project ID resume REQUEST
```

Only its own node can start it again, when that node has room. If that fails, it
stays paused and `show` names the problem. The lease's `startupMillis` says how
many milliseconds the last start took, from when its machine saw the request
until the agent answered.

With `"pauseAtEnd": true` in the request, it pauses by itself when its time runs
out, instead of being wiped. The list shows when paused files are wiped.

Some things are previews. Installed hosts do not provision database engines
yet, so a database is saved intent only. Virtual machines run only on hosts
configured for them. A project cannot be deleted
while it holds a database, and databases cannot be deleted yet.

## Preview an upgrade

Run the new CLI against the running v0.10.0-rc.1 daemon before replacing it.

```sh
canaveral upgrade-preview
```

This read-only comparison covers the projects you can see. Use
`--organisation ID` to check just one organisation. The report names what it
could not check: an organisation you are not a member of, a project you may
not read, and how many projects are hidden from you. Ask an admin of each to
run the preview. An incomplete report goes to standard error.

The comparison only holds from v0.10.0-rc.1. On a later build, members and
viewers may already have lost the rights it lists.

## Deploy an app from one file

A stack file describes a whole app. This one has a web page, a worker that uses
a password and a volume for saved data. It is a preview.

```yaml
stack: notes
services:
  web:
    architecture: aarch64
    containers:
      web:
        image: ghcr.io/example/notes-web:1.4@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
        memory: 256MiB
        environment: { LOG_LEVEL: info }
        ports: { http: 8080 }
        volumes: { notes: /data }
  worker:
    architecture: aarch64
    containers:
      worker:
        image: ghcr.io/example/notes-worker:1.4@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
        memory: 128MiB
        secrets: [mail-password]
volumes:
  notes: { size: 10GiB }
routes:
  site: { tcp: 8443, to: web/http, audience: public }
```

```sh
canaveral stack --organisation ID --project ID plan app.yaml
canaveral stack --organisation ID --project ID apply app.yaml
```

`plan` shows what would change. `apply` creates and changes what is in the file,
and removes services and routes that left it. Apply the same file again after an
error: it continues where it stopped. A volume can grow, and never becomes
smaller. One that left the file stays, with its data, until you add
`--delete-volume NAME`. A volume is found by its name: with another name in the
file, the service gets a new and empty one. `apply` asks first when a service loses a
volume that it has now. A new route is reachable once you publish it, and
`apply` prints the command for that.

A container that has `ports: { http: 8080, admin: 9090 }` and `clients: [admin]`
opens the port `admin` to `canaveral connect`. A project admin can then reach it
from their own computer, and so can a key with `client:connect`. A member can
once `canaveral app show` shows the service to members. Every other port stays
closed to all of them.

`stack export NAME` writes the file for an app that already runs. Apply it with
`--adopt KIND/NAME` for everything that no stack manages yet.

A file has the names of secrets and never their values. Store each value first,
with `canaveral secret create NAME`. The container reads it from
`/run/secrets/NAME`. After `canaveral secret replace`, run
`canaveral service restart SERVICE` to give the service the new value. A project
admin can do all this.

## Exit codes and retries

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 2 | Invalid input, configuration or local file error |
| 3 | Authentication or access denied |
| 4 | Not found, or cursor expired |
| 5 | Conflict or failed version check |
| 6 | Rate limited |
| 7 | Network or server failure |
| 8 | Outcome unknown: the change may have been applied |
| 9 | Upgrade preview incomplete |
| 10 | `--wait` ended before the change was finished, or could not see it. The change itself stays |

`vm ssh` and `vm copy` exit as `ssh` and `scp` do: with the code of the command
in the VM, or 255 when they can't reach it.

`environment run` exits with the code of its command, or 124 when the command
ran out of time. A signal such as Ctrl-C ends it with 128 plus the number of the
signal, after it removed the microVM. Once the request has ended, another signal
ends the wait for the removal.

On exit 8, repeat the same command with `--operation-id <id>` from the message
within 24 hours. It is applied at most once. If you gave a name, or left the
organisation or project to `canaveral use`, give the ID from the message: a
repeat without IDs is refused, because it can lead elsewhere by then. Add
`--version` when the message names one. Setup, login and logout cannot be
repeated this way. Read the current state instead, for example with `whoami`.
`stack apply` takes no operation ID. Run the same command again to continue.
It asks before it removes or stops something, or takes a volume from a service.
Without a terminal, look at `stack plan` first and add `--yes`.

### Stack releases

`canaveral stack apply app.yaml` records a release when a service changes. Its
images are pinned by digest. Services update in file order. If a replacement
fails to become healthy, the release stops at that service and restores its
earlier settings. Repeat an interrupted apply with the same file and options
to continue it.

- `canaveral stack releases NAME` shows the retained release numbers, authors,
  dates, changed services, and results.
- `canaveral stack rollback NAME` restores the previous fully installed
  release. Use `--to N` to choose another retained release. The rollback is
  recorded as a release of its own.

Rollback brings back services that were removed. It leaves newer services
running unless you add `--remove`. Rollback restores container settings.
Saved volume and database data stays as it is.
