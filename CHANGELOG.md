# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Phase 8 documentation and the full commented `examples/qss-exporter.toml`
  configuration.
- Complete Prometheus metric, NDJSON observation, calibration, fixture-capture,
  and OTel filelog contracts for qss-exporter.
- Build, run, check, fixture, and scope guidance in `README.md`.

### Completed phases

- Phase 0: crate scaffold, release/build metadata, dependency policy, and
  repository hooks.
- Phase 1: CLI, bounded error classes, clock, typed configuration, validation,
  and credential loading.
- Phase 2: QSS endpoint table, session/client layer, fixture client, and
  fixture-capture script.
- Phase 3: metrics infrastructure, HTTP health/readiness endpoints, startup
  gates, scheduler, watchdog, and shutdown.
- Phase 4: schema-v1 observations, deterministic IDs, state store, sealing,
  quarantine, emergency recovery, and delivery metrics.
- Phase 5: device, sensor, port, SFP, cable, FEC, LACP, LLDP, and MAC-FDB
  collectors with bounded observations.
- Phase 6: device-contacting `check` command and its result contract.
- Phase 7: binary wiring and fixture-driven end-to-end integration tests.
- Phase 8: metric, observation, calibration, fixture-capture, and OTel
  contracts, README guidance, and the commented example configuration.
- Phase 9: optional, default-off syslog collector with a rotation-aware cursor,
  bounded severity mapping, its own sealed NDJSON stream, and three counters.
- Phase 10: reproducible Nix flake (fenix-pinned Rust 1.97.0) and GitLab CI
  covering format, clippy, unit and e2e tests, dependency policy, and release.
