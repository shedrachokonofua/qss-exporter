# QNAP QSW-M3216R-8S8T exporter

Read-only Prometheus metrics and sealed NDJSON observations for a QNAP
QSW-M3216R-8S8T switch. The exporter runs on a **separate monitoring host** and
reads the switch's QSS REST API v2 over an authenticated HTTPS session; nothing
needs to run on the switch. It combines port link, error and speed readings with
SFP diagnostics, LLDP neighbors, MAC forwarding entries, LACP and environmental
sensors. Use the port number to correlate a link or error change with SFP
readings and LLDP topology; neighbor and MAC identities are in observations,
not per-neighbor metric labels.

The fixture-backed integration test asserts the following scrape values. These
are **test data**, not current measurements from a switch:

```text
qss_port_receive_bytes{port="1",kind="rj45"} 6579842870575
qss_sfp_voltage_volts{port="9"} 3.26
qss_lldp_neighbor_count 1
```

The [changelog](CHANGELOG.md) records validation against one live
QSW-M3216R-8S8T: `check` succeeded, port speed was confirmed in Mbps, and a
scrape covered the available families. This is not a compatibility claim for
other models or firmware. The validation used insecure TLS; production should
pin a verified switch certificate. Tx bias and optical power units remain
unconfirmed and are exported as raw values.

## Install and first scrape

1. Build the default Nix package from this checkout (`nix` with flakes enabled):

   ```bash
   nix build .#qss-exporter
   ./result/bin/qss-exporter --version
   ```

   The flake supports x86_64 and aarch64 Linux and Darwin. CI also produces a
   static `qss-exporter-linux-amd64` and `SHA256SUMS` for GitLab releases; see
   [the release pipeline](.gitlab-ci.yml). Install the binary on the monitoring
   host according to your deployment process.

2. Copy [`examples/qss-exporter.toml`](examples/qss-exporter.toml) to
   `/etc/qss-exporter/config.toml`. Set `switch.url` to the HTTPS root URL,
   `switch.instance` to a stable, non-sensitive identifier, and
   `switch.tls_ca_file` to a locally trusted copy of the switch certificate.
   Verify its fingerprint out of band before trusting it. The example address
   is not a device-discovery default. Configure writable state and observation
   directories and keep the listener on loopback or a specific internal address.
   The example listens at `127.0.0.1:9343`; wildcard listeners are rejected.

3. Provide an account authorized to read the configured endpoints via the
   username and password files in the config. Prefer systemd `LoadCredential=`
   and make the files readable only by the service account; do not put secrets
   in TOML. Run the exporter as an unprivileged account with read access to the
   credentials and CA and write access to the configured directories. The
   service needs network access to the switch and the scraper needs access to
   the listener. No privileged port is needed for the example listener.

4. Check credentials, connectivity and endpoint parsing before starting the
   service:

   ```bash
   qss-exporter check --config /etc/qss-exporter/config.toml
   ```

   `check` contacts the device but starts no collectors, takes no process lock
   and writes no observation records. It prints `ok:`, `FAIL:` or `skip:` per
   check; exit status is 0 for no failures, 1 for failed checks, and 2 for
   usage errors. Run it with the same credential and directory access as the
   service. Consult the reported failure before continuing.

5. Start the service, then scrape from the monitoring host:

   ```bash
   qss-exporter --config /etc/qss-exporter/config.toml
   # In another terminal:
   curl --fail http://127.0.0.1:9343/readyz
   curl --fail http://127.0.0.1:9343/metrics
   ```

   The default config path is `/etc/qss-exporter/config.toml`. `/healthz` is
   the liveness endpoint, `/readyz` is 503 until the remote version/login gate
   succeeds, and `/` is a status page. Collectors run asynchronously, so allow
   time for their first successful cycles. Prometheus should scrape no more
   often than every 30 seconds. The renderer reads cached snapshots and never
   calls the switch on a scrape.

## Reading the output

- `qss_port_link_up`, `qss_port_speed_mbps`, `qss_port_full_duplex` and the
  raw per-port statistics narrow down link and error symptoms. The four
  statistics are gauges pending counter/reset calibration; do not assume
  monotonicity or apply `rate()` to them.
- SFP temperature and voltage have explicit units; `qss_sfp_tx_bias_raw`,
  `qss_sfp_tx_power_raw` and `qss_sfp_rx_power_raw` must not be interpreted as
  mA, mW or dBm without independent calibration. Empty cages produce no series.
  Cable output describes media, not copper TDR, and FEC output describes
  negotiation, not corrected or uncorrected error counters.
- `qss_lldp_neighbor_count` and `qss_mac_table_entries` are bounded numeric
  summaries. LLDP identities and the full MAC/port/VLAN mapping are in the
  observation stream. An FDB entry is evidence of a learned MAC, not proof of
  host ownership.
- Missing fields and stale domain snapshots are absent, **not zero**. A domain
  snapshot expires after three collector intervals. Check
  `qss_exporter_collector_data_age_seconds`, collector outcomes and last
  success before interpreting a missing series; data age is absent before the
  first success and remains visible once a snapshot exists.

## Metric catalog

These are exposition names, grouped by source. Presence depends on enabled
collectors, device fields and freshness; the full
[`metrics contract`](docs/metrics.md) describes types, labels and absence.
The histograms `qss_exporter_collector_duration_seconds` and
`qss_exporter_api_request_duration_seconds` emit the `_bucket`, `_sum` and
`_count` series listed below.

| Source | Metric names |
|---|---|
| Device and temperature | `qss_device_info`, `qss_temperature_celsius`, `qss_temperature_max_celsius` |
| Fans | `qss_fan_rpm`, `qss_fan_rpm_min`, `qss_fan_rpm_max`, `qss_fan_count` |
| Port traffic | `qss_port_receive_bytes`, `qss_port_transmit_bytes`, `qss_port_receive_errors`, `qss_port_fcs_errors` |
| Port link and media | `qss_port_link_up`, `qss_port_speed_mbps`, `qss_port_full_duplex`, `qss_port_cable_info`, `qss_port_fec_info` |
| SFP diagnostics | `qss_sfp_temperature_celsius`, `qss_sfp_voltage_volts`, `qss_sfp_tx_bias_raw`, `qss_sfp_tx_power_raw`, `qss_sfp_rx_power_raw` |
| Link aggregation | `qss_lacp_active_members`, `qss_lacp_standby_members`, `qss_lacp_aggr_mode` |
| Neighbor and forwarding tables | `qss_lldp_neighbor_count`, `qss_mac_table_entries` |
| Exporter and collector health | `qss_exporter_build_info`, `qss_exporter_collector_runs_total`, `qss_exporter_collector_last_success_timestamp_seconds`, `qss_exporter_collector_consecutive_failures`, `qss_exporter_collector_data_age_seconds`, `qss_exporter_state_store_failures_total` |
| Collector timing | `qss_exporter_collector_duration_seconds_bucket`, `qss_exporter_collector_duration_seconds_sum`, `qss_exporter_collector_duration_seconds_count` |
| Session and API requests | `qss_exporter_session_logged_in`, `qss_exporter_logins_total`, `qss_exporter_relogins_total`, `qss_exporter_api_requests_total`, `qss_exporter_inflight_requests` |
| API timing | `qss_exporter_api_request_duration_seconds_bucket`, `qss_exporter_api_request_duration_seconds_sum`, `qss_exporter_api_request_duration_seconds_count` |
| Observation writes | `qss_exporter_observations_total`, `qss_exporter_observations_capped_total`, `qss_exporter_observation_file_bytes`, `qss_exporter_observation_records_written_total`, `qss_exporter_observation_last_write_timestamp_seconds`, `qss_exporter_observation_write_failures_total` |
| Observation rotation and backlog | `qss_exporter_observation_rotations_total`, `qss_exporter_observation_sealed_files`, `qss_exporter_observation_sealed_bytes`, `qss_exporter_observation_oldest_sealed_age_seconds`, `qss_exporter_observation_last_seal_timestamp_seconds`, `qss_exporter_observation_staging_files` |
| Observation loss and recovery | `qss_exporter_observation_emergency_deletions_total`, `qss_exporter_observation_data_loss_records_total`, `qss_exporter_observation_staging_quarantined_total` |
| Syslog | `qss_syslog_entries_read_total`, `qss_syslog_entries_emitted_total`, `qss_syslog_rotations_detected_total` |

Syslog is disabled by default and writes to its own directory, separate from
the observation stream.

## Observations and events

Schema-v1 UTF-8 NDJSON carries identity-bearing data that should not become
high-cardinality metric labels. Each ordinary observation and terminal
`snapshot_complete` control record has these fields:

| Field | JSON type | Meaning |
|---|---|---|
| `timestamp` | string | UTC RFC3339 milliseconds; observation time or control completion time |
| `schema_version` | integer | `1` |
| `observation_id` | string | Deterministic 32-character lowercase hex ID; use to deduplicate replays |
| `snapshot_id` | string | ULID for the collector cycle |
| `source_instance` | string | Configured `switch.instance` |
| `source_type` | string | Source vocabulary below |
| `kind` | string | `device`, `topology`, `fdb_entry`, `event`, or control `snapshot_complete` |

Ordinary records additionally contain these fields; absent optional values are
omitted, not serialized as `null`:

| Field | JSON type | Presence and meaning |
|---|---|---|
| `event` | string | Optional; event name, including on `device` identity-change records |
| `ip_address`, `mac_address`, `hostname`, `interface` | string | Optional identity or interface; MAC is lowercase colon-separated |
| `network_segment`, `pool`, `state` | string | Optional source-specific context |
| `valid_from` | string | Always present; UTC RFC3339 milliseconds |
| `valid_until` | string | Optional; UTC RFC3339 milliseconds |
| `confidence` | string | Always present; `authoritative`, `strong`, or `supporting` |
| `attributes` | object | Always present; source-specific details |

The last line of the final sealed file for a snapshot is a control record;
earlier files in a split snapshot have no control record. It has the shared
fields above and the following fields, but not the ordinary-only fields:

| Field | JSON type | Presence and meaning |
|---|---|---|
| `collector` | string | Always present; collector name |
| `started_at`, `completed_at` | string | Always present; UTC RFC3339 milliseconds |
| `status` | string | Always present; `complete`, `partial`, or `failed` |
| `record_count` | integer | Always present; ordinary records across the snapshot, excluding control |
| `error_class` | string or null | Always present; bounded error class or explicit `null` |
| `source_revision` | null | Always present; reserved, currently explicit `null` |

| Event source | Event names |
|---|---|
| `qss_switch` | `device_identity_changed` |
| `qss_lldp` | `lldp_neighbor_appeared`, `lldp_neighbor_changed`, `lldp_neighbor_disappeared` |
| `qss_fdb` | `fdb_entry_appeared`, `fdb_entry_moved`, `fdb_entry_disappeared` |
| `qss_exporter` | `telemetry_blind_spot_started`, `telemetry_blind_spot_resolved`, `observation_delivery_gap`, `observation_cap_exceeded` |

Optional syslog uses `qss_syslog` in a separate stream.

Transitions require complete current and previous snapshots; partial snapshots
do not advance the baseline. Three consecutive collector failures start a
blind-spot event, resolved on a later success. LLDP and FDB are capped at 16
and 4096 entries respectively, with an explicit cap event. State advances
after a file seals; delivery is at-least-once, so consumers should deduplicate
using `observation_id`. The control record's `source_revision` is reserved and
currently null. See the [observation contract](docs/observations.md) for IDs,
partial snapshots, recovery, retention bounds and gap events, and the
[OTel receiver contract](docs/otel-contract.md) for file collection.

## Compatibility and safety

The exporter reads QSS endpoints and logs out best-effort on shutdown; it does
not configure the switch. Endpoint access must be granted to the configured
account. No ARP or uptime collector is shipped, and there is no direct Loki
client. A successful check on one firmware does not establish compatibility
with another: incompatible response shapes can fail a collector. See the
[calibration guide](docs/calibration.md) for unresolved counter, unit and
authentication evidence; some older candidate schema notes there predate the
live fixes described in the changelog.

Metrics avoid MAC, IP, serial, VLAN and neighbor-identity labels, but device-info
labels contain sanitized, bounded hostname/model metadata. Observation files
can contain MAC addresses, VLANs, serials and LLDP identities; optional syslog
can contain sensitive messages. Restrict access, retention and downstream
collection accordingly. Do not commit credentials, JWTs or unsanitized
captures. `tls_insecure` and `insecure_http` are explicit risk options for
testing, not production defaults.

## Development and references

Fixture-based development requires no live device. In the checkout's Nix
development shell:

```bash
nix develop -c cargo build
nix develop -c cargo test
nix develop -c cargo clippy --all-targets --all-features -- -D warnings
nix develop -c cargo fmt --check
```

- [Metrics](docs/metrics.md) - names, types, labels and freshness
- [Observations](docs/observations.md) - schema, transitions and delivery
- [Calibration](docs/calibration.md) - evidence needed for unit and counter changes
- [Fixture capture](docs/fixture-capture.md) - private capture and sanitization
- [OTel contract](docs/otel-contract.md) - filelog and persistent cursor
- [Requirements](REQUIREMENTS.md) and [changelog](CHANGELOG.md)

## License

[MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE).
