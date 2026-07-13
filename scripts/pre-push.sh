#!/usr/bin/env bash
# Local gate: format, clippy, and test must pass before push.
# Used by .githooks/pre-push. Skip with SKIP_PREPUSH=1.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if [[ "${SKIP_PREPUSH:-}" == "1" ]]; then
  echo "SKIP_PREPUSH=1 — skipping pre-push checks" >&2
  exit 0
fi

# If the Cargo project has not been scaffolded yet, there is nothing to check.
if [[ ! -f Cargo.toml ]]; then
  echo "Cargo.toml not found — skipping pre-push cargo checks" >&2
  exit 0
fi

# Re-enter once under the flake shell so cargo/clippy/rustfmt share one env.
if [[ -z "${IN_NIX_SHELL:-}" && -f flake.nix ]] && command -v nix >/dev/null 2>&1; then
  exec nix develop -c "$ROOT/scripts/pre-push.sh" "$@"
fi

echo "==> cargo fmt --check"
cargo fmt --check

echo "==> cargo clippy --all-targets --all-features -- -D warnings"
cargo clippy --all-targets --all-features -- -D warnings

echo "==> cargo test --all-features"
cargo test --all-features

echo "pre-push checks passed."
