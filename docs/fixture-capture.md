# Fixture capture runbook

The exporter is developed without access to a live QNAP QSW switch. All parsing
is written against hand-authored fixtures under `tests/fixtures/`. When a device
is available, replace them with real captures and use the resulting data to flip
the deferred items in `docs/calibration.md`.

## Prerequisites

- `curl`
- `jq`
- `openssl`
- `base64`
- Network reachability to the switch on TCP/443
- A switch user with read access to all probe-reachable endpoints
  (`docs/metrics.md` lists the endpoints used)

## Capture

```bash
export QSS_HOST=192.168.2.221
export QSS_USERNAME=admin
export QSS_PASSWORD='your-password'
export OUT=tests/fixtures/live
./scripts/capture-fixtures.sh
```

The script performs the following steps:

1. Captures the device TLS certificate to `$OUT/switch-ca.pem`.
2. Saves `/api/about` to `$OUT/about.json`.
3. Logs in via `/api/v2/users/login` and stores the sanitized response in
   `$OUT/login.raw.json` (the JWT is replaced with `"REDACTED"`).
4. Captures every authed endpoint in the compiled endpoint table:
   `system_board`, `system_info`, `system_sensor`, `ports_statistics`,
   `ports_status`, `ports_ddm`, `ports_cable`, `ports_fec`, `lacp_group`,
   `lacp_info`, `lldp_neighbors`, `mac_fdb`, `system_syslog`.
5. Writes calibration extras:
   - `ports_statistics.t+60.json`: a second sample 60 s later for counter
     monotonicity checks.
   - `arp/table`, `arp/count`, `system/uptime`: probe candidates with a
     `.status` file recording the HTTP status (these endpoints are not yet
     wired).
6. Calls `/api/v2/users/exit`.

## Applying fixtures

```bash
cp "$OUT"/*.json tests/fixtures/
cargo test
```

## Calibration

After capture, open `docs/calibration.md` and work through each item. The
following table maps capture outputs to calibration items:

| Captured file | Settles | Calibration item in docs/calibration.md |
|---|---|---|
| `ports_statistics.json` + `ports_statistics.t+60.json` | Counter monotonicity | (1) port counters gauge→`_total` counter |
| `ports_fec.json` | FEC monotonicity | (2) FEC gauge→`_total` counter |
| `ports_ddm.json` | Unit confirmation | (3) DDM `_raw`→unit suffix |
| `ports_status.json` | Speed field presence | (4) port speed metric |
| `ports_status.json`, `ports_cable.json`, `ports_fec.json`, `lacp_group.json`, `lacp_info.json`, `lldp_neighbors.json`, `mac_fdb.json`, `system_syslog.json` | Exact schema vs guesses | (5) guessed schemas→exact structs |
| `login.raw.json` | `AUTH_BODY_CODES`/base64/JWT lifetime | (6) auth calibration |

## Security note

Captured fixtures may contain MAC addresses, serial numbers, VLAN IDs, neighbor
identities, and log messages. Keep the capture directory private or sanitize it
before committing. Never commit `login.raw.json` with a real JWT.
