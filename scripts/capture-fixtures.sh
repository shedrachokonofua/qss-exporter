#!/usr/bin/env bash
# Capture live fixtures from a QNAP QSS switch for later calibration.
# Usage: QSS_HOST=192.168.2.221 QSS_USERNAME=admin QSS_PASSWORD=secret \
#        [OUT=tests/fixtures/live] ./scripts/capture-fixtures.sh
set -euo pipefail

HOST="${QSS_HOST:-192.168.2.221}"
USER="${QSS_USERNAME:-}"
PASS="${QSS_PASSWORD:-}"
OUT="${OUT:-tests/fixtures/live}"

if [[ -z "$USER" || -z "$PASS" ]]; then
  echo "Set QSS_USERNAME and QSS_PASSWORD" >&2
  exit 1
fi

mkdir -p "$OUT"

echo "==> Capturing device certificate to $OUT/switch-ca.pem"
openssl s_client -connect "$HOST:443" -showcerts </dev/null 2>/dev/null | openssl x509 > "$OUT/switch-ca.pem"

echo "==> Capturing /api/about"
curl -sk "https://$HOST/api/about" > "$OUT/about.json"

echo "==> Logging in"
ENCODED_PASS="$(printf '%s' "$PASS" | base64 -w0)"
JWT_RESPONSE="$(curl -sk -X POST -H 'Content-Type: application/json' \
  -d "{\"username\":\"$USER\",\"password\":\"$ENCODED_PASS\"}" \
  "https://$HOST/api/v2/users/login")"
JWT="$(echo "$JWT_RESPONSE" | jq -r '.result')"

if [[ -z "$JWT" || "$JWT" == "null" ]]; then
  echo "Login failed: $JWT_RESPONSE" >&2
  exit 1
fi

# Save a sanitized login response for reference (token redacted).
echo "$JWT_RESPONSE" | jq '.result = "REDACTED"' > "$OUT/login.raw.json"

# Explicit fixture-name -> API path mapping. This must stay in sync with
# src/api/endpoints.rs; do not derive paths from fixture names.
declare -A PATHS=(
  [system_board]="/api/v2/system/board"
  [system_info]="/api/v2/system/info"
  [system_sensor]="/api/v2/system/sensor"
  [ports_statistics]="/api/v2/ports/statistics"
  [ports_status]="/api/v2/ports/status"
  [ports_ddm]="/api/v2/ports/ddm/status"
  [ports_cable]="/api/v2/ports/cable/status"
  [ports_fec]="/api/v2/ports/fec"
  [lacp_group]="/api/v2/lacp/group/status"
  [lacp_info]="/api/v2/lacp/info"
  [lldp_neighbors]="/api/v2/lldp/neighbors/status"
  [mac_fdb]="/api/v2/mac/fdb/status"
  [system_syslog]="/api/v2/system/syslog"
)

echo "==> Capturing authed endpoints"
for name in "${!PATHS[@]}"; do
  echo "    $name"
  curl -sk -H "Authorization: Bearer $JWT" "https://$HOST${PATHS[$name]}" > "$OUT/$name.json" || {
    echo "WARN: failed to capture $name" >&2
  }
done

echo "==> Calibration extras"
# Second statistics sample for counter monotonicity checks (wait 60 s first).
echo "    waiting 60 s for t+60 sample..."
sleep 60
curl -sk -H "Authorization: Bearer $JWT" "https://$HOST/api/v2/ports/statistics" > "$OUT/ports_statistics.t+60.json" || true

# Probe-to-ship candidates (status prefix comment indicates HTTP status).
# Paths contain slashes, so create the required directories first.
for path in arp/table arp/count system/uptime; do
  dir="$OUT/$(dirname "$path")"
  mkdir -p "$dir"
  status="$(curl -sk -o "$OUT/$path.json" -w "%{http_code}" -H "Authorization: Bearer $JWT" "https://$HOST/api/v2/$path")"
  echo "// HTTP $status" > "$OUT/$path.status"
done

echo "==> Logging out"
curl -sk -X POST -H "Authorization: Bearer $JWT" "https://$HOST/api/v2/users/exit" || true

cat <<EOF

Captured fixtures in $OUT.
These files may contain MAC addresses, serial numbers, and other sensitive data.
Keep the directory private or sanitize before committing.
Next steps:
  1. Copy $OUT/*.json over tests/fixtures/*.json
  2. Run cargo test
  3. Work through docs/calibration.md
EOF
