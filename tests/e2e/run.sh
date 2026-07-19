#!/usr/bin/env bash
#
# Build the e2e image and run the scenarios. From the repo root:
#
#   ./tests/e2e/run.sh
#
# Exits with the container's exit code, so CI fails iff a scenario failed.

set -euo pipefail

# Resolve the repo root from this script's location, so it runs from anywhere.
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$here/../.." && pwd)
cd "$root"

image=quant-e2e

echo "==> building $image (first build compiles all deps; later builds are cached)"
docker build -f tests/e2e/Dockerfile -t "$image" .

echo "==> running end-to-end scenarios"
docker run --rm "$image"
