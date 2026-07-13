# qss-exporter

A Prometheus exporter and sealed-NDJSON observation pipeline for QNAP QSS switches.

This exporter connects to a QNAP QSW switch over the QSS REST API v2,
collects device identity, sensors, port statistics/status, SFP DDM, cable
diagnostics, FEC, LAG, LLDP, and MAC FDB data, and exposes Prometheus metrics
plus sealed NDJSON observations for an OTel filelog receiver.

## Scope

This is the read-only exporter described in [`REQUIREMENTS.md`](REQUIREMENTS.md).
Detailed contracts live under [`docs/`](docs/):

- [`docs/metrics.md`](docs/metrics.md) — metric names, types, labels, and absence semantics
- [`docs/observations.md`](docs/observations.md) — NDJSON observation schema v1
- [`docs/calibration.md`](docs/calibration.md) — flips to perform after real-device fixture capture
- [`docs/fixture-capture.md`](docs/fixture-capture.md) — operator runbook for capturing fixtures
- [`docs/otel-contract.md`](docs/otel-contract.md) — OTel filelog receiver reference

## Fixture disclaimer

All parsing in this repository is developed against hand-authored fixtures. It
does not require access to a live switch at build or test time. Before deploying
against a real QSW-M3216R-8S8T, run `scripts/capture-fixtures.sh` against the
device and work through `docs/calibration.md`.

## License

MIT OR Apache-2.0
