<h1>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.svg">
  <img src="docs/assets/hero-light.svg" alt="Canaveral OS: a small Debian that runs Canaveral and updates itself" width="100%">
</picture>
</h1>

The Debian-based operating system images for [Canaveral](../../README.md). A machine keeps two releases, A and B. It installs an update beside the running one and returns to the previous one by itself when the new one does not start or fails its health check.

[Tracks](#tracks) · [Lab](#lab) · [Checks](#checks) · [Canaveral](../../README.md)

## Lab

The mkosi image definition lives in this folder, and every command here runs from it. The Apple silicon lab uses Lima. It builds the daemon and CLI from the checkout around this folder. Set `CANAVERAL_CORE_SRC` before `./dev lab` to use another one. Run `./dev vm` to exercise the A/B update and rollback in the lab.

## Releases and updates

A machine only starts and installs signed releases. The lab signs with its own keys, which it makes in its work folder. Set `CANAVERAL_OS_KEYS` to use another folder. `tools/signing/make-keys.sh make FOLDER` makes a set of keys, and `make-keys.sh replace boot|dev|stable FOLDER` replaces one. `tools/signing/sign-list.sh` signs the list of releases of a track. They need `gpg`, OpenSSL 3 or newer and Node.js. Never commit a key.

A machine looks for updates itself, once it follows a track. Its choices are in `/var/lib/canaveral-os/update.conf`, one per line:

| Line | Meaning |
| -- | -- |
| `track=dev`, `nightly` or `stable` | which releases it gets. Without this line it installs nothing |
| `install=at-once`, `night` or `approval` | when it installs them. Normally dev does so at once, nightly at night and stable after approval |
| `night=02-05` | the hours for `night`, in UTC |
| `restart=no` | install, but leave the restart to someone else |
| `older=yes` | once, go to the newest release of the track even when it is older |

`systemctl start canaveral-os-update-now.service` approves the release that waits, and `canaveral-os-go-back.service` returns to the previous one, which gets three tries like a new one. `/run/canaveral-os/update.json` says what the machine is doing. A release that does not start, hangs or fails its health check is undone by itself and then skipped.

## Images and install media

`lab/build.sh VERSION --product` builds the image for a real node, which gives nobody a way to log in. Without `--product` the image has a root shell on its serial console, for the trials. `lab/medium.sh VERSION` then makes the install medium of that release. A machine that starts from it changes no disk by itself. It waits until its operator approves one with `canaveral os install`, which also writes the medium with `canaveral os medium`. When the machine has no usable network, its screen asks for the connection.

`lab/memory.sh VERSION [PACK]...` makes the forms of a release that run from memory. One boot file then brings the whole system: over the network, from a USB stick or from a disk. Over the network and from the stick, the machine uses no disk and forgets everything when it restarts. From a disk it keeps its data there. It does not start when nothing says which of the two it is. An update brings its own driver packs, so a release without one that the machine uses falls back.

## Optional runtimes

A runtime is an extra part of the system that a machine only gets when somebody chooses it. This is for machines with the system on a disk. An operator sees and chooses them in the Console, in the technical part of a machine, or with the command line:

```sh
canaveral node runtimes NODE
canaveral node choose-runtimes NODE --runtime ID...
```

A choice replaces the one before, and `--none` takes all of them away. The machine refuses a runtime that it lacks something for and says what. It also keeps one that something still uses, so drain the machine before you take a runtime away, and undrain it after the restart. A machine without a role takes no work, so it needs no drain, but give it a role only after that restart. A machine that accepted this takes no new work for that runtime, also before it restarts. What runs containers or virtual machines only goes through the cluster, not with `--direct`.

The choice is in `/var/lib/canaveral-os/runtimes.conf`, one id on each line. To change it on the machine itself, write it in one step, so that a power cut leaves the old choice or the new one:

```sh
cd /var/lib/canaveral-os
printf '%s\n' ID... > runtimes.new && sync runtimes.new && mv runtimes.new runtimes.conf && sync .
systemctl start canaveral-os-runtimes.service
```

This skips the checks above. To choose none, write one empty line. The service fetches them and restarts the machine, unless `update.conf` says `restart=no`. Without ids it only shows what the release offers. The updater does that too when it looks for a release. `/run/canaveral-os/runtimes.json` says what is available, chosen, active or failed, and why.

A release has one runtime now: `containers`, with containerd and runc. It needs 1 GB of memory and 7.5 GB of free disk. The machine also has to be in a cluster before it runs containers. Their images, volumes and records are in `/var/lib/canaveral-containers`, and they stay when the runtime goes. `tools/build/runtime-containers.mjs` makes it from the files that Canaveral pins. The services that use a runtime belong to the system. They only start on a machine that has one and has joined a cluster, whichever came first.

A release has two files for each runtime and kind of machine: `runtime-ID-ARCH.raw` and its description `runtime-ID-ARCH.json`. The image is a system extension in EROFS for exactly that release. It has files only in `/usr/lib/canaveral-runtimes/ID`, and units with the name `canaveral-runtime-ID`. At each start the machine starts `canaveral-runtime-ID.service` and then runs `check` from that folder, if they are there. The service has to stay up, unless it is a oneshot unit. The system names no runtime, so a new one does not change it. `lab/runtime.sh` makes an example.

An update brings the chosen runtimes of its release, or does not happen. When a runtime that worked before does not work on a new release, the machine goes back to the release before. When it fails later, on a release that already worked, it gets no new work, and the machine checks it again every half minute until it works. A runtime that never worked on this machine is only set aside, and the others stay. It stays off until somebody runs the command again.

## Tracks

Every build is made and signed once, from merged code. The same files then go from track to track, and only the signed list differs.

| Track | Gets a build | Workflow |
| -- | -- | -- |
| dev | after a merge that can reach a machine, once it installs, updates and falls back in a VM | `os-dev-build.yaml` |
| nightly | every night, the newest dev build, once it updates from the last nightly one and the long trials passed on both kinds of machine. Otherwise the last one stays, the run is red and the page of the track says why | `os-nightly-build.yaml` |
| stable | when the owner starts it for a nightly build and approves that run | `os-stable-build.yaml` |

The files are in the standing releases `dev-1`, `nightly-1` and `stable-1` on GitHub. The number goes up when the key of the list is replaced. Each release page shows the version, the commit and the Debian packages of its builds. Each build has a `build.json` with the same facts and the checksum of every file.

- **A version means the same files for ever.** It is the date, the number and the attempt of the run, such as `20261228.412.1`. Nothing is published under a version that has other files on any track. After a failed build, start a new run or run all its jobs again.
- **Each track keeps its ten newest builds.** The oldest one goes when an eleventh arrives, after the new list is there. So the previous good build stays available.
- **The signed list protects machines, not GitHub.** Whoever may push a branch here can also change the files of a release. Machines then refuse them, because the list no longer fits.
- **A list counts for 30 days**, and for 400 days on stable. The nightly job renews those of dev and nightly.

### Before the first build

The three workflows do nothing until the repository variable `CANAVERAL_OS_PUBLISHING` is `enabled`, and they refuse to run while the environments are open to more than `main`. Only the owner does this:

1. Make the environments `os-dev` and `os-stable`. Limit both to the branch `main` by name, and make yourself the only required reviewer of `os-stable`. Leave "Prevent self-review" off, or you cannot approve a run that you started. Turn off there that administrators can bypass the rules. As a reviewer of `os-dev` you also approve the first builds there. Remove that when dev may go on by itself.
2. Open a pull request from a fork with a job that asks for `os-dev`, and see that GitHub refuses it. There is no key to lose yet. `tools/release/workflows.test.mjs` checks the workflows for the same in every pull request.
3. Turn off immutable releases in the settings of the repository. A track is one standing release whose files change with every build. **This counts for every release here:** later ones of the daemon and the Console lose the lock on their files and the attestation that GitHub adds to a locked release. Their own signatures and the protection of `v*` tags stay, and so does the lock on what was published before.
4. Make the keys, outside this checkout. `tools/signing/make-keys.sh make FOLDER` makes the first set; keep its `offline/` off every computer. When `signing/` already has public keys and only the offline ones are left, `make-keys.sh renew signing FOLDER` makes new working keys. Give it `boot-root.key` through a pipe, on a Mac with `pbpaste |`. It does not write that key to a file.
5. Store `boot.key` as `BOOT_KEY` and `list-dev.key` as `LIST_KEY` in `os-dev`, and `list-stable.key` as `LIST_KEY` in `os-stable`. Then delete the three files.
6. Put `boot.crt` and the folder `image` in `signing/` with a pull request.
7. Set `CANAVERAL_OS_PUBLISHING` to `enabled`. **The next merge that can reach a machine starts the first dev build.** Start `os-dev-build.yaml` by hand to have it sooner. The first nightly build needs two dev builds, because it tries an update, and stable needs a nightly one.

`lab/publish-scenario.sh` does all of this in a VM, with keys of its own and a folder instead of GitHub.

## Checks

Run `./dev check` before pushing. It checks syntax and runs the image and release fixtures without starting a VM. Use Node.js 24 or newer with `rsync`, `jq`, `gpg` and OpenSSL 3 or newer. On Linux, put `cc` and `modinfo` on your path for the module fixture. The hosted `os-ci` check validates syntax. When a change can affect the image, it also builds the image for arm64 and x86-64, checks its size and contents, and runs the A/B trial in QEMU. On x86-64 it also installs a machine from the medium, sets up its connection with only a keyboard, encrypts its data, cuts its power, starts from memory and takes optional runtimes through an update. `lab/operator-scenario.sh`, `lab/product-scenario.sh` and `lab/containers-scenario.sh` also need the programs of Canaveral, so run those in the lab.

Record the tested commit, commands, results and any missing boot trials in the PR. For image or boot changes, also verify the installed VM on each affected architecture before claiming readiness.
