# OTel filelog contract

The exporter writes sealed NDJSON; Aether deploys and owns the OTel Collector
configuration. This is the qss counterpart to the canonical estate pattern in
[`../vyos-exporter/docs/otel-contract.md`](../../vyos-exporter/docs/otel-contract.md):
schema v1 and sealing behavior are intentionally the same, so the central
ClickHouse ingest can use the existing parser.

## Observation receiver

Use a filelog receiver with a glob that includes only sealed observation files.
Exclude staging and quarantine paths; a file becomes visible only after its
atomic staging-to-sealed rename.

```yaml
receivers:
  filelog/qss_observations:
    include:
      - /var/lib/qss-exporter/observations/*.ndjson
    exclude:
      - /var/lib/qss-exporter/observations/*.tmp
      - /var/lib/qss-exporter/observations/quarantine/*
    start_at: beginning
    storage: file_storage/qss_observation_cursor
    delete_after_read: true
    retry_on_failure:
      enabled: true
      max_elapsed_time: 0
    operators:
      - type: json_parser
        parse_from: body
        parse_to: attributes
        timestamp:
          parse_from: attributes.timestamp
          layout: '%Y-%m-%dT%H:%M:%S.%LZ'
      - type: add
        field: attributes["log.source"]
        value: qss_observations
    # One JSON object plus newline is capped at 256 KiB by the exporter.
    max_log_size: 1MiB
```

`delete_after_read: true` requires the Collector file-deletion feature gate
(for the deployed Collector version, enable `+filelog.allowFileDeletion`).
The receiver must retry indefinitely while the downstream queue is unavailable;
otherwise a deleted file can be acknowledged before durable delivery.

## Persistent cursor

Configure the storage extension and reference it from the receiver and the
OTLP sending queue. The storage directory must be outside the observation glob
and on persistent disk:

```yaml
extensions:
  file_storage/qss_observation_cursor:
    directory: /var/lib/qss-exporter/otel-storage
    timeout: 1s
    compaction:
      on_start: true
      on_rebound: true

service:
  extensions: [file_storage/qss_observation_cursor]
  pipelines:
    logs/qss_observations:
      receivers: [filelog/qss_observations]
      exporters: [otlphttp/aether]
```

The cursor makes restart offsets durable. Aether should keep its sending queue
on the same storage extension and retain retry-on-failure semantics.

## Optional syslog receiver

When `collectors.syslog.enabled = true`, syslog is a **separate** product and a
separate directory. It is not part of the observation ClickHouse stream:

```yaml
receivers:
  filelog/qss_syslog:
    include:
      - /var/lib/qss-exporter/syslog/*.ndjson
    exclude:
      - /var/lib/qss-exporter/syslog/*.tmp
      - /var/lib/qss-exporter/syslog/quarantine/*
    start_at: beginning
    storage: file_storage/qss_observation_cursor
    delete_after_read: true
    operators:
      - type: json_parser
        parse_from: body
        parse_to: attributes
      - type: add
        field: attributes["log.source"]
        value: qss_syslog
```

Route `qss_syslog` to the estate log/Loki pipeline, not the observation
ClickHouse table. Syslog messages may contain MACs and IPs and are therefore
not promised to be redacted like metric labels. The syslog writer applies the
configured line cap; the same exporter-wide guarantee applies: every NDJSON
record, including the newline, is **at most 256 KiB**.

Aether owns deployment details (feature gates, OTLP endpoint, retention,
security, and routing). The repository contract is the sealed filename glob,
JSON parser, durable cursor, delete-after-read behavior, and record-size bound.
