#!/usr/bin/env bash
# Point this clone at the committed hooks under .githooks/
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
git config core.hooksPath .githooks
echo "core.hooksPath=$(git config --get core.hooksPath)"
