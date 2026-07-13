# qss-exporter

`qss-exporter` is a read-only Prometheus exporter and sealed-NDJSON
observation pipeline for the QNAP QSW-M3216R-8S8T. It runs on the monitoring
host, talks to the switch's QSS REST API v2 over one authenticated HTTPS
session, caches each collector snapshot, and serves `/metrics`, `/healthz`,
`/readyz`, and a small status page. Device identity, LLDP topology, and the
full MAC forwarding table are delivered as bounded schema-v1 observations for
an OTel filelog receiver.

## Build and test

The repository has no device dependency. Hand-authored fixtures under
`tests/fixtures/` make normal builds and tests hermetic:

```bash
cargo build
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo fmt --check
```

The release profile enables LTO and symbol stripping for the single
`qss-exporter` binary.

## Configure and run

Start with [`examples/qss-exporter.toml`](examples/qss-exporter.toml), copy it
to `/etc/qss-exporter/config.toml`, and set the switch URL, instance,
credential-file paths, TLS certificate, and state/observation directories.
Systemd deployments should provide `qss-username` and `qss-password` with
`LoadCredential=` rather than putting secrets in TOML. The pinned CA file can
be captured by step 2 of [`scripts/capture-fixtures.sh`](scripts/capture-fixtures.sh).

Run with the default config path:

```bash
qss-exporter
```

Or select a config explicitly:

```bash
qss-exporter --config /etc/qss-exporter/config.toml
qss-exporter --version
```

Startup validates configuration and credentials, acquires the state lock,
binds the listener, performs the QSS v2/version/login/readiness gate, and only
then starts collectors. `/readyz` is 503 until that remote gate succeeds.
Shutdown exits the QSS session best-effort and drains observations within the
configured timeout.

## Check mode

`check` is read-only with respect to the switch and does not start collectors,
acquire the process lock, or write observation records. It does contact the
configured device and reports one `ok:`, `FAIL:`, or `skip:` line per check:

```bash
qss-exporter check --config /etc/qss-exporter/config.toml
```

The command exits 0 only when no check fails, 1 for failed checks, and 2 for
usage errors. Running it against the example without credential files or a
reachable switch is expected to produce actionable `FAIL:` lines and no
`.ndjson` output.

## Documentation

* [`docs/metrics.md`](docs/metrics.md) — complete metric names, types, labels,
  endpoints, and freshness/absence rules
* [`docs/observations.md`](docs/observations.md) — NDJSON schema v1, IDs,
  transitions, caps, sealing, and delivery recovery
* [`docs/calibration.md`](docs/calibration.md) — evidence-backed flips for
  counters, units, speed, guessed schemas, and authentication
* [`docs/fixture-capture.md`](docs/fixture-capture.md) — live fixture capture
  and calibration evidence map
* [`docs/otel-contract.md`](docs/otel-contract.md) — OTel filelog receiver and
  persistent-cursor reference
* [`REQUIREMENTS.md`](REQUIREMENTS.md) — product and security requirements

## Live-device validation

Originally developed device-blind, the exporter has now been validated against a
live QNAP QSW-M3216R-8S8T (QSS REST API v2 over HTTPS). `qss-exporter check`
exits 0 — every endpoint authenticates, reads, and parses — and a live
`/metrics` scrape renders every family with real values (MAC FDB, per-port
speed/duplex, SFP DDM, LACP, LLDP, sensors). Fixtures and DTOs were corrected to
the verified wire shapes; see `CHANGELOG.md` for the specific fixes. Remaining
deployment-side items: pin the switch CA (`tls_insecure` is only for the
validation run) and confirm the `_raw` DDM unit scales in `docs/calibration.md`.

## Scope boundary (§18)

The v1 service is read-only and emits Prometheus metrics plus OTel-compatible
NDJSON; it does not mutate the switch, expose an ARP/uptime collector before a
capture proves those endpoints, or ship a direct Loki client, and optional
syslog delivery is off by default.

## License

MIT OR Apache-2.0
