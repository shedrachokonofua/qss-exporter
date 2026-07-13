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

### Fixed

On-device validation against a live QNAP QSW-M3216R-8S8T (QSS REST API v2)
corrected DTOs, renderers, and fixtures that were guessed device-blind. The
`check` command passes and a live `/metrics` scrape renders every family:

- `mac_fdb`: the FDB element carries VLAN and MAC in a composite `key` array
  (`[vlan, mac]`) with port/type/dynamic in `val`; the collector previously
  looked for `MacAddr` inside `val` and produced an empty table. It now reads
  the composite key (verified: 76 live entries).
- `cable`: the endpoint reports SFP media (`CableSpeed`/`CableType`), not copper
  TDR (`Status`/`Length`). Now emits `qss_port_cable_info{port,cable_type,cable_speed}`.
- `fec`: the endpoint reports `NegotiationType`, not corrected/uncorrected
  counters. Now emits `qss_port_fec_info{port,negotiation_type}` (absent when
  empty, as on the live switch).
- `lacp`: group values are `ActiveMembers`/`StandbyMembers`/`AggrMode`/
  `InterfaceIndex`, not a `Members` array. Now emits `qss_lacp_active_members`,
  `qss_lacp_standby_members`, and `qss_lacp_aggr_mode`.
- `port_status`: parse and emit `qss_port_speed_mbps` and `qss_port_full_duplex`
  from `Speed`/`FullDuplexStatus` (speed verified as Mbps).
- `syslog`: the message field is `Event`; added the alias plus `Facility`/`Tag`
  capture.
- Runtime startup gate: `preflight` now unwraps the QSS `{error_code, result}`
  envelope when reading `/api/about` `ApiVersion`, matching the collector parse
  path (previously failed against the live device).
- All fixtures regenerated from sanitized live captures.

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
