#!/usr/bin/env bash
# A made-up Tailscale on this machine, with nothing real in it: a control server (Headscale), a Nextcloud that only
# answers there, and a computer whose person has no rights and no Tailscale. For scripts/tailnet-try.py.
#
#   scripts/tailnet-net.sh start <folder with the programs engine and drivedeck-tailnet>
#   scripts/tailnet-net.sh stop
set -euo pipefail
at=/tmp/ddt-net
all="ddt-control ddt-server ddt-server-way ddt-computer"
stop() { docker rm -fv $all >/dev/null 2>&1 || true; docker network rm ddt-wan >/dev/null 2>&1 || true; }
[ "${1:?start or stop}" = stop ] && { stop; exit; }
bin="$(realpath "${2:?the folder with the programs}")"
stop
rm -rf "$at"; mkdir -p "$at/control" /tmp/ddt-work; chmod 777 /tmp/ddt-work
cd "$at"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 30 -keyout ca.key -out ca.crt -subj "/CN=Test CA" 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout control/tls.key -out hs.csr -subj "/CN=hs.test" 2>/dev/null
echo "subjectAltName=DNS:hs.test,IP:172.30.0.2" >ext
openssl x509 -req -in hs.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 30 -extfile ext -out control/tls.crt 2>/dev/null
chmod 644 control/tls.key ca.crt
cat >control/config.yaml <<'C'
server_url: https://hs.test
listen_addr: 0.0.0.0:443
noise: {private_key_path: /var/lib/headscale/noise.key}
prefixes: {v4: 100.64.0.0/10, v6: fd7a:115c:a1e0::/48, allocation: sequential}
derp:
  server: {enabled: true, region_id: 999, region_code: test, region_name: Test, stun_listen_addr: "0.0.0.0:3478", private_key_path: /var/lib/headscale/derp.key, automatically_add_embedded_derp_region: true, ipv4: 172.30.0.2, verify_clients: false}
  urls: []
  auto_update_enabled: false
disable_check_updates: true
database: {type: sqlite, sqlite: {path: /var/lib/headscale/db.sqlite}}
tls_cert_path: /etc/headscale/tls.crt
tls_key_path: /etc/headscale/tls.key
dns: {magic_dns: true, base_domain: tail.test, override_local_dns: false, nameservers: {global: []}}
unix_socket: /var/run/headscale/headscale.sock
logtail: {enabled: false}
C
docker network create --subnet 172.30.0.0/24 ddt-wan >/dev/null
docker run -d --name ddt-control --network ddt-wan --ip 172.30.0.2 --network-alias hs.test -v "$at/control:/etc/headscale:ro" \
    -v /var/lib/headscale headscale/headscale:latest serve >/dev/null
for _ in $(seq 30); do docker exec ddt-control headscale users create josie >/dev/null 2>&1 && break; sleep 0.5; done
key="$(docker exec ddt-control headscale preauthkeys create -u 1 --reusable -e 48h 2>/dev/null | tail -1)"
way="--network ddt-wan --add-host hs.test:172.30.0.2 -v $at/ca.crt:/ca.crt:ro -e SSL_CERT_FILE=/ca.crt"
docker run -d --name ddt-server-way --hostname cloud $way --ip 172.30.0.3 --cap-add NET_ADMIN --device /dev/net/tun \
    -e TS_USERSPACE=false -e "TS_AUTHKEY=$key" -e TS_EXTRA_ARGS=--login-server=https://hs.test tailscale/tailscale:latest >/dev/null
docker run -d --name ddt-server --network container:ddt-server-way -e SQLITE_DATABASE=nc -e NEXTCLOUD_ADMIN_USER=admin \
    -e NEXTCLOUD_ADMIN_PASSWORD=made-up-admin -e NEXTCLOUD_TRUSTED_DOMAINS="cloud cloud.tail.test" nextcloud:34-apache >/dev/null
occ() { docker exec -u www-data ddt-server php occ "$@"; }
for _ in $(seq 120); do occ status 2>/dev/null | grep -q "installed: true" && break; sleep 1; done
occ config:system:set auth.bruteforce.protection.enabled --type=boolean --value=false >/dev/null
occ config:system:set ratelimit.protection.enabled --type=boolean --value=false >/dev/null
occ config:system:set skeletondirectory --value= >/dev/null
docker exec -u www-data -e OC_PASS=made-up-anna ddt-server php occ user:add --password-from-env anna >/dev/null
# (only this machine itself, which stands beside it all, gets to the server without Tailscale)
docker exec ddt-server-way iptables -A INPUT -i eth0 -p tcp --dport 80 ! -s 172.30.0.1 -j DROP
docker run -d --name ddt-computer --hostname laptop $way --ip 172.30.0.4 --cap-drop ALL --user "$(id -u):$(id -g)" --tmpfs /run/ddt:mode=1777 \
    -v "$bin:/bin-dd:ro" -v /tmp/ddt-work:/work --shm-size 512m --entrypoint sleep "${DDT_IMAGE:-selenium/standalone-chromium:latest}" infinity >/dev/null
echo "ready"
