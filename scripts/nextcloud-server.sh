#!/usr/bin/env bash
# Starts throwaway Nextcloud servers for the sync tests, with made-up users and nothing real in them.
#
#   scripts/nextcloud-server.sh start 34 [port]    (33, 34, 35; port 8034 by default)
#   scripts/nextcloud-server.sh occ 34 app:list    (the server's own command line)
#   scripts/nextcloud-server.sh stop 34
#
# Users: anna and ben (password "made-up-anna", "made-up-ben"), who share the folder "Team" of anna's.
set -euo pipefail
verb="${1:?start, occ or stop}" version="${2:?a version, such as 34}"
name="drivedeck-test-nextcloud-$version"
occ() { docker exec -u www-data "$name" php occ "$@"; }
case "$verb" in
start)
    port="${3:-80$version}"
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker run -d --name "$name" -p "127.0.0.1:$port:80" -e SQLITE_DATABASE=nc \
        -e NEXTCLOUD_ADMIN_USER=admin -e NEXTCLOUD_ADMIN_PASSWORD=made-up-admin \
        -e NEXTCLOUD_TRUSTED_DOMAINS="localhost 127.0.0.1" "nextcloud:$version-apache" >/dev/null
    for _ in $(seq 120); do
        curl -fs "http://127.0.0.1:$port/status.php" 2>/dev/null | grep -q '"installed":true' && break
        sleep 1
    done
    # (a test makes many changes at once: not what these are for)
    occ config:system:set ratelimit.protection.enabled --type=boolean --value=false >/dev/null
    occ config:system:set auth.bruteforce.protection.enabled --type=boolean --value=false >/dev/null
    # (new accounts would start full of examples)
    occ config:system:set skeletondirectory --value= >/dev/null
    for who in anna ben; do
        docker exec -u www-data -e OC_PASS="made-up-$who" "$name" php occ user:add --password-from-env "$who" >/dev/null
    done
    occ app:enable files_external >/dev/null
    docker exec "$name" sh -c 'mkdir -p /srv/outside && chown www-data /srv/outside'
    occ files_external:create Outside local null::null -c datadir=/srv/outside --user anna >/dev/null 2>&1 ||
        occ files_external:create Outside local null::null -c datadir=/srv/outside >/dev/null
    dav="http://127.0.0.1:$port/remote.php/dav/files/anna"
    curl -fsS -u anna:made-up-anna -X MKCOL "$dav/Team"
    curl -fsS -u anna:made-up-anna -H 'OCS-APIRequest: true' -d path=/Team -d shareType=0 -d shareWith=ben \
        -d permissions=31 "http://127.0.0.1:$port/ocs/v2.php/apps/files_sharing/api/v1/shares" >/dev/null
    echo "http://127.0.0.1:$port is ready"
    ;;
occ) shift 2; occ "$@" ;;
stop) docker rm -f "$name" >/dev/null ;;
*) echo "start, occ or stop" >&2; exit 2 ;;
esac
