#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
tag="rapig-container-check:$$"
name="rapig-container-check-$$"
work="$(mktemp -d)"

cleanup() {
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker rmi -f "$tag" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT

fail() {
    echo "container check failed: $*" >&2
    exit 1
}

wait_for() {
    for _ in $(seq 50); do
        if "$@" >/dev/null 2>&1; then
            return 0
        fi
        sleep 0.1
    done
    return 1
}

docker build --tag "$tag" "$root"

user="$(docker image inspect --format '{{.Config.User}}' "$tag")"
[ "$user" = "65532:65532" ] || fail "the image user is '$user'"

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)"
printed="$(docker run --rm "$tag" --version)"
[ "$printed" = "rapig $version" ] || fail "--version printed '$printed'"

if docker run --rm --entrypoint /bin/sh "$tag" -c true >/dev/null 2>&1; then
    fail "the image holds /bin/sh"
fi

mkdir "$work/config"
printf '{ "endpoints": [] }\n' >"$work/config/config.json"
chmod 755 "$work" "$work/config"
chmod 644 "$work/config/config.json"

docker run --detach --name "$name" \
    --read-only --cap-drop ALL --security-opt no-new-privileges \
    --volume "$work/config:/etc/rapig:ro" \
    --publish 127.0.0.1::3000 \
    "$tag" >/dev/null
port="$(docker port "$name" 3000/tcp | head -n 1 | sed 's/.*://')"

wait_for curl --fail --silent "http://127.0.0.1:$port/healthz" || fail "/healthz did not answer 200 within 5 s"

uid="$(docker top "$name" -o pid,uid | tail -n 1 | awk '{print $2}')"
[ "$uid" = "65532" ] || fail "the gateway runs as UID '$uid'"

reloaded() {
    docker logs "$name" 2>&1 | grep -q '"message":"Config reloaded"'
}
docker kill --signal HUP "$name" >/dev/null
wait_for reloaded || fail "no Config reloaded line within 5 s of SIGHUP"

stopping="$(date +%s%N)"
docker stop "$name" >/dev/null
stop_ms=$((($(date +%s%N) - stopping) / 1000000))
[ "$stop_ms" -le 5000 ] || fail "docker stop took $stop_ms ms"
code="$(docker inspect --format '{{.State.ExitCode}}' "$name")"
[ "$code" = "0" ] || fail "the gateway exited with code $code"
docker logs "$name" 2>&1 | grep -q '"message":"Shutdown signal received"' || fail "no Shutdown signal received line"

echo "container check passed"
