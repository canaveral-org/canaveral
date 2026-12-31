#!/usr/bin/env bash
# What the HTTPS tests share: a machine that stays as it was, the pinned
# container runtime and an outside world with its own names, certificate
# authority and image registry. The caller sets here and runs as process 1 of
# its own process and mount namespace.
# shellcheck shell=bash disable=SC2034,SC2154
umask 077
# A service starts with this soft limit by default. The node raises its own.
ulimit -Hn 65536
ulimit -Sn 1024
unset SSL_CERT_FILE SSL_CERT_DIR
# The host runs only tools below directories that root alone can write to.
scratch=$(mktemp -d /var/lib/cnv-https.XXXXXXXX)
outside=192.0.2.1
# The registry client accepts only public addresses. This one belongs to the
# AS112 sink that answers for private ranges; here it never leaves the test.
registry=192.31.196.1
world=$scratch/world
# A test with several machines adds -NAME to this for each.
cgroup=/sys/fs/cgroup/canaveral-https-$(head -c 4 /dev/urandom | od -An -tx1 | tr -d " \n")
made=()
# A step inside wait_for can end the test while its messages go to a file.
exec 3>&2
cleanup() {
  local result=$? pid left
  exec 2>&3
  trap - EXIT
  # Go on when a step fails, also when a full disk takes no message.
  set +e
  if ((result != 0)); then
    echo "FAILED after: ${step:-start}" >&2
    cat "$scratch/wait.err" >&2 2>/dev/null || true
    if [[ -n ${route:-} ]] && declare -F hostname_status >/dev/null; then hostname_status "$route" >&2 || true; fi
    for log in "$scratch"/*.log; do
      printf -- '--- %s\n' "${log##*/}" >&2
      awk '!(/"level":"INFO"/ && /RaftMsg|openraft/)' "$log" | grep -v 'heartbeat receipt\|loading plugin' | tail -n "${CNV_HTTPS_LOG_LINES:-25}" | cut -c1-1200 >&2 || true
    done
  fi
  # This is process 1 of its own process namespace: end everything else in it.
  kill -KILL -1 2>/dev/null || true
  for pid in $(jobs -p); do wait "$pid" 2>/dev/null || true; done
  for left in 1 2 3 4 5; do
    find "$cgroup"* -depth -type d -exec rmdir {} + 2>/dev/null || true
    if ! compgen -G "$cgroup*" >/dev/null; then break; fi
    sleep .5
  done
  if compgen -G "$cgroup*" >&2; then
    echo 'these cgroups remain' >&2
    result=1
  fi
  awk -v root="$scratch/" 'index($2, root) == 1 {print $2}' /proc/self/mounts | sort -r | xargs -r -n1 umount -l || result=1
  for left in ${made[@]+"${made[@]}"}; do umount -l "$left" && rmdir "$left" || result=1; done
  rm -rf --one-file-system "$scratch" || result=1
  exit "$result"
}
trap cleanup EXIT
fail() {
  printf 'https: %s\n' "$*" >&2; exit 1
}
say() {
  step=$1
  printf 'ASSERT %s (%ss)\n' "$1" "$SECONDS"
}
wait_for() {
  local name=$1 limit=$((SECONDS + $2))
  shift 2
  until "$@" >/dev/null 2>"$scratch/wait.err"; do
    if ((SECONDS >= limit)); then
      cat "$scratch/wait.err" >&2
      fail "timed out: $name"
    fi
    sleep .5
  done
}
uuid() { cat /proc/sys/kernel/random/uuid; }
in_ns() {
  local ns=$1; shift
  nsenter --net="/run/netns/$ns" -- "$@"
}

for program in node go openssl jq nft conntrack ip nsenter curl mkfs.ext4; do
  command -v "$program" >/dev/null || fail "missing $program"
done
mkdir -p "$world"
# The test's own namespaces, mesh markers and container state hide the machine's.
for directory in /run/netns /run/canaveral-mesh /run/canaveral-executor /run/containerd; do
  if mkdir "$directory" 2>/dev/null; then made+=("$directory"); fi
  mount -t tmpfs -o mode=0700 tmpfs "$directory"
done

# ---- the pinned container runtime ----------------------------------------------

case $(uname -m) in
  aarch64) go_arch=arm64 arch=aarch64 ;;
  x86_64) go_arch=amd64 arch=x86_64 ;;
  *) fail 'unsupported machine' ;;
esac
tools=${CNV_HTTPS_RUNTIME:-$scratch/tools}
pin() {
  jq -er --arg arch "$arch" --arg name "$1" ".[\$arch][] | select(.name == \$name) | $2" \
    "$here/../../../src/core/compute/backends/container/runtime-pins.json"
}
if [[ ! -x $tools/bin/containerd ]]; then
  mkdir -p "$tools/bin" "$scratch/download"
  for name in containerd runc; do
    curl --proto '=https' --proto-redir '=https' --fail --silent --show-error --location --retry 2 --max-time 180 \
      --output "$scratch/download/$name" "$(pin "$name" .url)"
    printf '%s  %s\n' "$(pin "$name" .sha256)" "$scratch/download/$name" | sha256sum --check --quiet
  done
  tar -xzf "$scratch/download/containerd" --no-same-owner -C "$tools" bin/containerd bin/ctr bin/containerd-shim-runc-v2
  install -m 0755 "$scratch/download/runc" "$tools/bin/runc"
  chmod -R go+rX "$tools"
  rm -rf "$scratch/download"
fi

# ---- the outside world -------------------------------------------------------

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj '/CN=HTTPS test authority' \
  -keyout "$world/ca.key" -out "$world/ca.pem" 2>/dev/null
for name in authority registry; do
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$name.example.com" \
    -keyout "$world/$name.key" -out "$world/$name.csr" 2>/dev/null
  openssl x509 -req -in "$world/$name.csr" -CA "$world/ca.pem" -CAkey "$world/ca.key" -days 2 \
    -extfile <(printf 'subjectAltName=DNS:%s.example.com\n' "$name") -out "$world/$name.pem" 2>/dev/null
done

# An image with one static program.
mkdir "$world/root" "$world/go"
(cd "$world/go" && HOME=$world CGO_ENABLED=0 GOOS=linux GOARCH=$go_arch GOFLAGS=-mod=mod GOCACHE=$world/go-cache \
  go build -trimpath -o "$world/root/web" "$here/web.go")
rm -rf "$world/go-cache"
chmod 0755 "$world/root" "$world/root/web"
tar --owner=0 --group=0 --numeric-owner --mtime=@0 -C "$world/root" -cf "$world/layer.tar" web
digest() { printf 'sha256:%s' "$(sha256sum "$1" | cut -d' ' -f1)"; }
jq -cn --arg arch "$go_arch" --arg layer "$(digest "$world/layer.tar")" \
  '{architecture:$arch,os:"linux",config:{Entrypoint:["/web"]},rootfs:{type:"layers",diff_ids:[$layer]}}' >"$world/config.json"
descriptor() { jq -cn --arg type "$2" --arg digest "$(digest "$1")" --argjson size "$(stat -c %s "$1")" '{mediaType:$type,digest:$digest,size:$size}'; }
manifest=application/vnd.oci.image.manifest.v1+json
config=application/vnd.oci.image.config.v1+json
layer=application/vnd.oci.image.layer.v1.tar
jq -cn --arg type "$manifest" --argjson config "$(descriptor "$world/config.json" "$config")" \
  --argjson layer "$(descriptor "$world/layer.tar" "$layer")" \
  '{schemaVersion:2,mediaType:$type,config:$config,layers:[$layer]}' >"$world/manifest.json"
jq -n --arg manifest "$manifest" --arg config "$config" --arg layer "$layer" --arg m "$(digest "$world/manifest.json")" \
  --arg c "$(digest "$world/config.json")" --arg l "$(digest "$world/layer.tar")" '
  {($m):{file:"manifest.json",type:$manifest},($c):{file:"config.json",type:$config},
   ($l):{file:"layer.tar",type:$layer}}' >"$world/image.json"
image_ref="registry.example.com:5000/lab/web@$(digest "$world/manifest.json")"

# Names and trust, seen only in this mount namespace.
printf 'nameserver %s\noptions timeout:1 attempts:2\n' "$outside" >"$scratch/resolv.conf"
printf '127.0.0.1 localhost\n' >"$scratch/hosts"
cat /etc/ssl/certs/ca-certificates.crt "$world/ca.pem" >"$scratch/trust.pem"
chmod 0644 "$scratch"/{resolv.conf,hosts,trust.pem}
mount --bind "$scratch/resolv.conf" "$(realpath /etc/resolv.conf)"
mount --bind "$scratch/hosts" /etc/hosts
mount --bind "$scratch/trust.pem" /etc/ssl/certs/ca-certificates.crt

outside_change() { in_ns outside curl --fail --silent --show-error --data "$2" "http://127.0.0.1:9000/$1"; }
