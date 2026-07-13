# Device calibration flips

The implementation is deliberately device-blind. The hand-authored fixtures
exercise the parser and preserve the conservative metric form; real captures
supply the evidence needed to change a metric or schema. Each flip is isolated
to the named collector. Do not make a flip from a single sample or from a
plausible value alone.

| # | Deferred item | Evidence required from `scripts/capture-fixtures.sh` | Exact code change after evidence |
|---:|---|---|---|
| 1 | Port statistics gauge → counter (`_total`) | Compare `ports_statistics.json` with `ports_statistics.t+60.json` for every populated port. Values must be monotonic across the interval, and a post-reboot/reset sample must demonstrate the reset boundary (no wrap or signed interpretation). | In `collectors/port_stats.rs`, register `qss_port_receive_bytes_total`, `qss_port_transmit_bytes_total`, `qss_port_receive_errors_total`, and `qss_port_fcs_errors_total` as Prometheus counters. Update help text and dashboards to use `rate()`; retain the same bounded `port`/`kind` labels. |
| 2 | FEC gauge → counter (`_total`) | Compare `ports_fec.json` with a second capture after traffic has run and include a reboot/reset sample. Confirm corrected and uncorrected values are monotonic counters rather than instantaneous or reset-per-read values. | In `collectors/fec.rs`, change `qss_port_fec_corrected` and `qss_port_fec_uncorrected` to counters (therefore `_total` in exposition), update help text, and preserve `port`/`kind` labels. |
| 3 | DDM `_raw` → unit suffix | Compare one transceiver's `ports_ddm.json` values against the module vendor's DDM readout or the QSS UI, including scale (for example mA vs A and mW vs W, or dBm). Repeat for at least one other module if available. | In `collectors/ddm.rs`, rename the affected `_raw` families and apply the verified scale (for example TxBias mA → `_amperes` divided by 1000, optical power mW → `_watts`, or a verified dBm name). Update `docs/metrics.md` and dashboards with the evidence. |
| 4 | Port speed metric | `ports_status.json` must show a stable field for negotiated/link speed, and the capture must establish whether it is capability or negotiated state and its unit (numeric Mbps, Gbps, or a bounded enum). | In `collectors/port_status.rs`, replace the candidate-list extraction with the verified field and add one bounded `qss_port_speed` gauge (or an explicitly unit-suffixed equivalent) with `port`/`kind` labels. Document absence when a port is down and add a metrics golden test. |
| 5 | Guessed schemas → exact structs | Capture and inspect `ports_status.json`, `ports_cable.json`, `ports_fec.json`, `lacp_group.json`, `lacp_info.json`, `lldp_neighbors.json`, `mac_fdb.json`, and `system_syslog.json`. Confirm the top-level container, key/val structure, field names, nullability, enum spellings, and units; malformed rows must remain observable. | In each affected collector, replace candidate-list `field()`/lenient coercions with typed serde structs matching the real payload. Keep the shape gate for incompatible firmware, update fixtures and parser tests, and remove only candidates disproven by captures. Syslog follows the same process when Phase 9 is enabled. |
| 6 | Auth body codes, base64 variant, and JWT lifetime | Keep `login.raw.json`/a sanitized auth trace and exercise an expired-session response. Establish the exact QSS auth-error body code(s) in addition to HTTP 401/403, whether login requires standard padded base64 or another alphabet/padding rule, and the observed JWT lifetime/refresh boundary. Never retain a real token in the repository. | In `api/client.rs`, update the isolated `AUTH_BODY_CODES` constant; in `api/session.rs`, change only the isolated `encode_password` engine if evidence requires it. Keep one reactive relogin per request, then classify the second failure as `auth`; if lifetime is known, add only the documented refresh behavior and tests. |

## Operating procedure

1. Run `scripts/capture-fixtures.sh` into a private directory (see
   [`fixture-capture.md`](fixture-capture.md)).
2. Compare each real payload with its hand-authored fixture and preserve a
   sanitized copy for tests; remove credentials, JWTs, and sensitive identity
   data before committing anything.
3. Make one flip at a time, update the corresponding parser/golden test and
   this table's evidence note, then run the focused collector tests followed by
   the repository gates.
4. Treat values, units, and guessed field names as untrusted until the listed
   evidence is complete. The exporter is useful before calibration, but rates
   and physical units are not production assertions while their row remains
   unresolved.
