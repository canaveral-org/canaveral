#!/usr/bin/env bash
# Publish a local OCI image from the runner's installed static BusyBox.
set -euo pipefail
umask 077
world=$1
mkdir -p "$world/root/bin" "$world/root/www/cgi-bin"
busybox=$(command -v busybox)
install -m 0755 "$busybox" "$world/root/bin/busybox"
for name in sh httpd sleep mkdir cat test sha256sum cut printf hostname; do ln -s busybox "$world/root/bin/$name"; done
cat >"$world/root/www/cgi-bin/value" <<'CGI'
#!/bin/sh
printf 'Content-Type: text/plain\r\n\r\n'
case "$QUERY_STRING" in
  write=*) value=${QUERY_STRING#write=}; case "$value" in ''|*[!0-9a-f]*) exit 1 ;; esac; printf '%s' "$value" >/data/value ;;
esac
cat /data/value
CGI
chmod 0755 "$world/root/www/cgi-bin/value"
chmod 0755 "$world/root/www" "$world/root/www/cgi-bin" "$world/root/bin"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj '/CN=Canaveral test authority' \
  -keyout "$world/ca.key" -out "$world/ca.pem" 2>/dev/null
for name in authority registry; do
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$name.example.com" \
    -keyout "$world/$name.key" -out "$world/$name.csr" 2>/dev/null
  openssl x509 -req -in "$world/$name.csr" -CA "$world/ca.pem" -CAkey "$world/ca.key" -days 2 \
    -extfile <(printf 'subjectAltName=DNS:%s.example.com\n' "$name") -out "$world/$name.pem" 2>/dev/null
done
tar --owner=0 --group=0 --numeric-owner --mtime=@0 -C "$world/root" -cf "$world/layer.tar" bin www
digest() { printf 'sha256:%s' "$(sha256sum "$1" | cut -d' ' -f1)"; }
jq -cn --arg layer "$(digest "$world/layer.tar")" \
  '{architecture:"amd64",os:"linux",config:{Entrypoint:["/bin/sh"],Env:["PATH=/bin"]},rootfs:{type:"layers",diff_ids:[$layer]}}' >"$world/config.json"
manifest=application/vnd.oci.image.manifest.v1+json
config=application/vnd.oci.image.config.v1+json
layer=application/vnd.oci.image.layer.v1.tar
descriptor() { jq -cn --arg type "$2" --arg digest "$(digest "$1")" --argjson size "$(stat -c %s "$1")" '{mediaType:$type,digest:$digest,size:$size}'; }
jq -cn --arg type "$manifest" --argjson config "$(descriptor "$world/config.json" "$config")" \
  --argjson layer "$(descriptor "$world/layer.tar" "$layer")" \
  '{schemaVersion:2,mediaType:$type,config:$config,layers:[$layer]}' >"$world/manifest.json"
m=$(digest "$world/manifest.json")
jq -cn --arg manifest "$manifest" --arg config "$config" --arg layer "$layer" --arg m "$m" \
  --arg c "$(digest "$world/config.json")" --arg l "$(digest "$world/layer.tar")" \
  '{($m):{file:"manifest.json",type:$manifest},($c):{file:"config.json",type:$config},($l):{file:"layer.tar",type:$layer}}' >"$world/image.json"
printf 'registry.example.com:5000/lab/acceptance@%s\n' "$m"
