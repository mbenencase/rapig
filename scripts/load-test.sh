#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export LC_ALL=C

duration=30
rate=5000
body_rate=200
out=""
users=64
warmup=5
port_base="${LOAD_PORT_BASE:-18080}"
gateway_cpus="${GATEWAY_CPUS:-0-7}"
upstream_cpus="${UPSTREAM_CPUS:-8-11}"
loadgen_cpus="${LOADGEN_CPUS:-12-19}"
read -r -a cargo <<<"${RAPIG_CARGO:-cargo}"

unusable() {
    echo "load test: $*" >&2
    exit 2
}

fail() {
    echo "load test failed: $*" >&2
    exit 1
}

while [ "$#" -gt 0 ]; do
    [ "$#" -ge 2 ] || unusable "$1 needs a value or is unknown"
    case "$1" in
    --duration) duration="$2" ;;
    --rate) rate="$2" ;;
    --body-rate) body_rate="$2" ;;
    --out) out="$2" ;;
    *) unusable "unknown argument $1" ;;
    esac
    shift 2
done
for value in "$duration" "$rate" "$body_rate" "$port_base"; do
    [[ "$value" =~ ^[1-9][0-9]*$ ]] || unusable "'$value' is not a positive whole number"
done
for tool in k6 taskset curl jq git ss awk; do
    command -v "$tool" >/dev/null 2>&1 || unusable "$tool is missing"
done

expand() {
    local part parts
    IFS=',' read -r -a parts <<<"$1"
    for part in "${parts[@]}"; do
        if [[ "$part" =~ ^([0-9]+)-([0-9]+)$ ]] && [ "${BASH_REMATCH[1]}" -le "${BASH_REMATCH[2]}" ]; then
            seq "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"
        elif [[ "$part" =~ ^[0-9]+$ ]]; then
            echo "$part"
        else
            return 1
        fi
    done
}

cpus="$(getconf _NPROCESSORS_ONLN)"
named=""
for list in "$gateway_cpus" "$upstream_cpus" "$loadgen_cpus"; do
    expanded="$(expand "$list")" || unusable "'$list' is not a CPU list"
    while read -r cpu; do
        [ "$cpu" -lt "$cpus" ] || unusable "CPU $cpu is named but this machine has $cpus CPUs"
    done <<<"$expanded"
    named="$named$expanded"$'\n'
done
shared="$(printf '%s' "$named" | sort -n | uniq -d | tr '\n' ' ')"
[ -z "$shared" ] || unusable "the CPU lists share CPU $shared"

up_port="$port_base"
main_port=$((port_base + 1))
warn_port=$((port_base + 2))
tls_port=$((port_base + 3))
ports=("$up_port" "$main_port" "$warn_port" "$tls_port")
for port in "$main_port" "$warn_port" "$tls_port"; do
    ports+=($((port + 10)))
done
for port in "${ports[@]}"; do
    [ -z "$(ss -Htln "sport = :$port")" ] || unusable "port $port is already in use"
done

dirty="$(git status --porcelain)"
if [ -n "$dirty" ]; then
    echo "load test: the tree has uncommitted changes, so a report could not name the code that ran:" >&2
    echo "$dirty" >&2
    exit 1
fi
commit="$(git rev-parse --short HEAD)"

[ -n "$out" ] || out="target/battle/load-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$out/configs" "$out/k6"

pids=()
cleanup() {
    local pid
    for pid in "${pids[@]}"; do
        kill "$pid" 2>/dev/null || true
    done
    for pid in "${pids[@]}"; do
        wait "$pid" 2>/dev/null || true
    done
}
trap cleanup EXIT
trap 'exit 130' INT TERM

"${cargo[@]}" build --release --locked
"${cargo[@]}" build --release --locked --example bench_upstream

up="http://127.0.0.1:$up_port"
cat >"$out/configs/gateway.json" <<EOF
{ "max_body_bytes": 2097152, "endpoints": [
    { "base": "$up", "path": "/plain" },
    { "base": "$up", "path": "/guarded",
      "auth": { "header_name": "x-bench-key", "expected_value": "bench-key-for-tests-only" },
      "rate_limit": { "requests": 1000000, "per_seconds": 1 },
      "max_concurrent_requests": 100000 },
    { "base": "$up/bytes", "path": "/download", "strip_prefix": true },
    { "base": "$up", "path": "/upload" }
] }
EOF
gateway_args=(--config "$out/configs/gateway.json")
main_args=(--listen-addr "127.0.0.1:$main_port" --metrics-addr "127.0.0.1:$((main_port + 10))")
warn_args=(--listen-addr "127.0.0.1:$warn_port" --metrics-addr "127.0.0.1:$((warn_port + 10))" --log-level warn)
tls_args=(--listen-addr "127.0.0.1:$tls_port" --metrics-addr "127.0.0.1:$((tls_port + 10))"
    --tls-cert tests/fixtures/tls-cert.pem --tls-key tests/fixtures/tls-key.pem)
printf 'main: %s\nwarn: %s\ntls: %s\n' "${main_args[*]}" "${warn_args[*]}" "${tls_args[*]}" >"$out/configs/gateway-flags.txt"

taskset -c "$upstream_cpus" target/release/examples/bench_upstream "127.0.0.1:$up_port" >/dev/null 2>&1 &
pids+=("$!")
declare -A gateway_pid
for name in main warn tls; do
    flags="${name}_args[@]"
    taskset -c "$gateway_cpus" target/release/rapig "${gateway_args[@]}" "${!flags}" >/dev/null 2>&1 &
    pids+=("$!")
    gateway_pid[$name]="$!"
done

ready() {
    for _ in $(seq 100); do
        if curl -fsk -o /dev/null "$1"; then
            return 0
        fi
        sleep 0.1
    done
    fail "$1 did not answer within 10 s"
}
ready "$up/"
ready "http://127.0.0.1:$main_port/healthz"
ready "http://127.0.0.1:$warn_port/healthz"
ready "https://127.0.0.1:$tls_port/healthz"

results="$out/results.tsv"
: >"$results"
declare -A sent=([main]=0 [warn]=0 [tls]=0)

run_row() {
    local row="$1" gateway="$2" url="$3" method="$4" body="$5" header="$6" row_rate="$7" godebug="$8"
    local open_users=1000
    [ "$row_rate" = "$rate" ] || open_users=100
    local mode summary pid count measured failed check_fails dropped
    local header_name="" header_value=""
    if [ -n "$header" ]; then
        header_name="${header%%:*}"
        header_value="${header#*:}"
    fi
    for mode in closed open; do
        summary="$out/k6/$row-$mode.json"
        echo "load test: $row, $mode loop, $warmup s of warm-up and $duration s measured" >&2
        env GODEBUG="$godebug" taskset -c "$loadgen_cpus" k6 run --quiet --no-usage-report --no-color \
            --summary-trend-stats 'med,p(90),p(99),p(99.9),max' --summary-export "$summary" \
            -e URL="$url" -e METHOD="$method" -e BODY_BYTES="$body" \
            -e HEADER_NAME="$header_name" -e HEADER_VALUE="$header_value" \
            -e MODE="$mode" -e USERS="$users" -e RATE="$row_rate" -e OPEN_USERS="$open_users" -e WARMUP="$warmup" -e DURATION="$duration" \
            scripts/k6/load.js >"$out/k6/$row-$mode.log" 2>&1 &
        pid="$!"
        pids+=("$pid")
        wait "$pid" || fail "$row, $mode loop: k6 ended with an error, see $out/k6/$row-$mode.log"
        count="$(jq '.metrics.http_reqs.count // 0' "$summary")"
        measured="$(jq '.metrics["http_reqs{phase:measured}"].count // 0' "$summary")"
        failed="$(jq '.metrics.http_req_failed.passes // 0' "$summary")"
        check_fails="$(jq '.metrics.checks.fails // 0' "$summary")"
        dropped="$(jq '.metrics.dropped_iterations.count // 0' "$summary")"
        [ "$measured" -gt 0 ] || fail "$row, $mode loop: no request was measured"
        [ "$failed" -eq 0 ] || fail "$row, $mode loop: $failed requests failed"
        [ "$check_fails" -eq 0 ] || fail "$row, $mode loop: $check_fails answers were not 200"
        [ "$dropped" -eq 0 ] || fail "$row, $mode loop: $dropped iterations were dropped, the rate $row_rate per second was not held"
        if [ -n "$gateway" ]; then
            sent[$gateway]=$((sent[$gateway] + count))
        fi
        jq -r --arg row "$row" --arg mode "$mode" --argjson seconds "$duration" \
            '.metrics["http_req_duration{phase:measured}"] as $d |
             [$row, $mode, .metrics["http_reqs{phase:measured}"].count / $seconds,
              $d.med, $d["p(90)"], $d["p(99)"], $d["p(99.9)"], $d.max] | @tsv' \
            "$summary" >>"$results"
    done
}

gw="http://127.0.0.1:$main_port"
run_row baseline "" "$up/plain" GET 0 "" "$rate" ""
run_row plain main "$gw/plain" GET 0 "" "$rate" ""
run_row plain-warn warn "http://127.0.0.1:$warn_port/plain" GET 0 "" "$rate" ""
run_row guarded main "$gw/guarded" GET 0 "x-bench-key:bench-key-for-tests-only" "$rate" ""
run_row tls-h1 tls "https://127.0.0.1:$tls_port/plain" GET 0 "" "$rate" "http2client=0"
run_row tls-h2 tls "https://127.0.0.1:$tls_port/plain" GET 0 "" "$rate" ""
run_row baseline-download "" "$up/bytes/1048576" GET 0 "" "$body_rate" ""
run_row download main "$gw/download/1048576" GET 0 "" "$body_rate" ""
run_row baseline-upload "" "$up/upload" POST 1048576 "" "$body_rate" ""
run_row upload main "$gw/upload" POST 1048576 "" "$body_rate" ""

for name in main warn tls; do
    metrics="$out/metrics-$name.txt"
    curl -fsS "http://127.0.0.1:$((${name}_port + 10))/metrics" >"$metrics" ||
        fail "the $name gateway did not answer /metrics"
    problem="$(awk -v sent="${sent[$name]}" '
        /^rapig_http_requests_in_flight\{/ && $NF != 0 { print "in flight is not 0: " $0 }
        /^rapig_upstream_errors_total\{/ { print "upstream error: " $0 }
        /^rapig_http_requests_total\{/ {
            if ($0 !~ /status="200"/) { print "status other than 200: " $0 }
            else { ok += $NF }
        }
        END { if (ok + 0 < sent + 0) print "the gateway counted " ok + 0 " answers 200 for " sent " requests" }
    ' "$metrics")"
    [ -z "$problem" ] || fail "$name gateway: $problem"
done
for name in main warn tls; do
    pid="${gateway_pid[$name]}"
    kill -TERM "$pid"
    code=0
    wait "$pid" || code=$?
    [ "$code" -eq 0 ] || fail "the $name gateway exited with code $code after SIGTERM"
done

closed_of() {
    awk -F '\t' -v row="$1" '$1 == row && $2 == "closed" { print $3 }' "$results"
}
for pair in baseline:plain baseline-download:download baseline-upload:upload; do
    base="${pair%%:*}"
    row="${pair#*:}"
    awk -v a="$(closed_of "$base")" -v b="$(closed_of "$row")" 'BEGIN { exit !(a > b) }' ||
        fail "the closed loop of $base ($(closed_of "$base") per second) is not above $row ($(closed_of "$row") per second), so the upstream or the load generator set the number"
done

table="$(awk -F '\t' '
    function sig(x,   a, l, d, r, v, s, places, format) {
        if (x == 0) return "0"
        a = x < 0 ? -x : x
        l = log(a) / log(10)
        d = int(l)
        if (d > l) d--
        r = 10 ^ (d - 2)
        v = int(a / r + 0.5) * r
        if (v >= 10 ^ (d + 1)) { d++; r = 10 ^ (d - 2); v = int(a / r + 0.5) * r }
        places = 2 - d
        if (places < 0) places = 0
        format = "%." places "f"
        s = sprintf(format, v)
        return (x < 0 ? "-" : "") s
    }
    $2 == "closed" { closed[$1] = $3 }
    $2 == "open" { held[$1] = $3; med[$1] = $4; p90[$1] = $5; p99[$1] = $6; p999[$1] = $7; max[$1] = $8; order[++n] = $1 }
    END {
        base["plain"] = "baseline"; base["plain-warn"] = "baseline"; base["guarded"] = "baseline"
        base["tls-h1"] = "baseline"; base["tls-h2"] = "baseline"
        base["download"] = "baseline-download"; base["upload"] = "baseline-upload"
        print "| Row | Closed loop requests per second | Ratio to its baseline | Open loop requests per second held | med ms | p(90) ms | p(99) ms | p(99.9) ms | max ms | med minus its baseline ms | p(99) minus its baseline ms |"
        print "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"
        for (i = 1; i <= n; i++) {
            row = order[i]
            ratio = "-"; dmed = "-"; dp99 = "-"
            if (row in base) {
                b = base[row]
                ratio = sig(closed[row] / closed[b]); dmed = sig(med[row] - med[b]); dp99 = sig(p99[row] - p99[b])
            }
            printf "| `%s` | %s | %s | %s | %s | %s | %s | %s | %s | %s | %s |\n", row, sig(closed[row]), ratio,
                sig(held[row]), sig(med[row]), sig(p90[row]), sig(p99[row]), sig(p999[row]), sig(max[row]), dmed, dp99
        }
    }
' "$results")"

rustc_command=("${cargo[@]}")
rustc_command[0]=rustc
governor="$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo unknown)"
{
    echo "### Load test run of $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo
    echo "- Date (UTC): $(date -u +%Y-%m-%d)"
    echo "- Commit: \`$commit\`"
    echo "- CPU: $(awk -F': ' '/^model name/ { print $2; exit }' /proc/cpuinfo), $cpus CPUs"
    echo "- CPU lists: gateway \`$gateway_cpus\`, upstream \`$upstream_cpus\`, load generator \`$loadgen_cpus\`"
    echo "- Kernel: $(uname -r)"
    echo "- Frequency governor: $governor"
    echo "- rustc: $("${rustc_command[@]}" --version)"
    echo "- cargo: $("${cargo[@]}" --version)"
    echo "- k6: $(k6 version | head -n 1)"
    echo "- Build profile: release, \`--locked\`"
    echo "- Duration: $duration s per run after a warm-up of $warmup s that is not recorded"
    echo "- Closed loop: $users virtual users; open loop: 1000 pre-allocated virtual users for the small request, 100 for the bodies"
    echo "- Open loop rate: $rate per second for the small request, $body_rate per second for the 1048576 byte bodies"
    echo
    echo "Config of the gateways (\`configs/gateway.json\`):"
    echo
    echo '```json'
    cat "$out/configs/gateway.json"
    echo '```'
    echo
    echo "Flags of the three gateway processes:"
    echo
    echo '```text'
    cat "$out/configs/gateway-flags.txt"
    echo '```'
    echo
    echo "$table"
    echo
    echo "The load generator, the gateway and the upstream ran on one machine."
} >"$out/report.md"
echo "load test passed, report written to $out/report.md"
