#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export LC_ALL=C

duration=1800
tls=false
out=""
port_base="${SOAK_PORT_BASE:-18180}"
key="soak-key-for-tests-only"
read -r -a cargo <<<"${RAPIG_CARGO:-cargo}"

unusable() {
    echo "soak test: $*" >&2
    exit 2
}

fail() {
    echo "soak test failed: $*" >&2
    exit 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
    --tls)
        tls=true
        shift
        ;;
    --duration | --out)
        [ "$#" -ge 2 ] || unusable "$1 needs a value"
        if [ "$1" = --duration ]; then duration="$2"; else out="$2"; fi
        shift 2
        ;;
    *) unusable "unknown argument $1" ;;
    esac
done
for value in "$duration" "$port_base"; do
    [[ "$value" =~ ^[1-9][0-9]*$ ]] || unusable "'$value' is not a positive whole number"
done
[ "$duration" -ge 120 ] || unusable "--duration must be at least 120 seconds, for 10 samples"
for tool in k6 curl jq git ss awk; do
    command -v "$tool" >/dev/null 2>&1 || unusable "$tool is missing"
done

listen_port="$port_base"
metrics_port=$((port_base + 1))
a_port=$((port_base + 2))
b_port=$((port_base + 3))
for port in "$listen_port" "$metrics_port" "$a_port" "$b_port"; do
    [ -z "$(ss -Htln "sport = :$port")" ] || unusable "port $port is already in use"
done

dirty="$(git status --porcelain)"
if [ -n "$dirty" ]; then
    echo "soak test: the tree has uncommitted changes, so a report could not name the code that ran:" >&2
    echo "$dirty" >&2
    exit 1
fi
commit="$(git rev-parse --short HEAD)"

[ -n "$out" ] || out="target/battle/soak-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$out"

pids=()
b_pid=""
sampler_pid=""
cleanup() {
    local pid
    for pid in "${pids[@]}" $b_pid $sampler_pid; do
        kill "$pid" 2>/dev/null || true
    done
    for pid in "${pids[@]}" $b_pid $sampler_pid; do
        wait "$pid" 2>/dev/null || true
    done
    rm -f "$out/config.json.next" "$out/config.json.good"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

"${cargo[@]}" build --release --locked
"${cargo[@]}" build --release --locked --example bench_upstream

scheme=http
tls_args=()
if [ "$tls" = true ]; then
    scheme=https
    tls_args=(--tls-cert tests/fixtures/tls-cert.pem --tls-key tests/fixtures/tls-key.pem)
fi
gateway="$scheme://127.0.0.1:$listen_port"
a="http://127.0.0.1:$a_port"
b="http://127.0.0.1:$b_port"

write_config() {
    local toggle=""
    [ "$1" = on ] && toggle=",
    { \"base\": \"$a\", \"path\": \"/toggle\" }"
    cat >"$2" <<JSON
{ "endpoints": [
    { "base": "$a", "path": "/steady", "max_concurrent_requests": 1000 },
    { "base": "$a", "path": "/auth",
      "auth": { "header_name": "x-soak-key", "expected_value": "$key" } },
    { "base": "$a", "path": "/upload" },
    { "base": "$a/bytes", "path": "/download", "strip_prefix": true },
    { "base": "$a/delay", "path": "/timeout", "strip_prefix": true,
      "timeouts": { "response_ms": 200 } },
    { "base": "$a/delay", "path": "/gone", "strip_prefix": true },
    { "base": "$a", "path": "/limited", "rate_limit": { "requests": 5, "per_seconds": 1 } },
    { "targets": ["$b", "$a"], "path": "/flapping", "max_concurrent_requests": 1000,
      "timeouts": { "response_ms": 1000 },
      "circuit_breaker": { "failures": 3, "open_ms": 2000 },
      "retries": { "per_request": 1, "budget_percent": 20 } }$toggle
] }
JSON
}

toggle=on
write_config "$toggle" "$out/config.json"
cp "$out/config.json" "$out/config-with-toggle.json"
write_config off "$out/config-without-toggle.json"

start_b() {
    target/release/examples/bench_upstream "127.0.0.1:$b_port" >/dev/null 2>&1 &
    b_pid="$!"
}
target/release/examples/bench_upstream "127.0.0.1:$a_port" >/dev/null 2>&1 &
pids+=("$!")
start_b
target/release/rapig --config "$out/config.json" --listen-addr "127.0.0.1:$listen_port" \
    --metrics-addr "127.0.0.1:$metrics_port" --log-level warn "${tls_args[@]}" >"$out/gateway.log" 2>&1 &
gateway_pid="$!"
pids+=("$gateway_pid")

ready() {
    for _ in $(seq 100); do
        if curl -fsk -o /dev/null "$1"; then
            return 0
        fi
        sleep 0.1
    done
    fail "$1 did not answer within 10 s"
}
ready "$a/"
ready "$b/"
ready "$gateway/healthz"

scripts/sample-gateway.sh --pid "$gateway_pid" --metrics "http://127.0.0.1:$metrics_port/metrics" \
    --listen-port "$listen_port" --upstream-ports "$a_port,$b_port" --interval 10 --out "$out/samples.csv" &
sampler_pid="$!"

reload_problems="$out/reload-problems.txt"
: >"$reload_problems"
reloads=0
stops=0

count_lines() {
    grep -c "$1" "$out/gateway.log" || true
}

wait_for_more() {
    local pattern="$1" before="$2"
    for _ in $(seq 100); do
        [ "$(count_lines "$pattern")" -gt "$before" ] && return 0
        sleep 0.1
    done
    return 1
}

toggle_answer() {
    curl -sk -o /dev/null -w '%{http_code}' --max-time 5 "$gateway/toggle" || true
}

expected_toggle() {
    if [ "$toggle" = on ]; then echo 200; else echo 404; fi
}

wait_for_toggle() {
    for _ in $(seq 100); do
        [ "$(toggle_answer)" = "$(expected_toggle)" ] && return 0
        sleep 0.1
    done
    echo "after $1, /toggle answered $(toggle_answer) and not $(expected_toggle) within 10 s" >>"$reload_problems"
}

check_toggle() {
    local got
    got="$(toggle_answer)"
    [ "$got" = "$(expected_toggle)" ] || echo "after $1, /toggle answered $got and not $(expected_toggle)" >>"$reload_problems"
}

reload_step() {
    case $((reloads % 3)) in
    0)
        [ "$toggle" = on ] && toggle=off || toggle=on
        write_config "$toggle" "$out/config.json"
        kill -HUP "$gateway_pid"
        wait_for_toggle "SIGHUP reload $reloads"
        ;;
    1)
        [ "$toggle" = on ] && toggle=off || toggle=on
        write_config "$toggle" "$out/config.json.next"
        mv "$out/config.json.next" "$out/config.json"
        wait_for_toggle "rename reload $reloads"
        ;;
    2)
        local failed
        failed="$(count_lines '"message":"Config reload failed; the running config is kept"')"
        cp "$out/config.json" "$out/config.json.good"
        printf '{ "endpoints": [ not json\n' >"$out/config.json"
        wait_for_more '"message":"Config reload failed; the running config is kept"' "$failed" ||
            echo "bad file $reloads was not reported" >>"$reload_problems"
        check_toggle "bad file $reloads"
        sleep 5
        failed="$(count_lines '"message":"Config reload failed; the running config is kept"')"
        mv "$out/config.json.good" "$out/config.json"
        sleep 4.5
        check_toggle "restored file $reloads"
        [ "$(count_lines '"message":"Config reload failed; the running config is kept"')" -eq "$failed" ] ||
            echo "restored file $reloads was reported as a failure" >>"$reload_problems"
        ;;
    esac
    reloads=$((reloads + 1))
}

until_second() {
    local left=$(($1 - $(date +%s)))
    [ "$left" -le 0 ] || sleep "$left"
}

started="$(date +%s)"
k6 run --quiet --no-usage-report --no-color --summary-export "$out/k6-summary.json" \
    -e BASE="$gateway" -e DURATION="$duration" -e KEY="$key" scripts/k6/soak.js >"$out/k6.log" 2>&1 &
k6_pid="$!"
pids+=("$k6_pid")
end=$((started + duration))
while [ $(($(date +%s) + 40)) -le "$end" ]; do
    cycle="$(date +%s)"
    kill "$b_pid"
    wait "$b_pid" 2>/dev/null || true
    b_pid=""
    stops=$((stops + 1))
    until_second $((cycle + 10))
    start_b
    reload_step
    until_second $((cycle + 30))
    reload_step
    until_second $((cycle + 40))
done
k6_code=0
wait "$k6_pid" || k6_code=$?
finished="$(date +%s)"
[ "$k6_code" -eq 0 ] || fail "k6 ended with code $k6_code, see $out/k6.log"
sleep 5

answers="$(jq -r '.metrics | to_entries[] | select(.key | startswith("answers_")) | "\(.key) \(.value.count)"' "$out/k6-summary.json" | sort)"
unexpected="$(printf '%s\n' "$answers" | awk '$1 ~ /_other$/ && $2 > 0')"
[ -z "$unexpected" ] || fail "answers outside the expected set: $unexpected, see $out/k6.log"
if ! [ -d "/proc/$gateway_pid" ] || ! grep -q rapig "/proc/$gateway_pid/cmdline"; then
    fail "the gateway is not the process the script started"
fi
! grep -q panicked "$out/gateway.log" || fail "the gateway log holds panicked"
metrics_text="$(curl -fsS "http://127.0.0.1:$metrics_port/metrics")" || fail "the gateway did not answer /metrics"
flight="$(printf '%s\n' "$metrics_text" | awk '/^rapig_http_requests_in_flight\{/ && $NF != 0')"
[ -z "$flight" ] || fail "requests are still in flight: $flight"
clients="$(ss -Htn state established "( sport = :$listen_port )" | wc -l)"
[ "$clients" -eq 0 ] || fail "$clients client connections to the listen port are left"
for path in /steady /flapping; do
    got="$(curl -sk -o /dev/null -w '%{http_code}' --max-time 5 "$gateway$path")" || true
    [ "$got" = 200 ] || fail "$path answered $got after the load"
done
[ ! -s "$reload_problems" ] || fail "reloads: $(tr '\n' ';' <"$reload_problems")"

kill -TERM "$sampler_pid"
wait "$sampler_pid" || true
sampler_pid=""
verdict_code=0
verdict="$(scripts/check-samples.sh "$out/samples.csv")" || verdict_code=$?
echo "$verdict" >"$out/check-samples.txt"
[ "$verdict_code" -eq 0 ] || fail "check-samples.sh exited with $verdict_code: $verdict"

kill -TERM "$gateway_pid"
exited=false
for _ in $(seq 300); do
    if ! [ -d "/proc/$gateway_pid" ] || grep -q '^State:.*Z' "/proc/$gateway_pid/status" 2>/dev/null; then
        exited=true
        break
    fi
    sleep 0.1
done
[ "$exited" = true ] || fail "the gateway did not exit within 30 s of SIGTERM"
code=0
wait "$gateway_pid" || code=$?
[ "$code" -eq 0 ] || fail "the gateway exited with code $code after SIGTERM"

seconds=$((finished - started))
rustc_command=("${cargo[@]}")
rustc_command[0]=rustc
governor="$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo unknown)"
{
    echo "### Soak test run of $(date -u -d "@$started" +%Y-%m-%dT%H:%M:%SZ), $seconds seconds"
    echo
    echo "- Date (UTC): $(date -u -d "@$started" +%Y-%m-%d)"
    echo "- Commit: \`$commit\`"
    echo "- CPU: $(awk -F': ' '/^model name/ { print $2; exit }' /proc/cpuinfo), $(getconf _NPROCESSORS_ONLN) CPUs, no CPU pinning"
    echo "- Kernel: $(uname -r)"
    echo "- Frequency governor: $governor"
    echo "- rustc: $("${rustc_command[@]}" --version)"
    echo "- cargo: $("${cargo[@]}" --version)"
    echo "- k6: $(k6 version | head -n 1)"
    echo "- Build profile: release, \`--locked\`"
    echo "- Duration asked: $duration s; measured from the start to the end of the load: $seconds s"
    echo "- TLS: $tls"
    echo "- Mix, requests per second: steady 1000, auth 100 with the right secret and 10 with a wrong one, upload of 65536 bytes 50, download of 1048576 bytes 20, timeout 10, gone 10, limited 20, flapping 50, unmatched 5"
    echo "- Reloads made: $reloads (about one every 20 seconds: SIGHUP, rename and a file that does not load, in turn); upstream B stops of 10 s: $stops"
    echo
    echo "Config at the start (\`config-with-toggle.json\`; the reloads switch to \`config-without-toggle.json\` and back):"
    echo
    echo '```json'
    cat "$out/config-with-toggle.json"
    echo '```'
    echo
    echo "| Part and answer | Count |"
    echo "| --- | --- |"
    printf '%s\n' "$answers" | awk '{ sub(/^answers_/, "", $1); print "| `" $1 "` | " $2 " |" }'
    echo
    echo "First and last sample:"
    echo
    echo '```text'
    head -n 2 "$out/samples.csv"
    tail -n 1 "$out/samples.csv"
    echo '```'
    echo
    echo "\`scripts/check-samples.sh\`:"
    echo
    echo '```text'
    cat "$out/check-samples.txt"
    echo '```'
    echo
    echo "This run lasted $(awk -v s="$seconds" 'BEGIN { printf "%.1f", s / 60 }') minutes."
} >"$out/report.md"
echo "soak test passed, report written to $out/report.md"
