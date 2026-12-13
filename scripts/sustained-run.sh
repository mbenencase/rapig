#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export LC_ALL=C

config_dir=""
port=3000
out=""

unusable() {
    echo "sustained run: $*" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    [ "$#" -ge 2 ] || unusable "$1 needs a value or is unknown"
    case "$1" in
    --config-dir) config_dir="$2" ;;
    --port) port="$2" ;;
    --out) out="$2" ;;
    *) unusable "unknown argument $1" ;;
    esac
    shift 2
done
[ -n "$config_dir" ] || unusable "--config-dir is needed"
[ -f "$config_dir/config.json" ] || unusable "$config_dir holds no config.json"
[[ "$port" =~ ^[1-9][0-9]*$ ]] && [ "$port" -le 65535 ] || unusable "'$port' is not a port"
for tool in docker curl git awk; do
    command -v "$tool" >/dev/null 2>&1 || unusable "$tool is missing"
done
config_dir="$(cd "$config_dir" && pwd)"

commit="$(git rev-parse --short HEAD)"
tag="rapig-sustained:$commit"
name="rapig-sustained-$$"
[ -n "$out" ] || out="target/battle/sustained-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$out"

logs_pid=""
sampler_pid=""
waiter=""
cleanup() {
    local pid
    for pid in $waiter $sampler_pid $logs_pid; do
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
    docker rm -f "$name" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

docker build --tag "$tag" .
docker run --detach --name "$name" \
    --read-only --cap-drop ALL --security-opt no-new-privileges \
    --volume "$config_dir:/etc/rapig:ro" \
    --publish "$port:3000" --publish 127.0.0.1::9090 \
    --restart no --stop-timeout 30 \
    "$tag" --metrics-addr 0.0.0.0:9090 >/dev/null
docker logs --follow "$name" >"$out/gateway.log" 2>&1 &
logs_pid="$!"
metrics_port="$(docker port "$name" 9090/tcp | head -n 1 | sed 's/.*://')"
scripts/sample-gateway.sh --container "$name" --metrics "http://127.0.0.1:$metrics_port/metrics" \
    --listen-port 3000 --interval 60 --out "$out/samples.csv" &
sampler_pid="$!"
echo "sustained run: the gateway of $commit listens on port $port, metrics on 127.0.0.1:$metrics_port; Ctrl-C stops it"

stopped=false
trap 'stopped=true' INT TERM HUP
while [ "$stopped" = false ]; do
    [ "$(docker inspect --format '{{.State.Running}}' "$name" 2>/dev/null || echo false)" = true ] || break
    sleep 5 &
    waiter="$!"
    wait "$waiter" || true
    kill "$waiter" 2>/dev/null || true
    waiter=""
done
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

if [ "$stopped" = true ]; then
    docker stop --signal SIGTERM "$name" >/dev/null || true
fi
kill "$sampler_pid" 2>/dev/null || true
wait "$sampler_pid" 2>/dev/null || true
sampler_pid=""
code="$(docker inspect --format '{{.State.ExitCode}}' "$name")"
oom="$(docker inspect --format '{{.State.OOMKilled}}' "$name")"
restarts="$(docker inspect --format '{{.RestartCount}}' "$name")"
echo "sustained run: exit code $code, OOMKilled $oom, restart count $restarts"
verdict_code=0
scripts/check-samples.sh "$out/samples.csv" || verdict_code=$?
echo "sustained run: check-samples.sh exited with $verdict_code"

if [ "$stopped" = false ]; then
    echo "sustained run failed: the gateway ended by itself" >&2
    exit 1
fi
if [ "$oom" != false ] || [ "$code" != 0 ]; then
    echo "sustained run failed: the gateway exited with code $code, OOMKilled $oom" >&2
    exit 1
fi
