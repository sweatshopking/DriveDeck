#!/usr/bin/env bash
# Builds drivedeck-tailnet, and the licences of all that's in it. Needs Go (go.mod says which).
#   tailnet/build.sh <where the program goes> [<where the licences go>]
set -euo pipefail
out="$(realpath -m "$1")" licences="${2:+$(realpath -m "$2")}"
cd "$(dirname "$0")"
# `tags` leaves out what this doesn't need of Tailscale's library: above all that it sends its logs to them.
# (main.go doesn't start when that's in it.)
CGO_ENABLED=0 go build -trimpath -buildvcs=false -mod=readonly -tags "$(cat tags)" -ldflags "-s -w" -o "$out" .
[ -n "$licences" ] || exit 0
{
    echo "drivedeck-tailnet is part of DriveDeck (GPL-3.0-or-later). Built into it are the Go language's own"
    echo "library and these modules, each under its own licence. None of their makers have anything to do with DriveDeck."
    printf '\n\n==== Go %s ====\n\n' "$(go env GOVERSION)"
    cat "$(go env GOROOT)/LICENSE"
    go version -m "$out" | awk '$1 == "dep" || $1 == "=>" { print $2 "@" $3 }' | while read -r m; do
        dir="$(go list -m -f '{{.Dir}}' "$m")"
        printf '\n\n==== %s ====\n' "$m"
        found="$(find "$dir" -maxdepth 1 -type f \( -iname 'licen[cs]e*' -o -iname 'copying*' -o -iname 'notice*' -o -iname 'patents*' \) | sort)"
        [ -n "$found" ] || { echo "error: no licence found for $m" >&2; exit 1; }
        while read -r f; do printf '\n'; cat "$f"; done <<<"$found"
    done
} >"$licences"
