#!/bin/sh
# Make or replace the keys that sign Canaveral OS.
#
#   make-keys.sh make DIRECTORY           make a complete set
#   make-keys.sh replace boot DIRECTORY   a new boot key, from the same root
#   make-keys.sh replace dev|stable DIRECTORY   a new key for that update list
#   make-keys.sh renew PUBLIC DIRECTORY   new keys for a builder that has none
#
# `renew` reads boot-root.key from a pipe and never writes it to a file. PUBLIC is the
# folder signing/ of this repository, which has the public parts of the offline
# keys. Machines trust the new boot key at once, because the root stays. They trust
# the new list keys after an update to an image that holds DIRECTORY/image.
#
# The lab makes a set for each trial and throws it away. What it leaves:
#
#   offline/boot-root.key   makes boot keys. The firmware of a machine trusts it.
#   offline/list-spare.key  signs an update list when another key is lost or stolen
#   boot.key                signs the boot loader and the boot files
#   list-dev.key            signs the update lists of the dev and nightly tracks
#   list-stable.key         signs the update list of the stable track
#   image/                  the public parts, which go into the image
#
# A replaced list key stays, as list-dev-1.key. Sign the last list of its folder
# with list-spare.key instead: the release that it leads to no longer knows the
# replaced key, and checks its optional runtimes by that list.
set -eu
umask 077
action=${1:-}
[ $# -eq 0 ] || shift
what=
case $action in
  make) [ $# -eq 1 ] || action= ;;
  renew)
    [ $# -eq 2 ] || action=
    public=${1:-}
    [ $# -eq 0 ] || shift
    ;;
  replace)
    what=${1:-}
    [ $# -eq 2 ] || action=
    [ $# -eq 0 ] || shift
    ;;
  *) action= ;;
esac
case $action:$what in
  make: | renew: | replace:boot | replace:dev | replace:stable) ;;
  *)
    sed -n '2,7p' "$0" >&2; exit 2
    ;;
esac
dir=$1
tracks=$dir/image/usr/lib/canaveral-os/tracks
GNUPGHOME=$(mktemp -d)
export GNUPGHOME
unfinished=
trap 'gpgconf --kill all 2>/dev/null || true; rm -rf "$GNUPGHOME" ${unfinished:+"$unfinished"}' EXIT
trap 'exit 130' INT TERM

# Firmware checks neither dates nor names. RSA with 2048 bits is what all of it reads.
boot_key() { # ROOT_CERTIFICATE ROOT_KEY, which can be /dev/stdin
  openssl req -quiet -newkey rsa:2048 -sha256 -noenc -subj '/CN=Canaveral OS boot' \
    -keyout "$dir/boot.key" -x509 -days 3650 -addext basicConstraints=critical,CA:FALSE \
    -CA "$1" -CAkey "$2" -out "$dir/boot.crt"
}
list_key() { # NAME FILE
  gpg --batch --quiet --passphrase '' --quick-gen-key "Canaveral OS $1" ed25519 sign never
  gpg --batch --quiet --armor --export-secret-keys "=Canaveral OS $1" >"$2.key"
  gpg --batch --quiet --export "=Canaveral OS $1" >"$2.gpg"
}
# Each track has a folder on the server and the keys that may sign its list. A
# replaced key gets a new folder. The old one keeps a last list, signed with the
# spare key, that leads to a release with the new key.
spare=$dir/offline/list-spare.gpg
track() { # TRACK KEY NUMBER
  mkdir -p "$tracks/$1"
  cat "$dir/list-$2.gpg" "$spare" >"$tracks/$1/keys.gpg"
  echo "$1-$3" >"$tracks/$1/folder"
}
number() { sed 's/.*-//' "$tracks/$1/folder"; }

case $action:$what in
  make:)
    if [ -e "$dir" ]; then
      echo "$dir already exists" >&2; exit 1
    fi
    mkdir -p "$dir/offline" "$dir/image/efi/loader/keys/auto"
    openssl req -quiet -newkey rsa:2048 -sha256 -noenc -subj '/CN=Canaveral OS boot root' \
      -keyout "$dir/offline/boot-root.key" -x509 -days 7300 -addext basicConstraints=critical,CA:TRUE \
      -out "$dir/offline/boot-root.crt"
    boot_key "$dir/offline/boot-root.crt" "$dir/offline/boot-root.key"
    list_key 'spare update list' "$dir/offline/list-spare"
    list_key 'dev update list' "$dir/list-dev"
    list_key 'stable update list' "$dir/list-stable"
    track dev dev 1
    track nightly dev 1
    track stable stable 1
    # What the boot loader hands to firmware that has no keys yet.
    node "$(dirname "$0")/firmware-keys.mjs" "$dir/offline/boot-root.key" "$dir/offline/boot-root.crt" \
      "$dir/image/efi/loader/keys/auto"
    ;;
  renew:)
    if [ -e "$dir" ]; then
      echo "$dir already exists" >&2; exit 1
    fi
    if [ -t 0 ]; then
      echo "Give boot-root.key through a pipe, or the screen would show it. On a Mac: pbpaste | $0 renew ..." >&2; exit 2
    fi
    # Only this shell and openssl hold the root key. A pipe passes it on, because a
    # file could stay behind when somebody kills this.
    root_key=$(cat)
    give_root() { printf '%s\n' "$root_key"; }
    root=$GNUPGHOME/boot-root
    node "$(dirname "$0")/root-certificate.mjs" "$public/image/efi/loader/keys/auto/db.auth" >"$root.crt"
    if ! give_root | openssl pkey -in /dev/stdin -passin pass: -pubout -out "$root.given" 2>/dev/null ||
      ! openssl x509 -in "$root.crt" -noout -pubkey | cmp -s - "$root.given"; then
      echo "The input is not the boot-root.key that machines trust. Nothing was made." >&2; exit 1
    fi
    spare=$GNUPGHOME/list-spare.gpg
    gpg --batch --quiet --import "$public/image/usr/lib/canaveral-os/tracks/stable/keys.gpg"
    gpg --batch --quiet --export '=Canaveral OS spare update list' >"$spare"
    [ -s "$spare" ] || {
      echo "$public has no public key of list-spare. Nothing was made." >&2; exit 1
    }
    # Otherwise the names of the replaced list keys would be there twice.
    gpg --batch --quiet --yes --delete-keys '=Canaveral OS stable update list'
    # This fails when somebody made the folder meanwhile. From here on it is ours,
    # and it goes again when a step fails.
    mkdir "$dir"
    unfinished=$dir
    mkdir "$dir/image"
    cp -R "$public/image/efi" "$dir/image/efi"
    give_root | boot_key "$root.crt" /dev/stdin
    root_key=
    list_key 'dev update list' "$dir/list-dev"
    list_key 'stable update list' "$dir/list-stable"
    track dev dev 1
    track nightly dev 1
    track stable stable 1
    ;;
  replace:boot) boot_key "$dir/offline/boot-root.crt" "$dir/offline/boot-root.key" ;;
  replace:dev)
    next=$(($(number dev) + 1))
    mv "$dir/list-dev.key" "$dir/list-dev-$(number dev).key"
    list_key 'dev update list' "$dir/list-dev"
    track dev dev "$next"
    track nightly dev "$next"
    ;;
  replace:stable)
    next=$(($(number stable) + 1))
    mv "$dir/list-stable.key" "$dir/list-stable-$(number stable).key"
    list_key 'stable update list' "$dir/list-stable"
    track stable stable "$next"
    ;;
esac
# The image is public, and its files belong to everyone.
chmod -R u=rwX,go=rX "$dir/image"
unfinished=
