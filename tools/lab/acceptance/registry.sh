#!/usr/bin/env bash
# Publish a local OCI image from the runner's installed static BusyBox.
set -euo pipefail
umask 077
world=$1
mkdir -p "$world/root/bin" "$world/root/www/cgi-bin"
busybox=$(command -v busybox)
install -m 0755 "$busybox" "$world/root/bin/busybox"
for name in sh httpd sleep mkdir cat test sha256sum cut printf hostname nc timeout true; do ln -s busybox "$world/root/bin/$name"; done
cat >"$world/root/www/cgi-bin/value" <<'CGI'
#!/bin/sh
printf 'Content-Type: text/plain\r\n\r\n'
case "$QUERY_STRING" in
  write=*) value=${QUERY_STRING#write=}; case "$value" in ''|*[!0-9a-f]*) exit 1 ;; esac; printf '%s' "$value" >/data/value ;;
esac
cat /data/value
CGI
printf 'acceptance\n' >"$world/root/www/index.html"
chmod 0644 "$world/root/www/index.html"
cat >"$world/root/www/cgi-bin/reach" <<'CGI'
#!/bin/sh
printf 'Content-Type: text/plain\r\n\r\n'
case "$QUERY_STRING" in
  internet) address=1.1.1.1; port=443 ;;
  fixture) address=192.31.196.1; port=5000 ;;
  internal-name) address=named.cvl; port=8080 ;;
  public-name) address=one.one.one.one; port=443 ;;
  node1|node2|node3|node4|node5|node6) address="172.30.57.1${QUERY_STRING#node}"; port=22 ;;
  *) exit 1 ;;
esac
# BusyBox takes everything after -e as the program, so -e comes last.
connects() { timeout 3 nc -w 2 "$1" "$2" -e /bin/true </dev/null >/dev/null 2>&1; }
# A probe that does not even reach its own web server proves nothing.
if ! connects 127.0.0.1 8080; then
  printf 'broken\n'
elif connects "$address" "$port"; then
  printf 'reachable\n'
else
  printf 'closed\n'
fi
CGI
# What the resolver of this container says about a name.
cat >"$world/root/www/cgi-bin/lookup" <<'CGI'
#!/bin/sh
printf 'Content-Type: text/plain\r\n\r\n'
case "$QUERY_STRING" in ''|-*|*[!a-z0-9.-]*) exit 1 ;; esac
/bin/busybox nslookup -type=a "$QUERY_STRING" 2>&1
CGI
if [[ ${CVL_CHOICE:-} == L ]]; then
  cat >"$world/root/www/cgi-bin/version" <<'CGI'
#!/bin/sh
printf 'Content-Type: text/plain\r\n\r\n'
cat /release-image-version
CGI
  printf 'v1\n' >"$world/root/release-image-version"
  chmod 0644 "$world/root/release-image-version"
fi
# A page that needs the API of the same app. It is part of the image, because a
# container cannot run a program that it wrote itself.
cat >"$world/root/www/cgi-bin/page" <<'CGI'
#!/bin/sh
if body=$(/bin/busybox wget -q -T 2 -O - http://api.cvl:8080/backend 2>/tmp/page-error); then
  printf 'Content-Type: text/plain\r\n\r\n%s\n' "$body"
else
  printf 'Status: 502 Bad Gateway\r\nContent-Type: text/plain\r\n\r\n'
  cat /tmp/page-error
fi
CGI
chmod 0755 "$world/root/www/cgi-bin/"*
chmod 0755 "$world/root/www" "$world/root/www/cgi-bin" "$world/root/bin"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj '/CN=Canaveral test authority' \
  -keyout "$world/ca.key" -out "$world/ca.pem" 2>/dev/null
for name in authority registry; do
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$name.example.com" \
    -keyout "$world/$name.key" -out "$world/$name.csr" 2>/dev/null
  openssl x509 -req -in "$world/$name.csr" -CA "$world/ca.pem" -CAkey "$world/ca.key" -days 2 \
    -extfile <(printf 'subjectAltName=DNS:%s.example.com\n' "$name") -out "$world/$name.pem" 2>/dev/null
done
if [[ ${CVL_CHOICE:-} == E ]]; then
  pg=/usr/lib/postgresql/16
  mkdir -p "$world/root/usr/lib/postgresql" "$world/root/usr/share/postgresql" "$world/root/etc"
  cp -a "$pg" "$world/root/usr/lib/postgresql/"
  cp -a /usr/share/postgresql/16 "$world/root/usr/share/postgresql/"
  printf 'nobody:x:65534:65534:fixture:/tmp:/bin/sh\n' >"$world/root/etc/passwd"
  printf 'nogroup:x:65534:\n' >"$world/root/etc/group"
  for binary in "$pg/bin/postgres" "$pg/bin/initdb" "$pg"/lib/*.so; do
    ldd "$binary" | awk '{for(i=1;i<=NF;i++) if($i ~ /^\//) print $i}'
  done | sort -u >"$world/postgres-libraries"
  while IFS= read -r library; do
    install -D -m 0755 "$library" "$world/root$library"
  done <"$world/postgres-libraries"
  chmod 0644 "$world/root/etc/passwd" "$world/root/etc/group"
  find "$world/root" -type d -exec chmod 0755 {} +
fi
chmod 0755 "$world/root"
digest() { printf 'sha256:%s' "$(sha256sum "$1" | cut -d' ' -f1)"; }
manifest=application/vnd.oci.image.manifest.v1+json
config=application/vnd.oci.image.config.v1+json
layer=application/vnd.oci.image.layer.v1.tar
descriptor() { jq -cn --arg type "$2" --arg digest "$(digest "$1")" --argjson size "$(stat -c %s "$1")" '{mediaType:$type,digest:$digest,size:$size}'; }
publish() {
  local prefix=$1 layer_file config_file manifest_file manifest_digest
  layer_file=${prefix}layer.tar
  config_file=${prefix}config.json
  manifest_file=${prefix}manifest.json
  tar --owner=0 --group=0 --numeric-owner --mtime=@0 -C "$world/root" -cf "$world/$layer_file" .
  jq -cn --arg layer "$(digest "$world/$layer_file")" \
    '{architecture:"amd64",os:"linux",config:{Entrypoint:["/bin/sh"],Env:["PATH=/bin"]},rootfs:{type:"layers",diff_ids:[$layer]}}' >"$world/$config_file"
  jq -cn --arg type "$manifest" --argjson config "$(descriptor "$world/$config_file" "$config")" \
    --argjson layer "$(descriptor "$world/$layer_file" "$layer")" \
    '{schemaVersion:2,mediaType:$type,config:$config,layers:[$layer]}' >"$world/$manifest_file"
  manifest_digest=$(digest "$world/$manifest_file")
  jq -cn --arg manifest "$manifest" --arg config "$config" --arg layer "$layer" --arg m "$manifest_digest" \
    --arg c "$(digest "$world/$config_file")" --arg l "$(digest "$world/$layer_file")" \
    --arg mf "$manifest_file" --arg cf "$config_file" --arg lf "$layer_file" \
    '{($m):{file:$mf,type:$manifest},($c):{file:$cf,type:$config},($l):{file:$lf,type:$layer}}' >"$world/${prefix}image.json"
  printf '%s\n' "$manifest_digest"
}
m=$(publish '')
if [[ ${CVL_CHOICE:-} == L ]]; then
  printf 'v2\n' >"$world/root/release-image-version"
  publish v2- >"$world/release-v2-digest"
  printf '%s\n' "$m" >"$world/release-tag"
  jq -s 'add' "$world/image.json" "$world/v2-image.json" >"$world/release-images.json"
fi
printf 'registry.example.com:5000/lab/acceptance@%s\n' "$m"
