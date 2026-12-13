#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

if [ "$#" -ne 1 ] || [ ! -r "$1" ] || [ ! -f "$1" ]; then
    echo "check samples: usage: scripts/check-samples.sh <readable samples.csv>" >&2
    exit 2
fi
file="$1"
samples=$(($(wc -l <"$file") - 1))
if [ "$samples" -lt 10 ]; then
    echo "check samples: $file holds $samples samples, at least 10 are needed" >&2
    exit 2
fi
fifth=$((samples / 5))

median() {
    sort -n | awk '{ value[NR] = $1 } END { if (NR % 2) print value[(NR + 1) / 2]; else print (value[NR / 2] + value[NR / 2 + 1]) / 2 }'
}

grown=""
for column in rss_kb:2 fds:3 threads:4; do
    name="${column%%:*}"
    index="${column#*:}"
    if awk -F ',' -v index_="$index" 'NR > 1 && $index_ == "NA" { found = 1 } END { exit !found }' "$file"; then
        echo "$name: skipped, it holds NA"
        continue
    fi
    second="$(awk -F ',' -v index_="$index" -v from=$((fifth + 2)) -v to=$((2 * fifth + 1)) 'NR >= from && NR <= to { print $index_ }' "$file" | median)"
    last="$(awk -F ',' -v index_="$index" -v from=$((samples - fifth + 2)) 'NR >= from { print $index_ }' "$file" | median)"
    echo "$name: median of the second fifth $second, median of the last fifth $last"
    if awk -v name="$name" -v a="$second" -v b="$last" 'BEGIN {
        growth = b - a
        if (name == "rss_kb") { bound = a * 0.10; if (bound < 4096) bound = 4096 }
        else if (name == "fds") bound = 8
        else bound = 2
        exit !(growth > bound)
    }'; then
        grown="$grown $name"
    fi
done
if [ -n "$grown" ]; then
    echo "check samples: growth in$grown"
    exit 1
fi
echo "check samples: no growth"
