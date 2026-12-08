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

### Configuration essentials

The example TOML is a complete starting configuration. `switch.instance` is a
stable identifier containing only letters, digits, `_`, `.` and `-`; `url` is
the HTTPS root, not an API endpoint. `state_directory` stores transition and
syslog cursors and must persist across restarts. `request_timeout`,
`max_in_flight` and `min_request_spacing` bound switch API traffic. Each
collector has `enabled`, `interval` and `timeout`; omitted timeouts default to
the smaller of the interval and 30 seconds. Disabling a collector removes its
domain data.

`observations.enabled` controls identity/event output; `directory`, distinct
`staging_suffix` and `sealed_suffix`, `max_records_per_file`,
`max_open_duration`, `emergency_max_age` and `emergency_max_bytes` govern
spooling and loss bounds. The example uses `.tmp` and `.ndjson`, 5,000 records,
30 seconds, 7 days and 256 MiB respectively. A receiver must use the actual
configured sealed suffix. Optional `[collectors.syslog]` has its own directory,
interval, timeout, `max_line_bytes` and `max_entries_per_cycle`.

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

These are exposition names, grouped by source. Domain series are gauges and
disappear when their snapshot is older than three collector intervals; missing
individual fields are absent. A successful empty LLDP snapshot emits zero;
an empty FDB has no port series. Self-metrics do not expire with domain data.
The `qss_exporter_collector_duration_seconds` and `qss_exporter_api_request_duration_seconds` histograms expose `_bucket`, `_sum` and `_count` series. Only buckets carry the `le` label.

| Source | Metric names | Type, labels and interpretation |
|---|---|---|
| Device and temperature | `qss_device_info`, `qss_temperature_celsius`, `qss_temperature_max_celsius` | Gauges. Device info is 1 with sanitized, 64-character `hostname`, `model`, `product`, `chip`, `api_version` labels. Temperatures have `sensor` labels and degrees Celsius; maximum is `sensor="switch"`. Missing fields are absent. |
| Fans | `qss_fan_rpm`, `qss_fan_rpm_min`, `qss_fan_rpm_max`, `qss_fan_count` | Gauges; speed is RPM, and zero is meaningful. `qss_fan_rpm` has `fan="1"` through `"4"`, only up to reported fan count; missing readings are absent. Others have no labels. |
| Port traffic | `qss_port_receive_bytes`, `qss_port_transmit_bytes`, `qss_port_receive_errors`, `qss_port_fcs_errors` | Gauges with `port`, `kind`; raw RxOctets, TxOctets, RxErrors and FCSErrors. Reset, width and monotonicity remain unverified; do not use `rate()`. Missing fields are absent. |
| Port link and media | `qss_port_link_up`, `qss_port_speed_mbps`, `qss_port_full_duplex`, `qss_port_cable_info`, `qss_port_fec_info` | Gauges. Link and duplex are 0/1, speed is Mbps, all with `port`, `kind`. Cable info is 1 with `port`, `cable_type`, `cable_speed`; FEC info is 1 with `port`, `negotiation_type`. Missing fields and empty media/negotiation strings produce no corresponding series. |
| SFP diagnostics | `qss_sfp_temperature_celsius`, `qss_sfp_voltage_volts`, `qss_sfp_tx_bias_raw`, `qss_sfp_tx_power_raw`, `qss_sfp_rx_power_raw` | Gauges with `port="9"` through `"16"`. Temperature is Celsius, voltage volts; the other units and scales are unverified. An all-zero five-field DDM reading is treated as an empty cage and omitted. |
| Link aggregation | `qss_lacp_active_members`, `qss_lacp_standby_members`, `qss_lacp_aggr_mode` | Gauges with `lag="1"` through `"8"`; member values are counts (null lists count as zero); mode is device-reported and absent if missing. |
| Neighbor and forwarding tables | `qss_lldp_neighbor_count`, `qss_mac_table_entries` | Gauges; LLDP total has no labels, FDB counts have `port="0"` through `"24"` or `"other"`. Sum FDB buckets for the table total; absent buckets are not explicit zeros. |
| Exporter and collector health | `qss_exporter_build_info`, `qss_exporter_collector_runs_total`, `qss_exporter_collector_last_success_timestamp_seconds`, `qss_exporter_collector_consecutive_failures`, `qss_exporter_collector_data_age_seconds`, `qss_exporter_state_store_failures_total` | Build info is a 1 gauge with `version`, `revision`. Runs counter has `collector`, `result`; state failures counter has `collector`. Other gauges have `collector`: last success is Unix seconds, failures are consecutive cycles, data age is seconds since the last parsed snapshot. Last success and age are absent before first success and remain visible afterward. |
| Collector timing | `qss_exporter_collector_duration_seconds_bucket`, `qss_exporter_collector_duration_seconds_sum`, `qss_exporter_collector_duration_seconds_count` | Histogram in seconds, with `collector` and histogram bucket label `le`. |
| Session and API requests | `qss_exporter_session_logged_in`, `qss_exporter_logins_total`, `qss_exporter_relogins_total`, `qss_exporter_api_requests_total`, `qss_exporter_inflight_requests` | Logged-in is a 0/1 gauge; in-flight is a gauge. Logins counter has `result`, API requests counter has `endpoint`, `result`; relogins counter has no labels. |
| API timing | `qss_exporter_api_request_duration_seconds_bucket`, `qss_exporter_api_request_duration_seconds_sum`, `qss_exporter_api_request_duration_seconds_count` | Request latency histogram in seconds; buckets have `le`. |
| Observation writes | `qss_exporter_observations_total`, `qss_exporter_observations_capped_total`, `qss_exporter_observation_file_bytes`, `qss_exporter_observation_records_written_total`, `qss_exporter_observation_last_write_timestamp_seconds`, `qss_exporter_observation_write_failures_total` | Submitted counter has `collector`, `kind`, `result="ok"`; capped counter has `collector`; sealed records counter has `kind`, `result="ok"`. File bytes and last-write Unix timestamp are gauges; write failures is an unlabeled counter. |
| Observation rotation and backlog | `qss_exporter_observation_rotations_total`, `qss_exporter_observation_sealed_files`, `qss_exporter_observation_sealed_bytes`, `qss_exporter_observation_oldest_sealed_age_seconds`, `qss_exporter_observation_last_seal_timestamp_seconds`, `qss_exporter_observation_staging_files` | Rotations counter has `result="ok"` or `"error"`. The others are unlabeled gauges: backlog files/bytes, oldest age in seconds (0 if empty), last seal Unix timestamp and staging-file count. |
| Observation loss and recovery | `qss_exporter_observation_emergency_deletions_total`, `qss_exporter_observation_data_loss_records_total`, `qss_exporter_observation_staging_quarantined_total` | Unlabeled counters: files deleted due to bounds, estimated lost records and quarantined staging files. |
| Syslog | `qss_syslog_entries_read_total`, `qss_syslog_entries_emitted_total`, `qss_syslog_rotations_detected_total` | Unlabeled counters for entries read, new entries emitted and detected log truncations/replacements. |

`port` is `1`-`24`: `kind` is `rj45` for 1-8, `sfp28` for 9-16 and
`lag` for 17-24. Sensors are `cpu`, `switch`, `phy1`-`phy8`, `sys1`-`sys3`.
Collector labels are `device_info`, `sensor`, `port_stats`, `port_status`,
`ddm`, `cable`, `fec`, `lacp`, `lldp`, `mac_fdb`, optional `syslog`, and
`telemetry` for exporter-generated events. Request `endpoint` values are
`about`, `system_board`, `system_info`, `system_sensor`, `ports_statistics`,
`ports_status`, `ports_ddm`, `ports_cable`, `ports_fec`, `lacp_group`,
`lacp_info`, `lldp_neighbors`, `mac_fdb`, `system_syslog`. Outcome `result`
values are `ok`, `timeout`, `connect`, `auth`, `http_status`, `api_error`,
`parse`, `version_unsupported`, `too_large`, `io`, and `internal`.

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
| `observation_id` | string | Replay deduplication key; normally deterministic 32-character lowercase hex, except blind-spot events use `<snapshot_id>-<collector>-<event>` |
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

| Source / kind | Payload and interpretation |
|---|---|
| `qss_switch` / `device` | Authoritative; optional top-level `mac_address`, `hostname`; `attributes` has strings `serial`, `model`, `product`, `chip`, `api_version`. Identity-change records additionally have `previous_mac` and `previous_hostname` strings. |
| `qss_lldp` / `topology` | Strong; local `interface` is `portN`, optional `ip_address` is the management address and optional `hostname` is the system name. `attributes` has `chassis_id`, `port_id` strings and optional `port_description`, `system_description` strings and numeric `system_capabilities`. |
| `qss_fdb` / `fdb_entry` | Supporting; `mac_address`, optional `interface` (`portN`), optional numeric `attributes.vlan` and string `attributes.entry_type`. This represents a learned MAC, not host ownership. |
| `qss_lldp` / `event` | Strong; appeared/changed events may include interface, management IP and hostname; disappeared events retain the local interface where parseable. `attributes` is empty; events do not include the full previous neighbor. |
| `qss_fdb` / `event` | Supporting; appeared/moved events include MAC and, when known, interface and `attributes.mac`, `attributes.port`. Moved events also include `prior_port`, `new_port` as strings or null. Disappeared events have empty attributes and no MAC or interface. |
| `qss_exporter` / `event` | Strong; cap events have `collector` and numeric `dropped`; blind-spot events have `collector`, `error_class`, numeric `failures` (resolved uses `none`, 0). Delivery-gap events have numeric `deleted_files`, `lost_records` and optional UTC `from`, `to`. |

Each line is UTF-8 JSON followed by a newline, at most 256 KiB including the
newline. Most IDs are the first 16 bytes of SHA-256 over UTF-8
`1\0source_instance\0source_type\0kind\0snapshot_id\0identity_key\0content_key`
(where `\0` denotes a NUL byte); the exporter-generated blind-spot ID is the
exception described above. `error_class` on control records is null on success
or one of the failure `result` values listed in the metric catalog. A failed
cycle writes a control only if it submitted data.

Optional syslog uses `qss_syslog` in a separate stream.

Transitions require complete current and previous snapshots; partial snapshots
do not advance the baseline. Three consecutive collector failures start a
blind-spot event, resolved on a later success. LLDP and FDB output records are
capped at 16 and 4096 respectively, sorted by identity before truncation, with
an explicit cap event reporting dropped records. A malformed row makes the
snapshot partial; valid rows still publish but transitions and baseline
advancement are suppressed. State advances after a file seals; delivery is
at-least-once, so consumers should deduplicate using `observation_id`.

### Sealed-file delivery

Observation filenames are `{instance}-{unix_millis}-{snapshot_id}-{seq:04}`
plus the configured suffix. The writer flushes and fsyncs a staging file,
atomically renames it to the sealed suffix, and fsyncs the directory. Split
snapshots have one control record, at the end of the final file. Startup may
recover safe staging files; malformed, ambiguous or stale files go to
quarantine outside the receiver glob. Age and byte bounds delete oldest sealed
files when exceeded, increment loss metrics and queue a delivery-gap event;
monitor backlog and loss rather than treating the spool as unlimited storage.

For an OpenTelemetry Collector distribution with `filelog`, `file_storage`
and `otlphttp` components, this minimal example consumes the example config's
sealed observations. Set the endpoint to your receiver and secure transport
and authentication for your environment. Create both directories with suitable
permissions; the cursor/queue storage must persist and be outside the glob.
Enable the Collector feature gate `+filelog.allowFileDeletion` for deletion.

```yaml
extensions:
  file_storage/qss:
    directory: /var/lib/qss-exporter/otel-storage
receivers:
  filelog/qss:
    include: ['/var/lib/qss-exporter/observations/*.ndjson']
    start_at: beginning
    storage: file_storage/qss
    delete_after_read: true
    retry_on_failure:
      enabled: true
      max_elapsed_time: 0
    max_log_size: 1MiB
    operators:
      - type: json_parser
        parse_from: body
        parse_to: attributes
        timestamp:
          parse_from: attributes.timestamp
          layout: '%Y-%m-%dT%H:%M:%S.%LZ'
exporters:
  otlphttp/qss:
    endpoint: https://collector.example.com:4318
    sending_queue:
      enabled: true
      storage: file_storage/qss
    retry_on_failure:
      enabled: true
      max_elapsed_time: 0
service:
  extensions: [file_storage/qss]
  pipelines:
    logs/qss:
      receivers: [filelog/qss]
      exporters: [otlphttp/qss]
```

Only sealed files match this glob; do not collect staging or quarantine files.
Persistent cursor and sending queue plus indefinite retries protect against
restart and downstream outages, subject to spool bounds and storage capacity.
Check your Collector version's feature gate and component configuration.

### Optional syslog stream

Syslog is disabled by default. When enabled it writes separate sealed NDJSON
files in `[collectors.syslog].directory`, using the configured staging and
sealed suffixes. Do not send them to the observation-schema pipeline. Each
line is a JSON object with string fields `timestamp` (exporter UTC RFC3339
milliseconds), `device_time` (device text, not normalized), `source_instance`,
`source_type="qss_syslog"`, `severity`, `facility`, `tag`, and `message`.
Missing source fields become empty strings; severity is one of `emerg`,
`alert`, `crit`, `err`, `warning`, `notice`, `info`, `debug`, or `other`.
Control characters are removed from facility, tag and message; message is
byte-capped by `max_line_bytes`. The endpoint schema is not fully calibrated.
On initial collection or detected rotation only the latest
`max_entries_per_cycle` entries are emitted; on ordinary growth a larger new
tail drains over subsequent cycles. Cursor state persists only after sealing.
Configure a separate filelog receiver and log pipeline with its own sealed-file
glob and durable cursor/queue; never expose sensitive syslog messages publicly.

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
