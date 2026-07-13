# Prometheus metrics

`qss-exporter` exposes Prometheus text format at `/metrics`. Metrics are
snapshot-backed: a collector fetches and parses its endpoint on its own
schedule, and the renderer never performs network I/O. Unless noted otherwise,
a domain renderer uses `load_fresh(3 * interval)`. If no successful snapshot
has arrived, or if the snapshot is older than three collector intervals, its
domain series are **absent** (they are not exported as zero). The exporter
self-metrics and the data-age signal remain visible while a collector is
running.

All values are bounded aggregates. Identity (MAC addresses, LLDP identities,
VLANs, and the full FDB) belongs in observations, not metric labels.

## Label prohibition (§11)

The label policy is deliberately strict:

> no MAC, IP, hostname, serial, VLAN id, neighbor identity, or free-form device string as a metric label.

In the requirements' wording:

> Bounded-cardinality numerics are metrics, observations for identity.
> MAC addresses, LLDP neighbor identities, and the forwarding table are observations, never metric labels. **This extends to dynamic string values** — alarm/state strings, VLAN ids, and per-entity identifiers must be mapped to bounded enumerations (unknown → `other`), never emitted as free-form labels.

The only labels below are fixed enumerations, exporter metadata, or the
explicit bounded device-info family. `other` is used whenever a guessed enum
or key cannot be mapped safely.

## Common label values

* `port`: `"1"` through `"24"`; `kind`: `"rj45"` for ports 1–8,
  `"sfp28"` for ports 9–16, and `"lag"` for ports 17–24. The FDB aggregate
  additionally has `port="other"` for an entry whose interface key is not
  parseable.
* `lag`: `"1"` through `"8"` (LACP group, not ports 17–24).
* `sensor`: `"cpu"`, `"switch"`, `"phy1"`–`"phy8"`, or `"sys1"`–`"sys3"`.
* `fan`: `"1"`–`"4"` (only fans reported by `FanCount` are present).
* `state`: `"ok"`, `"open"`, `"short"`, `"crosstalk"`, or `"other"` for
  cable diagnostics.
* `collector`: the fixed collector names `device_info`, `sensor`,
  `port_stats`, `port_status`, `ddm`, `cable`, `fec`, `lacp`, `lldp`, and
  `mac_fdb` (plus `syslog` when the optional syslog collector is enabled, and
  `telemetry` for exporter-generated blind-spot records).
* `result`: `ok`, `timeout`, `connect`, `auth`, `http_status`, `api_error`,
  `parse`, `version_unsupported`, `too_large`, `io`, or `internal` for API,
  collector, and session outcomes. Rotation has the writer-specific values
  `ok` and `error`.
* `kind`: `device`, `topology`, `fdb_entry`, `event`, or
  `snapshot_complete`.
* `endpoint`: the static endpoint names `about`, `system_board`,
  `system_info`, `system_sensor`, `ports_statistics`, `ports_status`,
  `ports_ddm`, `ports_cable`, `ports_fec`, `lacp_group`, `lacp_info`,
  `lldp_neighbors`, `mac_fdb`, and `system_syslog`.

## Switch domain metrics

The endpoint column is the source read by the collector. A metric in this
section disappears after three missed intervals as described above.

| Metric (exposition name) | Type | Labels and allowed values | Endpoint | Semantics and absence |
|---|---|---|---|---|
| `qss_device_info` | gauge (always `1`) | `hostname`, `model`, `product`, `chip`, `api_version`; each is sanitized and capped at 64 characters | `/api/about`, `/api/v2/system/board`, `/api/v2/system/info` | One identity series per successful device snapshot; all device-info series disappear after `3 × device_info.interval`. Serial and MAC are observation fields, never labels. |
| `qss_temperature_celsius` | gauge | `sensor` from the fixed sensor set above | `/api/v2/system/sensor` | One series for each present sensor field. A missing sensor field is absent immediately; the whole family disappears after `3 × sensor.interval`. |
| `qss_temperature_max_celsius` | gauge | `sensor="switch"` only | `/api/v2/system/sensor` | Maximum switch temperature when `MaxSwitchTemp` is present; absent when that field is absent or the snapshot is stale. |
| `qss_fan_rpm` | gauge | `fan="1"`–`"4"` | `/api/v2/system/sensor` | Speeds reported for fans up to `FanCount`; zero is a real value. Missing fan fields are absent. |
| `qss_fan_rpm_min` | gauge | none | `/api/v2/system/sensor` | `MinFanRpm` when present; absent otherwise. |
| `qss_fan_rpm_max` | gauge | none | `/api/v2/system/sensor` | `MaxFanRpm` when present; absent otherwise. |
| `qss_fan_count` | gauge | none | `/api/v2/system/sensor` | `FanCount` when present; absent otherwise. |
| `qss_port_receive_bytes` | **gauge pending [M]** | `port`, `kind` | `/api/v2/ports/statistics` | Raw `RxOctets`; counter monotonicity, width, and reset behavior are unverified. It is intentionally a gauge until calibration item 1 confirms counter semantics. Per-field absence is preserved; stale family disappears after `3 × port_stats.interval`. |
| `qss_port_transmit_bytes` | **gauge pending [M]** | `port`, `kind` | `/api/v2/ports/statistics` | Raw `TxOctets`; same deliberate gauge and absence semantics as receive bytes. |
| `qss_port_receive_errors` | **gauge pending [M]** | `port`, `kind` | `/api/v2/ports/statistics` | Raw `RxErrors`; same deliberate gauge pending [M]. |
| `qss_port_fcs_errors` | **gauge pending [M]** | `port`, `kind` | `/api/v2/ports/statistics` | Raw `FCSErrors`; same deliberate gauge pending [M]. |
| `qss_port_link_up` | gauge (`0`/`1`) | `port`, `kind` | `/api/v2/ports/status` | Link state from the `Link` boolean. A shape mismatch fails the collector instead of silently exporting an empty success. |
| `qss_port_speed_mbps` | gauge | `port`, `kind` | `/api/v2/ports/status` | Negotiated port speed from `Speed` (verified Mbps on the live switch: a 10G link reports `10000`). Absent when the field is missing. |
| `qss_port_full_duplex` | gauge (`0`/`1`) | `port`, `kind` | `/api/v2/ports/status` | Duplex from `FullDuplexStatus`; absent when the field is missing. |
| `qss_sfp_temperature_celsius` | gauge | `port="9"`–`"16"` | `/api/v2/ports/ddm/status` | Populated SFP temperature; an empty cage (all five DDM values are `0.0`) has no series, never a zero series. |
| `qss_sfp_voltage_volts` | gauge | `port="9"`–`"16"` | `/api/v2/ports/ddm/status` | Populated SFP `Vcc` in volts; empty cages are absent. |
| `qss_sfp_tx_bias_raw` | gauge | `port="9"`–`"16"` | `/api/v2/ports/ddm/status` | Raw `TxBias`; source unit is unconfirmed, so the name deliberately has `_raw`. Empty cages are absent. |
| `qss_sfp_tx_power_raw` | gauge | `port="9"`–`"16"` | `/api/v2/ports/ddm/status` | Raw `TxPower`; source unit is unconfirmed (`_raw`). Empty cages are absent. |
| `qss_sfp_rx_power_raw` | gauge | `port="9"`–`"16"` | `/api/v2/ports/ddm/status` | Raw `RxPower`; source unit is unconfirmed (`_raw`). Empty cages are absent. |
| `qss_port_cable_info` | gauge (always `1`) | `port`, `cable_type`, `cable_speed` | `/api/v2/ports/cable/status` | SFP/media info: one series per port reporting a non-empty `CableType` (for example `Fiber` at `10000`). Ports with no module report empty fields and get no series. This endpoint exposes media identity, not copper TDR results. |
| `qss_port_fec_info` | gauge (always `1`) | `port`, `negotiation_type` | `/api/v2/ports/fec` | One series per port reporting a non-empty `NegotiationType`. The live switch reports empty negotiation on every port, so the family is normally absent. The device exposes no corrected/uncorrected FEC counters. |
| `qss_lacp_active_members` | gauge | `lag="1"`–`"8"` | `/api/v2/lacp/group/status` | Count of `ActiveMembers` per aggregation group (`null` list → 0). |
| `qss_lacp_standby_members` | gauge | `lag="1"`–`"8"` | `/api/v2/lacp/group/status` | Count of `StandbyMembers` per group (`null` list → 0). |
| `qss_lacp_aggr_mode` | gauge | `lag="1"`–`"8"` | `/api/v2/lacp/group/status` | Device-reported `AggrMode` per group; absent when not present. |
| `qss_lldp_neighbor_count` | gauge | none | `/api/v2/lldp/neighbors/status` | Total LLDP neighbors, including zero for a successful empty snapshot. The neighbor identities are observations, never labels. |
| `qss_mac_table_entries` | gauge | `port="0"`–`"24"` or `"other"` | `/api/v2/mac/fdb/status` | Number of learned FDB entries per bounded port bucket. The QSS element carries VLAN+MAC in a composite `key` array and port/type in `val`; VLAN and MAC are intentionally not labels. Sum the family for a whole-table total. |

LACP configuration (`/api/v2/lacp/info`) is used to validate group shape and
capacity; it intentionally has no standalone metric.

## Exporter self-metrics

Self-metrics are not sourced from the switch. They are registered once at
startup and therefore do not use the three-interval domain freshness rule.
Counter families are shown with the `_total` suffix emitted by the
Prometheus encoder; the registry names omit that suffix internally.

| Metric | Type | Labels and allowed values | Source / semantics |
|---|---|---|---|
| `qss_exporter_build_info` | gauge (`1`) | `version`, `revision` (build metadata) | Build/runtime metadata; always present after registry initialization. |
| `qss_exporter_collector_runs_total` | counter | `collector`; `result` from the bounded error classes | Runtime cycle outcomes for each enabled collector. |
| `qss_exporter_collector_duration_seconds` | histogram | `collector` | Runtime collector duration; `_bucket`, `_sum`, and `_count` are emitted. |
| `qss_exporter_collector_last_success_timestamp_seconds` | gauge | `collector` | Unix timestamp of the last successful cycle; absent until that collector succeeds, then remains visible. |
| `qss_exporter_collector_consecutive_failures` | gauge | `collector` | Current consecutive failure count. |
| `qss_exporter_observations_total` | counter | `collector`, `kind`, `result="ok"` | Successfully submitted observation and control records by collector/kind. |
| `qss_exporter_observation_file_bytes` | gauge | none | Bytes in the most recently sealed observation file. |
| `qss_exporter_observation_records_written_total` | counter | `kind`, `result="ok"` | Records durably written and sealed. |
| `qss_exporter_observation_last_write_timestamp_seconds` | gauge | none | Unix timestamp of the last successful observation write. |
| `qss_exporter_observation_rotations_total` | counter | `result="ok"` or `"error"` | File rotations/seals by writer outcome. |
| `qss_exporter_observation_sealed_files` | gauge | none | Current number of sealed files awaiting collection. |
| `qss_exporter_observation_sealed_bytes` | gauge | none | Current total bytes of sealed files. |
| `qss_exporter_observation_oldest_sealed_age_seconds` | gauge | none | Age of the oldest sealed file; exported as `0` when no sealed file exists. |
| `qss_exporter_observation_emergency_deletions_total` | counter | none | Emergency deletions caused by age/byte bounds. |
| `qss_exporter_observation_data_loss_records_total` | counter | none | Number of records estimated lost by emergency deletion. |
| `qss_exporter_observation_staging_quarantined_total` | counter | none | Staging files quarantined during startup recovery. |
| `qss_exporter_observation_write_failures_total` | counter | none | Failed attempts to stage or seal observation files. |
| `qss_exporter_observation_last_seal_timestamp_seconds` | gauge | none | Unix timestamp of the last successful seal. |
| `qss_exporter_observation_staging_files` | gauge | none | Current active staging-file count. |
| `qss_exporter_state_store_failures_total` | counter | `collector` | Failed persistence of transition baseline state. |
| `qss_exporter_session_logged_in` | gauge (`0`/`1`) | none | Current QSS JWT session state. |
| `qss_exporter_logins_total` | counter | `result` from the bounded error classes | Login attempts by outcome. |
| `qss_exporter_relogins_total` | counter | none | Reactive re-login attempts after an authentication failure. |
| `qss_exporter_api_requests_total` | counter | `endpoint` from the static endpoint set; `result` from bounded error classes | Every QSS API request outcome, including body-size and transport failures. |
| `qss_exporter_api_request_duration_seconds` | histogram | none | QSS API request latency; `_bucket`, `_sum`, and `_count` are emitted. |
| `qss_exporter_inflight_requests` | gauge | none | Requests currently holding a client permit. |
| `qss_exporter_observations_capped_total` | counter | `collector` | Records dropped when LLDP/FDB caps are enforced. |
| `qss_exporter_collector_data_age_seconds` | gauge | `collector` | Age of the latest successful parsed snapshot. **Once a snapshot exists this series never disappears, even when stale**; it is the visibility signal that explains absent domain data. It is absent only before the first success. |

## Syslog metrics (optional)

The syslog collector is disabled by default (`[collectors.syslog].enabled =
false`). When enabled it is `MetricsOnly` for the scrape endpoint and writes
its own NDJSON stream to a separate directory (a log/Loki stream, never the
observation/ClickHouse stream). It also adds `syslog` to the `collector` label
set of the standard per-collector self-metrics above. Counter families are
shown with the `_total` suffix emitted by the Prometheus encoder.

| Metric | Type | Labels | Source / semantics |
|---|---|---|---|
| `qss_syslog_entries_read_total` | counter | none | Total syslog entries read from `system_syslog` across cycles. |
| `qss_syslog_entries_emitted_total` | counter | none | Total entries written to the syslog NDJSON output (the new tail per cycle). |
| `qss_syslog_rotations_detected_total` | counter | none | Times the switch log was detected as rotated/truncated, causing a tail re-emit. |

## Recording rules and scrape interval

Counter calibration is intentionally deferred. Do not apply `rate()` to the
four port-statistics or two FEC families until the corresponding [M] flip is
completed. Once the byte families become counters, Aether-owned dashboard
recording can calculate whole-switch throughput without adding labels:

```promql
qss_switch_receive_bytes_per_second =
sum(rate(qss_port_receive_bytes_total{port=~"[1-9]|1[0-6]"}[5m]))

qss_switch_transmit_bytes_per_second =
sum(rate(qss_port_transmit_bytes_total{port=~"[1-9]|1[0-6]"}[5m]))
```

The expression deliberately sums ports 1–16 (the physical 10G/25G ports) and
is dashboard-side; the exporter does not emit a whole-switch aggregate.
Prometheus' scrape interval must be **at least 30 seconds**, matching the
fastest collector interval, so a scrape does not outrun meaningful snapshots.
