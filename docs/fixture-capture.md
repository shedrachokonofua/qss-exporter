# Fixture-capture runbook

`qss-exporter` was implemented without access to a live switch. The checked-in
fixtures are hand-authored and intentionally conservative. This runbook is the
operator procedure for replacing them with real QSS v2 payloads and gathering
the evidence for every row in [`calibration.md`](calibration.md).

## Prerequisites and safety

Install or provide `curl`, `jq`, `openssl`, and GNU `base64`. The capture host
must reach the switch on TCP/443, and the QSS account must be able to read all
probe-reachable endpoints. Use a private output directory: fixtures can contain
MAC addresses, serial numbers, VLAN IDs, LLDP identities, and syslog messages.
Never commit a real JWT or password.

The script reads these environment variables:

* `QSS_HOST` (default `192.168.2.221`)
* `QSS_USERNAME` (required)
* `QSS_PASSWORD` (required)
* `OUT` (default `tests/fixtures/live`)

Example:

```bash
export QSS_HOST=192.168.2.221
export QSS_USERNAME='read-only-user'
export QSS_PASSWORD='use-a-secret-store'
export OUT="$(mktemp -d)"
./scripts/capture-fixtures.sh
```

## What the script captures

The script is `set -euo pipefail` and performs the following operations:

1. Captures the switch certificate with `openssl s_client` into
   `$OUT/switch-ca.pem`. This is the CA file provenance used by
   `examples/qss-exporter.toml`.
2. Saves unauthenticated `/api/about` as `about.json`.
3. Logs in at `/api/v2/users/login` with the candidate padded standard-base64
   password encoding. It writes `login.raw.json` with `.result` replaced by
   `"REDACTED"`; the JWT is held only in the shell and is never written.
4. Captures each authenticated endpoint using the explicit mapping in
   `scripts/capture-fixtures.sh`:

   | Fixture | QSS path |
   |---|---|
   | `system_board.json` | `/api/v2/system/board` |
   | `system_info.json` | `/api/v2/system/info` |
   | `system_sensor.json` | `/api/v2/system/sensor` |
   | `ports_statistics.json` | `/api/v2/ports/statistics` |
   | `ports_status.json` | `/api/v2/ports/status` |
   | `ports_ddm.json` | `/api/v2/ports/ddm/status` |
   | `ports_cable.json` | `/api/v2/ports/cable/status` |
   | `ports_fec.json` | `/api/v2/ports/fec` |
   | `lacp_group.json` | `/api/v2/lacp/group/status` |
   | `lacp_info.json` | `/api/v2/lacp/info` |
   | `lldp_neighbors.json` | `/api/v2/lldp/neighbors/status` |
   | `mac_fdb.json` | `/api/v2/mac/fdb/status` |
   | `system_syslog.json` | `/api/v2/system/syslog` |

5. Waits 60 seconds and captures `ports_statistics.t+60.json` for counter
   evidence. It also probes `arp/table`, `arp/count`, and `system/uptime`,
   writing each response and a `.status` file containing the HTTP status.
   These are probe-to-ship candidates, not v1 collectors.
6. Calls `/api/v2/users/exit` and prints the private-data reminder.

The endpoint list above is intentionally duplicated from `src/api/endpoints.rs`;
if the table changes, update this runbook and the script together.

## Applying a sanitized capture

Inspect every response for credentials, JWTs, hostnames, MACs, serials, and
other estate identifiers. Keep the private originals out of Git. After
sanitizing the endpoint payloads:

```bash
cp "$OUT"/*.json tests/fixtures/
cargo test
```

Do not copy `login.raw.json` into the fixture directory unless it is the
redacted form. Run the focused collector tests first, then all repository gates.

## Calibration evidence map

Every calibration item is fed by a named capture output:

| Calibration item | Evidence files | What to settle |
|---:|---|---|
| **(1) Port counters gauge → `_total`** | `ports_statistics.json`, `ports_statistics.t+60.json`, plus a post-reboot/reset sample | Monotonicity, width, and reset behavior for Rx/Tx octets and errors. |
| **(2) FEC gauge → `_total`** | `ports_fec.json`, a later traffic sample, plus a post-reboot/reset sample | Whether corrected/uncorrected values are cumulative counters. |
| **(3) DDM `_raw` → unit suffix** | `ports_ddm.json` and a vendor transceiver readout or QSS UI comparison | Unit and scale for temperature, Vcc, TxBias, TxPower, and RxPower. |
| **(4) Port speed metric** | `ports_status.json` | Field name, negotiated-vs-capability meaning, enum/number form, and unit. |
| **(5) Guessed schemas → exact structs** | `ports_status.json`, `ports_cable.json`, `ports_fec.json`, `lacp_group.json`, `lacp_info.json`, `lldp_neighbors.json`, `mac_fdb.json`, and `system_syslog.json` | Top-level/container shape, exact field names, nullability, enums, and units. |
| **(6) Auth body codes, base64 variant, JWT lifetime** | `login.raw.json`, an expired-session/auth-error trace, and the session timing observed during capture | QSS body error code(s), password encoding variant, and session lifetime/refresh boundary. |

Open `docs/calibration.md` and perform the six flips only when the evidence is
complete. The ARP/uptime probes and envelope behavior are recorded for future
work, but are not part of these six Phase 8 flips.
