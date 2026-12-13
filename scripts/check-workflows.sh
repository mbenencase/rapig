#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

if command -v actionlint >/dev/null 2>&1; then
    exec actionlint .github/workflows/*.yml
fi
exec docker run --rm --volume "$root:/repo" --workdir /repo rhysd/actionlint:1.7.12 .github/workflows/*.yml
