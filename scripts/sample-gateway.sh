#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

pid=""
container=""
metrics=""
listen_port=""
upstream_ports=""
interval=10
out=""

unusable() {
    echo "sample gateway: $*" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    [ "$#" -ge 2 ] || unusable "$1 needs a value or is unknown"
    case "$1" in
    --pid) pid="$2" ;;
    --container) container="$2" ;;
    --metrics) metrics="$2" ;;
    --listen-port) listen_port="$2" ;;
    --upstream-ports) upstream_ports="$2" ;;
    --interval) interval="$2" ;;
    --out) out="$2" ;;
    *) unusable "unknown argument $1" ;;
    esac
    shift 2
done
[ -n "$pid" ] || [ -n "$container" ] || unusable "--pid or --container is needed"
[ -z "$pid" ] || [ -z "$container" ] || unusable "--pid and --container cannot both be given"
[ -n "$metrics" ] || unusable "--metrics is needed"
[ -n "$out" ] || unusable "--out is needed"
[[ "$listen_port" =~ ^[0-9]+$ ]] || unusable "--listen-port needs a port"
[[ "$interval" =~ ^[1-9][0-9]*$ ]] || unusable "--interval needs a positive whole number"
[[ "$upstream_ports" =~ ^([0-9]+(,[0-9]+)*)?$ ]] || unusable "--upstream-ports needs a comma separated list of ports"
if [ -n "$container" ]; then
    pid="$(docker inspect --format '{{.State.Pid}}' "$container" 2>/dev/null)" || unusable "no container $container"
fi
[[ "$pid" =~ ^[1-9][0-9]*$ ]] || unusable "'$pid' is not a process ID"

sleeper=""
trap 'if [ -n "$sleeper" ]; then kill "$sleeper" 2>/dev/null || true; fi; exit 0' INT TERM

if [ ! -s "$out" ]; then
    echo "time_s,rss_kb,fds,threads,client_conns,upstream_conns,in_flight,requests_total,responses_5xx,upstream_errors" >"$out"
fi

status_field() {
    awk -v name="$1:" '$1 == name { print $2; found = 1 } END { if (!found) print "NA" }' "/proc/$pid/status" 2>/dev/null || echo NA
}

connections() {
    local filter="$1"
    if [ -z "$container" ]; then
        ss -Htn state established "$filter" 2>/dev/null | wc -l || echo NA
    else
        echo NA
    fi
}

container_connections() {
    local side="$1" ports="$2"
    cat "/proc/$pid/net/tcp" "/proc/$pid/net/tcp6" 2>/dev/null | awk -v side="$side" -v ports="$ports" '
        BEGIN { n = split(ports, list, ","); for (i = 1; i <= n; i++) wanted[sprintf(":%04X", list[i])] = 1 }
        NR > 0 && $4 == "01" {
            field = side == "local" ? $2 : $3
            if (substr(field, length(field) - 4) in wanted) count++
        }
        END { print count + 0 }
    ' || echo NA
}

started="$(date +%s)"
while kill -0 "$pid" 2>/dev/null || [ -d "/proc/$pid" ]; do
    rss="$(status_field VmRSS)"
    threads="$(status_field Threads)"
    if [ -r "/proc/$pid/fd" ] && [ -x "/proc/$pid/fd" ]; then
        fds="$(find "/proc/$pid/fd" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l)"
    else
        fds=NA
    fi
    if [ -n "$container" ]; then
        clients="$(container_connections local "$listen_port")"
        upstreams=NA
        [ -z "$upstream_ports" ] || upstreams="$(container_connections remote "$upstream_ports")"
    else
        clients="$(connections "( sport = :$listen_port )")"
        upstreams=NA
        if [ -n "$upstream_ports" ]; then
            filter=""
            IFS=',' read -r -a ports <<<"$upstream_ports"
            for port in "${ports[@]}"; do
                filter="$filter${filter:+ or }dport = :$port"
            done
            upstreams="$(connections "( $filter )")"
        fi
    fi
    counts="$(curl -fsS --max-time 5 "$metrics" 2>/dev/null | awk '
        /^rapig_http_requests_in_flight\{/ { flight += $NF }
        /^rapig_http_requests_total\{/ { total += $NF; if ($0 ~ /status="5/) errors5 += $NF }
        /^rapig_upstream_errors_total\{/ { upstream += $NF }
        END { if (NR > 0) printf "%d,%d,%d,%d\n", flight, total, errors5, upstream }
    ')" || counts=""
    [ -n "$counts" ] || counts="NA,NA,NA,NA"
    if ! [ -d "/proc/$pid" ]; then
        exit 0
    fi
    echo "$(($(date +%s) - started)),$rss,$fds,$threads,$clients,$upstreams,$counts" >>"$out"
    sleep "$interval" &
    sleeper="$!"
    wait "$sleeper" || true
    sleeper=""
done
exit 0
