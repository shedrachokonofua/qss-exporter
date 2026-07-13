# Observation delivery (NDJSON schema v1)

The observation pipeline writes one JSON object per physical line. Every line is
UTF-8 NDJSON, terminated by `\n`, and is at most 262,143 bytes of JSON plus
that newline (the 256 KiB record limit). Timestamps are UTC RFC3339 with
millisecond precision, for example `2026-07-13T12:34:56.789Z`.

Observations are for identity and topology; Prometheus is for bounded numeric
aggregates. The schema is deliberately byte-compatible with the estate's v1
observation consumers.

## Ordinary observation records

A data record has these required fields:

| Field | Type | Meaning |
|---|---|---|
| `timestamp` | RFC3339-millis string | Exporter clock time at which the record was produced. |
| `schema_version` | integer | Always `1`. |
| `observation_id` | 32-character lowercase hex string | Deterministic v1 identity; see [ID derivation](#id-derivation). |
| `snapshot_id` | ULID string | Collector cycle that produced this record. |
| `source_instance` | string | Configured switch instance. |
| `source_type` | string | One of the QSS vocabulary values below. |
| `kind` | string | One of the kind vocabulary values below. |
| `valid_from` | RFC3339-millis string | Start of the state represented by the record. |
| `confidence` | string | `authoritative`, `strong`, or `supporting`. |
| `attributes` | JSON object | Collector-specific details; keys are not metric labels. |

The following fields are optional and omitted, rather than serialized as null,
when unavailable: `event`, `ip_address`, `mac_address`, `hostname`,
`interface`, `network_segment`, `pool`, `state`, and `valid_until`. A MAC is
normalized to lowercase colon-separated form. LLDP local interfaces use
`portN`. Control characters are removed and identity strings are bounded before
being written. `attributes` may contain VLAN IDs, serials, neighbor names, and
other source details because it is observation payload, not a metric label.

### QSS vocabulary

* `source_type`: `qss_switch` (device identity), `qss_lldp` (LLDP topology),
  `qss_fdb` (forwarding database), and `qss_exporter` (delivery/runtime
  events). `qss_syslog` is reserved for the optional syslog file stream.
* `kind`: `device`, `topology`, `fdb_entry`, `event`, and
  `snapshot_complete` (the latter is a control record).
* `confidence`: `authoritative` for device identity, `strong` for LLDP, and
  `supporting` for FDB entries. FDB observations say where a MAC was learned;
  they do not claim ownership of a host.
* `event` (when present): `lldp_neighbor_appeared`,
  `lldp_neighbor_changed`, `lldp_neighbor_disappeared`,
  `fdb_entry_appeared`, `fdb_entry_moved`, `fdb_entry_disappeared`,
  `device_identity_changed`, `telemetry_blind_spot_started`,
  `telemetry_blind_spot_resolved`, `observation_delivery_gap`, or
  `observation_cap_exceeded`.

## Snapshot control records

The last line in every successfully sealed collector file is a control record
with `kind: "snapshot_complete"`. It has these fields:

```json
{
  "timestamp": "2026-07-13T12:34:56.789Z",
  "schema_version": 1,
  "observation_id": "0123456789abcdef0123456789abcdef",
  "kind": "snapshot_complete",
  "snapshot_id": "01J...",
  "source_instance": "rack-switch",
  "source_type": "qss_lldp",
  "collector": "lldp",
  "started_at": "2026-07-13T12:34:55.789Z",
  "completed_at": "2026-07-13T12:34:56.789Z",
  "status": "complete",
  "record_count": 1,
  "error_class": null,
  "source_revision": null
}
```

`status` is `complete`, `partial`, or `failed`; `record_count` counts ordinary
records before the control line; `error_class` is null on success and otherwise
one bounded class: `timeout`, `connect`, `auth`, `http_status`, `api_error`,
`parse`, `version_unsupported`, `too_large`, `io`, or `internal`.
`source_revision` is reserved and currently null. Failed-control records are
written only when a cycle had submitted data, so a failed cycle cannot create a
phantom file by itself.

## ID derivation

IDs are replay-safe. Compute SHA-256 over the following byte sequence, using
UTF-8 and a NUL separator exactly as shown:

```text
"1\0" + source_instance + "\0" + source_type + "\0" + kind + "\0"
    + snapshot_id + "\0" + identity_key + "\0" + content_key
```

The public `observation_id` is the first 16 bytes (32 lowercase hexadecimal
characters) of that digest. `identity_key` is stable entity identity (for
example `local_port|chassis_id|port_id` for LLDP or `mac|vlan` for FDB), while
`content_key` captures the fields whose change should create a new deterministic
record. Re-running the same snapshot produces the same ID.

## Identity snapshots, caps, and transitions

LLDP and FDB are complete snapshots, with empty arrays being meaningful
(successful zero-neighbor/zero-entry states). LLDP is capped at **16** records
(`LLDP_CAP`); FDB is capped at **4096** records (`FDB_CAP`). Before truncation,
records are sorted by their identity key so the retained subset is stable.
When a cap is exceeded, the exporter:

1. retains the first `cap` sorted entries;
2. increments `qss_exporter_observations_capped_total{collector=...}`;
3. appends one `qss_exporter`/`event` record with
   `event="observation_cap_exceeded"` and attributes
   `{ "collector": "...", "dropped": N }`, where `N` is the number omitted.

Thus the cap marker explicitly accounts for the omitted tail (the marker is in
addition to the retained records and before the snapshot control line). A
malformed LLDP/FDB row yields a `partial` snapshot: valid rows still publish,
transition derivation is suppressed, and the baseline is not advanced.

State is persisted only after a file has sealed successfully. A complete
current snapshot and a complete previous snapshot are required before emitting
appeared/changed/moved/disappeared events. This prevents restart from inventing
an initial disappearance or appearance. At three consecutive collector failures
the runtime emits a blind-spot event; it emits the resolved event after a later
successful cycle.

### FDB is not authoritative identity

An FDB row means **“MAC learned on port/VLAN,” not authoritative device
identity**. FDB records have `confidence: "supporting"`; they do not supply an
IP or hostname. Correlate them with VyOS DHCP/neighbor observations (and other
estate sources) to infer IP/hostname ownership. The full MAC↔port↔VLAN table
is carried in observations, never as unbounded metric labels.

## Files, sealing, quarantine, and emergency bounds

A sealed observation filename is:

```text
{source_instance}-{unix_millis}-{snapshot_id}-{seq:04}{sealed_suffix}
```

A write first uses the same stem plus `staging_suffix` (normally `.tmp`). The
writer reuses an encoding buffer, writes each line, flushes and fsyncs the
staging file, atomically renames it to the sealed suffix, and fsyncs the
containing directory. A file is visible to the OTel receiver only after the
rename. Files rotate at `max_records_per_file` or `max_open_duration`.

On startup, leftover staging files are never treated as complete observations:
valid recoverable files are sealed when safe; malformed, ambiguous, or stale
staging files are moved to a quarantine directory and counted by
`qss_exporter_observation_staging_quarantined_total`. Quarantine is deliberately
outside the receiver glob.

A periodic emergency pass enforces both `emergency_max_age` and
`emergency_max_bytes`. It deletes the oldest sealed files until the bounds are
satisfied, increments the emergency/deletion and data-loss self-metrics, and
queues an `observation_delivery_gap` event for the next available snapshot.
The gap attributes identify the deleted file count and estimated lost record
count. Delivery is at-least-once: transition state is committed after seal, so
a process crash before sealing can replay events, but cannot silently advance
state.
