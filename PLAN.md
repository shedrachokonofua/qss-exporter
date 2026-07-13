# qss-exporter — Full Implementation Plan

## Context

Implement the complete `qss-exporter` Rust service specified in `REQUIREMENTS.md` (repo root; the repo contains only that file today — not even a git repo yet). It is a read-only Prometheus exporter + NDJSON observation producer for the QNAP QSW-M3216R-8S8T switch (QSS REST API v2 over HTTPS, JWT session), running remotely on `monitoring-stack`. Scope is REQUIREMENTS §7.1: runtime, config, health endpoints, session management, collectors for every §8 probe-reachable source (device identity, sensors, port statistics, port status, SFP DDM, cable diagnostics, FEC, LAG, LLDP, MAC FDB), bounded observations, `check`, docs, example config, Nix flake, CI. The optional syslog collector (§9.15) ships default-off in the final phase, delivering NDJSON files for an OTel filelog receiver (user chose OTel-style delivery over a direct Loki client).

The sibling repo `../vyos-exporter` is the blueprint: same author, same estate, same observation schema (v1), same runtime discipline. **Where this plan says "port `<file>` from vyos-exporter", copy that file's code and apply exactly the listed changes** — do not redesign working code. Its `PLAN.md` and source are readable at `../vyos-exporter/`.

**The implementer has NO access to the live switch.** All parsing is developed against hand-authored fixtures built from the verified response shapes in REQUIREMENTS §8. Shapes marked `unverified — guessed` below are deliberate: implement them exactly as written; the repo ships a fixture-capture runbook (`docs/fixture-capture.md` + `scripts/capture-fixtures.sh`) the operator runs against the device later, and `docs/calibration.md` lists every follow-up flip. Everything must build and test on any host — no code requires Linux, systemd, root, or the device at test time.

## How to use this plan

- **First action (before Phase 0):** `git init -b main` in the repo root, copy this plan file verbatim to `PLAN.md`, then `git add REQUIREMENTS.md PLAN.md && git commit -m "docs: requirements and implementation plan"`. Thereafter commit at the end of every completed phase with a `<phase>: <summary>` message. (No remote exists yet — do not push.)
- Execute phases in order. After every phase: `cargo build && cargo test && cargo clippy --all-targets --all-features -- -D warnings && cargo fmt --check` must pass.
- Exact names given here (metrics, config keys, error classes, endpoint names, field names, CLI flags) are the contract — do not rename them.
- Items marked `unverified — guessed; fixture-capture settles` are schema guesses isolated to one parser + one fixture each. Implement them exactly as written; do not redesign around them, and do not silently widen or narrow them.
- Do not add features, endpoints, CLI flags, config keys, or metrics beyond those listed.
- The rule from REQUIREMENTS §1a is binding: unverified counter semantics ⇒ emit gauge (no `_total`); unverified units ⇒ metric name gets a `_raw` suffix, never a guessed unit suffix.

## Performance & idiom standards — binding rules

Adopt `../vyos-exporter/PLAN.md` "Performance & idiom standards (H2 2026)" **verbatim as binding rules for this repo**, with these deltas:

- Release profile identical (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "unwind"` — unwind kept deliberately for collector isolation; do not change to abort).
- Tokio runtime built explicitly in `main.rs`: `worker_threads(2)`, `max_blocking_threads(4)`, `thread_name("qss-exporter")`, `enable_all()`.
- Measured targets (release artifact): stripped binary ≤ 20 MiB (reqwest+rustls costs ~5 MiB over the vyos baseline); idle RSS ≤ 40 MiB on Linux (REQUIREMENTS §17 allows 64); `/metrics` render < 10 ms.
- Lints identical: clippy `unwrap_used`/`expect_used`/`dbg_macro` deny, `uninlined_format_args`/`redundant_clone` warn; `#![forbid(unsafe_code)]` in `lib.rs`; no `Regex`, no `clap`, no `anyhow`, no `Box<dyn Error>` in lib code.
- `Arc<str>` for repeated owned strings; `&'static str` for metric/label/error-class constants; parse `serde_json::from_slice` on payload bytes; `ArcSwapOption` snapshot caches — no locks on the scrape path.

## Global conventions

- Single binary crate `qss-exporter` (lib `qss_exporter` + thin `src/main.rs`), edition 2024, `license = "MIT OR Apache-2.0"`, description "Prometheus exporter and NDJSON observation pipeline for QNAP QSS switches".
- All timestamps UTC, RFC3339 millisecond precision (`chrono` `SecondsFormat::Millis`), via the injected `Clock` trait (port `src/clock.rs` from vyos-exporter unchanged: `Clock`, `SystemClock`, `FakeClock`).
- **Bounded error-class vocabulary** — exactly these strings, used for `result`/`error_class` labels and snapshot control records:
  `ok`, `timeout`, `connect`, `auth`, `http_status`, `api_error`, `parse`, `version_unsupported`, `too_large`, `io`, `internal`.
  (`connect` covers TCP and TLS handshake failures — the detail text distinguishes; `auth` = HTTP 401/403 or QSS auth-error body after the single re-login; `http_status` = other non-2xx; `api_error` = envelope `error_code != 200` that is not auth-classified.)
- Log via `tracing`; JSON when stdout is not a TTY, pretty otherwise. Never log response bodies at `info`+; body snippets only at `trace`, truncated to 512 bytes. The JWT, username, and password are NEVER logged, never in metrics, never in observation attributes, never in error details.
- **Label policy (REQUIREMENTS §11):** no MAC, IP, hostname, serial, VLAN id, neighbor identity, or free-form device string as a metric label. Every label value comes from a closed set defined in this plan (`port` "1"–"24", `kind`, `sensor`, `fan`, `lag` "1"–"8", `state`, `collector`, `endpoint`, `result`). Unknown enum input → `other`.
- **Port model** (`src/domain/ports.rs`, new — no existing equivalent): physical layout is fixed by REQUIREMENTS §8.13.
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum PortKind { Rj45, Sfp28, Lag }
  impl PortKind { pub fn as_str(self) -> &'static str /* "rj45" | "sfp28" | "lag" */ }
  /// 1..=8 → Rj45 (10GBASE-T), 9..=16 → Sfp28 (25G), 17..=24 → Lag, else None.
  pub fn port_kind(port: u8) -> Option<PortKind>;
  /// Parses an array-element `key` field: trims, takes the trailing decimal integer
  /// (accepts "7", "Port 7", "port7"). None if no digits or value 0 or > 64.
  pub fn parse_port_key(key: &str) -> Option<u8>;
  ```
  `port` label = the port number as string. LAG *groups* (from `lacp/group/status`, keys "1"–"8") use the `lag` label = group number string, distinct from ports 17–24.
- **QSS response envelope:** login verifiably returns `{"error_code":200,"result":<T>}` (§8.13); whether data GETs are enveloped is `unverified — guessed; fixture-capture settles`. The shared fetch helper handles both (Phase 5 preamble). Fixtures are authored as **bare** payloads; one unit test exercises the enveloped path by wrapping a fixture.

## Dependencies (Cargo.toml) — closed set

Latest compatible versions via `cargo add`; commit `Cargo.lock` + `rust-toolchain.toml` (pin the concrete stable reported by `rustc --version`) in Phase 0. These crates and no alternatives:

| Purpose | Crate |
|---|---|
| async runtime | `tokio` (features `rt-multi-thread`, `macros`, `net`, `fs`, `io-util`, `time`, `signal`, `sync` — NOT `full`, no `process`) |
| HTTP server | `axum` (default-features = false, features `http1`, `tokio`) |
| HTTP client | `reqwest` (default-features = false, features `json`, `rustls-tls-manual-roots`) |
| base64 (login body) | `base64` |
| serde | `serde` (`derive`, `rc`), `serde_json`, `toml` |
| metrics | `prometheus-client` |
| snapshot cache | `arc-swap` |
| logging | `tracing`, `tracing-subscriber` (features `json`, `env-filter`) |
| errors | `thiserror` |
| time | `chrono` (default-features = false, features `clock`, `serde`, `std`) |
| ids | `ulid`, `sha2`, `hex` |
| systemd notify | `sd-notify` |
| flock / dir fsync | `rustix` (features `fs`) |
| jitter | `fastrand` |
| dyn async traits | `async-trait` |
| humantime TOML durations | `humantime-serde` |
| dev-deps | `tempfile`, `proptest` |

No `openssl` (rustls only), no `jsonwebtoken` (the JWT is an opaque bearer string — never parsed), no `regex`, no `clap`, no `anyhow`, no Loki client.

## Module layout (create exactly this tree)

```text
src/
  main.rs            # arg parse (run | check | --version), explicit runtime builder, dispatch
  lib.rs             # #![forbid(unsafe_code)] + pub mod declarations
  cli.rs             # port from vyos-exporter src/cli.rs; default config /etc/qss-exporter/config.toml
  config.rs          # typed Config + validation (schema below)
  error.rs           # ErrorClass enum (11 classes above) + per-layer errors
  clock.rs           # port from vyos-exporter unchanged
  runtime.rs         # startup gates, flock, scheduler, watchdog, shutdown (port + deltas, Phase 3)
  check.rs           # `check` subcommand (device-contacting, Phase 6)
  api/
    mod.rs           # ApiClient trait, Payload, ApiError
    endpoints.rs     # the compiled endpoint table (ALL URL paths live here)
    session.rs       # SessionManager: login/re-login/exit, token cache, base64
    client.rs        # ProductionClient: reqwest, TLS trust, semaphore, min-spacing, auth retry
    fixtures.rs      # FixtureClient (cfg(any(test, feature = "fixtures")))
  domain/
    mod.rs
    observation.rs   # port from vyos-exporter (vocabulary deltas, Phase 4)
    snapshot.rs      # port unchanged
    identity.rs      # port unchanged (same derive_observation_id algorithm)
    ports.rs         # PortKind, port_kind, parse_port_key (above)
  collectors/
    mod.rs           # Collector trait, CollectorCtx, fetch helpers (Phase 5 preamble)
    device_info.rs   # about + system/board + system/info
    sensor.rs        # system/sensor
    port_stats.rs    # ports/statistics
    port_status.rs   # ports/status
    ddm.rs           # ports/ddm/status
    cable.rs         # ports/cable/status
    fec.rs           # ports/fec
    lacp.rs          # lacp/group/status + lacp/info
    lldp.rs          # lldp/neighbors/status
    mac_fdb.rs       # mac/fdb/status
    syslog.rs        # system/syslog (Phase 9, default-off)
  outputs/
    mod.rs
    http.rs          # port from vyos-exporter unchanged (routes /metrics /healthz /readyz /)
    prometheus.rs    # port + qss deltas (self-metric names, session metrics, DataAgeRender)
    observations.rs  # port unchanged (DeliveryHandle, WriteError)
    ndjson.rs        # port unchanged (reused-buffer line encoding, 256 KiB line cap)
    delivery_files.rs# port unchanged (staging/seal/recovery/emergency actor)
    state_store.rs   # port unchanged (PrevState<T>, atomic store)
tests/
  fixtures/          # per-endpoint fixture files (Phase 5)
  common/mod.rs      # e2e harness (runtime bring-up with FixtureClient)
  e2e_metrics.rs     # flat files: each its own integration-test target
  e2e_observations.rs
  e2e_isolation.rs
  e2e_shutdown.rs
  e2e_restart_no_phantom_events.rs
  e2e_emergency.rs
  e2e_session.rs     # ProductionClient against a local axum mock (login/relogin/exit)
docs/
  metrics.md         # public metric contract
  observations.md    # NDJSON schema v1 + qss vocabulary
  calibration.md     # every deferred flip: evidence needed → exact code change
  fixture-capture.md # operator runbook (the "prompt" for gathering fixtures)
  otel-contract.md   # brief filelog-receiver reference for observation + syslog dirs
examples/
  qss-exporter.toml  # full example config
scripts/
  capture-fixtures.sh
```

---

## Phase 0 — Scaffold

1. `git init -b main` (if not done); `cargo init --name qss-exporter`; set `edition = "2024"`, `rust-version` = current stable, license, description; `[lib] name = "qss_exporter"`.
2. Add all dependencies from the closed table with the exact feature trims; commit `Cargo.lock` and `rust-toolchain.toml`. Add the `[profile.release]` block and `[lints.clippy]` block copied from `../vyos-exporter/Cargo.toml`. Add feature `fixtures = []`.
3. `build.rs`: copy `../vyos-exporter/build.rs`, rename emitted vars to `QSS_EXPORTER_GIT_REV` / `QSS_EXPORTER_BUILD_VERSION`. `--version` output, exactly two lines:
   ```text
   qss-exporter <version> (<git-rev>)
   observation schema 1
   ```
4. Copy verbatim from `../vyos-exporter/`: `rustfmt.toml`, `deny.toml`, `.gitignore`, `.githooks/pre-push`, `LICENSE-MIT`, `LICENSE-APACHE`. `CHANGELOG.md` with `## Unreleased`; `README.md` stub (one paragraph + pointers to REQUIREMENTS.md, docs/, and the no-device fixture disclaimer).
5. Create the empty module tree per the layout (each file a `//!` one-liner) so the crate compiles.

## Phase 1 — CLI, errors, clock, config

### cli.rs
Port `../vyos-exporter/src/cli.rs` (hand-rolled `std::env::args()` parse; `Command::{Run,Check,Version}`; exit 2 on bad usage). Change only the default config path to `/etc/qss-exporter/config.toml` and the usage string binary name.

### error.rs
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass { Ok, Timeout, Connect, Auth, HttpStatus, ApiError, Parse, VersionUnsupported, TooLarge, Io, Internal }
impl ErrorClass { pub fn as_str(self) -> &'static str { /* the 11 bounded strings */ } }
```
Every layer error type exposes `fn class(&self) -> ErrorClass`.

### clock.rs
Port from vyos-exporter unchanged.

### config.rs
Typed structs, `#[serde(deny_unknown_fields)]` on every table, durations via `humantime_serde`. Full schema (defaults in parentheses):

```toml
[server]
listen = "127.0.0.1:9343"            # SocketAddr (default "127.0.0.1:9343")
shutdown_timeout = "15s"             # (15s)

[switch]
instance = "rack-switch"             # REQUIRED, non-empty, [A-Za-z0-9_.-]+
url = "https://192.168.2.221"        # REQUIRED; scheme https:// (http:// only when insecure_http)
username_file = "/run/credentials/qss-exporter.service/qss-username"  # REQUIRED
password_file = "/run/credentials/qss-exporter.service/qss-password"  # REQUIRED
tls_ca_file = "/etc/qss-exporter/switch-ca.pem"  # REQUIRED unless tls_insecure or insecure_http
tls_insecure = false                 # explicit accepted-risk: accept any cert; logged at WARN on startup
insecure_http = false                # tests/dev only; permits http:// url; logged at WARN
request_timeout = "10s"              # per-request (10s)
max_in_flight = 1                    # (1), 1..=4   — REQUIREMENTS §3.4
min_request_spacing = "200ms"        # (200ms), 0..=5s
state_directory = "/var/lib/qss-exporter"        # REQUIRED

[observations]                       # identical semantics to vyos-exporter
enabled = true                       # (true)
directory = "/var/lib/qss-exporter/observations" # REQUIRED when enabled
staging_suffix = ".tmp"              # (".tmp")
sealed_suffix = ".ndjson"            # (".ndjson")
max_records_per_file = 5000          # (5000), 1..=1_000_000
max_open_duration = "30s"            # (30s)
emergency_max_age = "7d"             # (7d)
emergency_max_bytes = 268435456      # (256 MiB), >= 1 MiB

# every collector table: enabled (bool), interval (Duration), timeout (Duration, default = min(interval, 30s))
[collectors.device_info]  # enabled=true,  interval="5m"
[collectors.sensor]       # enabled=true,  interval="30s"
[collectors.port_stats]   # enabled=true,  interval="30s"
[collectors.port_status]  # enabled=true,  interval="30s"
[collectors.ddm]          # enabled=true,  interval="30s"
[collectors.cable]        # enabled=true,  interval="5m"
[collectors.fec]          # enabled=true,  interval="2m"
[collectors.lacp]         # enabled=true,  interval="5m"
[collectors.lldp]         # enabled=true,  interval="2m"
[collectors.mac_fdb]      # enabled=true,  interval="2m"
[collectors.syslog]       # enabled=false, interval="1m", directory="" (REQUIRED non-empty when enabled), max_line_bytes=2048, max_entries_per_cycle=500
```

Validation (fatal, aggregated into one report listing all problems): unknown keys anywhere; empty/invalid-charset `instance`; `url` scheme not `https` (unless `insecure_http`); `url` has a path component other than `/` (reject — endpoint paths are appended); missing `tls_ca_file` when scheme is https and `tls_insecure` is false; `server.listen` unspecified address (`0.0.0.0`/`::`) rejected ("listen must be loopback or a specific internal address"); interval < 1s or > 24h; timeout > interval; `max_in_flight` out of 1..=4; `min_request_spacing` > 5s; observation suffix rules (start with `.`, distinct); `emergency_max_bytes` < 1 MiB; `observations.enabled && directory` empty; `collectors.syslog.enabled && directory` empty. Credential-file *readability* is NOT checked here (runtime/check behavior), only non-empty path shape.

Credential loading (a `Credentials::load(&SwitchConfig) -> Result<Credentials, ConfigError>` helper, called at runtime gate and by `check`): read both files, trim one trailing `\n`/`\r\n`, reject empty content. Never log contents.

Tests: full `examples/qss-exporter.toml` parses; each validation rule has a failing case; unknown key rejected.

## Phase 2 — API client layer

### api/endpoints.rs — the compiled endpoint table
Every remote read is a `static Endpoint`. Nothing outside this file contains a URL path.

```rust
pub struct Endpoint {
    pub name: &'static str,       // also the fixture filename stem
    pub path: &'static str,       // appended to switch.url
    pub auth: bool,               // false = no Bearer header
    pub max_bytes: usize,         // response cap; exceeding → ApiError::TooLarge
}
```

| name | path | auth | cap |
|---|---|---|---|
| `about` | `/api/about` | no | 64 KiB |
| `system_board` | `/api/v2/system/board` | yes | 64 KiB |
| `system_info` | `/api/v2/system/info` | yes | 64 KiB |
| `system_sensor` | `/api/v2/system/sensor` | yes | 64 KiB |
| `ports_statistics` | `/api/v2/ports/statistics` | yes | 1 MiB |
| `ports_status` | `/api/v2/ports/status` | yes | 1 MiB |
| `ports_ddm` | `/api/v2/ports/ddm/status` | yes | 256 KiB |
| `ports_cable` | `/api/v2/ports/cable/status` | yes | 256 KiB |
| `ports_fec` | `/api/v2/ports/fec` | yes | 256 KiB |
| `lacp_group` | `/api/v2/lacp/group/status` | yes | 256 KiB |
| `lacp_info` | `/api/v2/lacp/info` | yes | 64 KiB |
| `lldp_neighbors` | `/api/v2/lldp/neighbors/status` | yes | 1 MiB |
| `mac_fdb` | `/api/v2/mac/fdb/status` | yes | 4 MiB |
| `system_syslog` | `/api/v2/system/syslog` | yes | 8 MiB |

Login/exit POST paths are constants in `session.rs`: `/api/v2/users/login`, `/api/v2/users/exit`. ARP/uptime endpoints are deliberately NOT in the table (probe-to-ship, §7.2) — they enter only after the operator's capture proves them populated (docs/calibration.md item).

### api/mod.rs
```rust
pub struct Payload { pub bytes: Vec<u8>, pub endpoint: &'static str, pub started_at: DateTime<Utc>, pub duration: Duration }

#[async_trait]
pub trait ApiClient: Send + Sync + 'static {
    /// Version detect + login. FixtureClient: Ok(()).
    async fn preflight(&self) -> Result<(), ApiError>;
    async fn get(&self, ep: &'static Endpoint) -> Result<Payload, ApiError>;
    /// Best-effort users/exit (2 s timeout). FixtureClient: no-op.
    async fn close(&self);
}
```
`ApiError` variants (each with `class()`): `Timeout`, `Connect(String)` (TCP+TLS; detail sanitized, no URL creds), `Auth(String)`, `HttpStatus(u16)`, `ApiEnvelope { code: i64 }`, `TooLarge`, `VersionUnsupported(String)`, `Io(String)`, `Internal(String)`.

### api/session.rs — SessionManager
Owned by `ProductionClient`. Holds `token: tokio::sync::RwLock<Option<Arc<str>>>` and `login_gate: tokio::sync::Mutex<()>`.

- `encode_password(plain: &str) -> String` = `base64::engine::general_purpose::STANDARD.encode(plain)` (standard alphabet WITH padding — `unverified — candidate per §22`; isolated here, one-line flip).
- `login()`: POST `{"username": <user>, "password": <encoded>}` (exact JSON keys, §8.13) to `/api/v2/users/login`, no Bearer; parse `{"error_code": i64, "result": String}`. `error_code == 200` → store token, set `session_logged_in` gauge 1, `logins_total{ok}`. Else `ApiError::Auth`, `logins_total{auth}`; transport errors map per class.
- `relogin_once(seen: &Arc<str>)`: acquire `login_gate`; if current token != `seen` another task already refreshed — return it; else `login()`, increment `relogins_total`.
- `exit()`: POST `/api/v2/users/exit` with Bearer, 2 s timeout, best-effort (`warn` on failure); clear token, gauge 0.
- JWT is opaque; lifetime unknown (§22) — no proactive refresh, reactive-only (the relogin path).

### api/client.rs — ProductionClient
Construction (`ProductionClient::new(config, credentials, self_metrics) -> Result<Self, ApiError>`):
- `reqwest::Client` builder: `timeout(request_timeout)`, `redirect(Policy::none())`, `http1_only()`. TLS: `tls_ca_file` present → `tls_built_in_root_certs(false)` + `add_root_certificate(Certificate::from_pem(&fs::read(ca_file)?)?)` (the device's self-signed cert acts as its own trust root — §3.6 "explicitly trust"); `tls_insecure` → `danger_accept_invalid_certs(true)` + one startup `warn!`.
- `Semaphore::new(max_in_flight)`; spacing gate `tokio::sync::Mutex<tokio::time::Instant>` (hold lock through the sleep so spacing serializes: lock → `sleep_until(next)` if future → set `next = now + min_request_spacing` → unlock).

`get(ep)` algorithm:
1. Acquire semaphore permit (held to end), then pass the spacing gate; `inflight_requests` gauge +1 (guard on drop).
2. If `ep.auth`: read token (login via `relogin_once` path if `None`).
3. Send GET `url + ep.path` (+ `Authorization: Bearer <token>` when auth). Stream body via `resp.chunk()` into a `Vec<u8>` pre-sized 8 KiB; exceeding `ep.max_bytes` → drain-and-discard to EOF, `TooLarge`.
4. Auth detection, at most ONE relogin per `get` call (a `bool` once-flag): HTTP 401/403 → relogin + retry from step 1's spacing gate (permit kept). Additionally **body peek**: status 2xx, body ≤ 4096 bytes, contains `"error_code"` → parse `struct Peek { error_code: i64 }` (parse failure ⇒ no peek action); `error_code` ∈ `AUTH_BODY_CODES` (`const AUTH_BODY_CODES: &[i64] = &[401];` — `unverified — candidate; fixture-capture settles`) → same relogin+retry. Second auth failure → `ApiError::Auth`.
5. Other non-2xx → `HttpStatus(code)`. Record `api_requests_total{endpoint, result=class}` and the duration histogram on every outcome.

`preflight()`: GET `about` (unauth) → parse `{"ApiVersion": String, ...}` → `!= "v2"` ⇒ `VersionUnsupported` (fatal at startup, §9.2); then `session.login()`.
`close()` = `session.exit()`.

No retry inside the client beyond the auth path. Transient retry policy lives in collectors: single retry after 500 ms + `fastrand` jitter for classes `timeout`/`connect` only; all other classes fail the cycle immediately.

### api/fixtures.rs — FixtureClient
Port the shape of `../vyos-exporter/src/sources/fixtures.rs`: root `tests/fixtures/`, `get` reads `<root>/<ep.name>.json` (missing → `Connect("fixture not found")`), overrides `with_payload(name, bytes)`, `with_error(name, ApiError)`, `with_delay(name, Duration)`. `preflight` → `Ok(())`, `close` → no-op. `cfg(any(test, feature = "fixtures"))`.

### scripts/capture-fixtures.sh + docs/fixture-capture.md
Write both now (they encode the endpoint list; keep in sync with `endpoints.rs`). The script is the operator runbook — the implementer never runs it.

`capture-fixtures.sh` (bash, `set -euo pipefail`; requires `curl`, `jq`, `openssl`, `base64`):
1. Inputs via env: `QSS_HOST` (default `192.168.2.221`), `QSS_USERNAME`, `QSS_PASSWORD` (required), `OUT` (default `tests/fixtures/live`).
2. Capture the device cert: `openssl s_client -connect "$QSS_HOST:443" -showcerts </dev/null 2>/dev/null | openssl x509 > "$OUT/switch-ca.pem"`.
3. `curl -sk "https://$QSS_HOST/api/about"` → `about.json`.
4. Login: `curl -sk -X POST -H 'Content-Type: application/json' -d "{\"username\":\"$QSS_USERNAME\",\"password\":\"$(printf %s "$QSS_PASSWORD" | base64 -w0)\"}" https://$QSS_HOST/api/v2/users/login` → extract `.result` as JWT (file `login.raw.json` saved with the token value replaced by `"REDACTED"` via jq).
5. For every authed endpoint in the table (same names): `curl -sk -H "Authorization: Bearer $JWT" ...` → `$OUT/<name>.json`.
6. Calibration extras: second `ports_statistics` capture 60 s later → `ports_statistics.t+60.json`; probe candidates `arp/table`, `arp/count`, `system/uptime` paths → saved with HTTP status prefix comment file `<name>.status`.
7. `users/exit`; print a summary + reminder that these files contain MACs/serials (keep the repo private or sanitize).

`docs/fixture-capture.md`: how to run it, what each output settles (maps each file to its calibration.md item), and the instruction "copy `$OUT/*.json` over `tests/fixtures/*.json`, run `cargo test`, then work through docs/calibration.md".

Tests: FixtureClient round-trips; ProductionClient covered by `e2e_session.rs` (Phase 7).

## Phase 3 — Metrics, HTTP, runtime skeleton

### outputs/prometheus.rs
Port from `../vyos-exporter/src/outputs/prometheus.rs`. Keep: `CachedSnapshot<T>` (ArcSwapOption, `load_fresh(max_age)`) verbatim; `render(registry, size_hint)` verbatim; typed `EncodeLabelSet` structs with `&'static str` fields. Changes:
- All self-metric names `vyos_exporter_*` → `qss_exporter_*`; same families: `build_info{version,revision}`, `collector_runs` (+`_total` by encoding) `{collector,result}`, `collector_duration_seconds{collector}` (same buckets), `collector_last_success_timestamp_seconds{collector}`, `collector_consecutive_failures{collector}`, the full observation-pipeline set (`observations`, `observation_file_bytes`, `observation_records_written`, `observation_last_write_timestamp_seconds`, `observation_rotations{result}`, `observation_sealed_files`, `observation_sealed_bytes`, `observation_oldest_sealed_age_seconds`, `observation_emergency_deletions`, `observation_data_loss_records`, `observation_staging_quarantined`, `observation_write_failures`, `observation_last_seal_timestamp_seconds`, `observation_staging_files`), `state_store_failures{collector}`.
- Add session/API self-metrics: `qss_exporter_session_logged_in` (gauge 0/1), `qss_exporter_logins` (counter `{result}`), `qss_exporter_relogins` (counter), `qss_exporter_api_requests` (counter `{endpoint,result}` — endpoint values are the static table names), `qss_exporter_api_request_duration_seconds` (histogram, no labels, same buckets), `qss_exporter_inflight_requests` (gauge), `qss_exporter_observations_capped` (counter `{collector}`).
- Add **DataAgeRender** (REQUIREMENTS §9.3/§12): 
  ```rust
  pub trait SnapshotAge: Send + Sync { fn age(&self) -> Option<Duration>; }   // impl for CachedSnapshot<T>
  pub struct DataAgeRender { entries: Vec<(&'static str, Arc<dyn SnapshotAge>)> } // manual Debug
  ```
  one registered `prometheus_client` custom Collector encoding `qss_exporter_collector_data_age_seconds{collector}` per entry with a stored snapshot; keeps publishing while a snapshot exists (even stale — the visibility signal), absent before first success.
- Absence rule (REQUIREMENTS §9.3, decided): every domain render uses `load_fresh(interval * 3)` — after 3 missed intervals the source's domain metrics disappear (absent ≠ zero); `data_age_seconds` and `last_success_timestamp_seconds` remain.

### outputs/http.rs
Port unchanged (routes `/metrics`, `/healthz`, `/readyz`, `/` + 404 fallback; graceful shutdown via watch). Only the `/` HTML title/binary name changes.

### runtime.rs
Port `../vyos-exporter/src/runtime.rs` structure: `RuntimeError`, `RuntimeHandle { local_addr, shutdown_tx, supervisor, _lock }`, `Runtime::start(config, client: Arc<dyn ApiClient>, clock, collectors, registry, self_metrics)`, supervisor loop, watchdog (beat only when live), scheduler with startup jitter `0..min(interval,30s)`, per-cycle `SnapshotMeta`, failed-control-record rule guarded by `meta.submitted`, blind-spot events at 3 consecutive failures, graceful shutdown with one absolute deadline. Deltas:
1. Startup gates order: (1) config validated by caller; (2) create `state_directory` + `state/` 0700; (3) flock `state_directory/lock` (cfg(unix)); (4) load credentials (`Credentials::load`) — **before** any network; (5) if observations enabled: probe/quarantine/spawn delivery actor (unchanged port); (6) bind HTTP listener, don't serve; (7) **remote gate** replacing the vyos `proc_uptime` probe: `client.preflight()` (about + version + login), then one `client.get(SYSTEM_INFO)` + parse — satisfies §9.1 "logged in AND one successful read" before readiness; (8) set ready, spawn HTTP + collector tasks, `sd_notify(READY=1, STATUS=running)`.
   - With `FixtureClient`, gate 7 degenerates to a fixture read — tests stay hermetic. Gate 4 is skipped when the client is a FixtureClient (credentials belong to ProductionClient construction, which happens in `main.rs` before `Runtime::start`; gate 4 therefore moves to `main.rs` — `Runtime::start` receives an already-constructed client and performs gates 2,3,5,6,7,8).
2. Shutdown: after collectors stopped and the delivery actor drained, call `client.close()` (users/exit best-effort) before logging completion.
3. Scheduler unchanged otherwise; `EveryCycle` collectors here are `lldp`, `mac_fdb`, `device_info`.

Tests (port the vyos ones): lock conflict fails before HTTP bind; readyz flips; graceful shutdown completes an in-flight fake collector and calls `close()` (assert via a flag on a test ApiClient); scheduler no-overlap.

## Phase 4 — Observation pipeline (port)

Port these files from `../vyos-exporter/src/` with only the listed changes; their tests port too (tempfile + FakeClock):

- `domain/snapshot.rs`, `domain/identity.rs`, `outputs/ndjson.rs`, `outputs/observations.rs`, `outputs/delivery_files.rs`, `outputs/state_store.rs` — **unchanged** except crate-internal imports and self-metric handle names. Filename format stays `{source_instance}-{unix_millis}-{snapshot_id}-{seq:04}{suffix}`; staging→seal→dir-fsync, rollback, quarantine, 60 s emergency tick, gap-event mechanics identical. The gap event's `source_type` becomes `"qss_exporter"`.
- `domain/observation.rs` — same `ObservationRecord` struct and serialization (schema_version 1, RFC3339-millis, skip-none optionals). Vocabulary deltas (the only decision surface):
  - `source_type` ∈ `"qss_switch" | "qss_lldp" | "qss_fdb" | "qss_exporter"` (+ `"qss_syslog"` in Phase 9).
  - `kind` ∈ `"device" | "topology" | "fdb_entry" | "event" | "snapshot_complete"`.
  - Reuse existing optional fields: `mac_address` (normalized lowercase `aa:bb:cc:dd:ee:ff`), `ip_address` (LLDP mgmt addr), `hostname` (LLDP SystemName), `interface` (local port as `"port9"`), `state`; VLAN goes in `attributes` (never a label, fine as observation payload).
  - `confidence` strings: `"authoritative"` (device identity), `"strong"` (LLDP), `"supporting"` (FDB — REQUIREMENTS §9.13: learned, not authoritative identity).
- Event vocabulary (bounded, exact): `lldp_neighbor_appeared`, `lldp_neighbor_changed`, `lldp_neighbor_disappeared`, `fdb_entry_appeared`, `fdb_entry_moved`, `fdb_entry_disappeared`, `device_identity_changed`, `telemetry_blind_spot_started`, `telemetry_blind_spot_resolved`, `observation_delivery_gap`, `observation_cap_exceeded`.
- **Cap enforcement** (new helper in `collectors/mod.rs`, no vyos equivalent): 
  ```rust
  /// Sort records by identity_key, truncate to cap; when truncated: increment
  /// qss_exporter_observations_capped{collector}, and append one kind="event",
  /// event="observation_cap_exceeded" record (source_type "qss_exporter",
  /// attributes {collector, dropped}) in place of the dropped tail.
  pub fn enforce_cap(records: &mut Vec<ObservationRecord>, cap: usize, collector: &'static str, ...)
  ```
  Caps are consts: `LLDP_CAP = 16` (§9.12), `FDB_CAP = 4096` (§9.13).
- Transition-derivation rule unchanged (state_store module contract): prev exists ∧ prev complete ∧ current complete, else no events; state stored only after successful seal (`EveryCycle` commit ordering identical to vyos).

## Phase 5 — Collectors

### collectors/mod.rs (preamble)
Port `CollectorCtx` (field `runner: Arc<dyn SourceRunner>` → `client: Arc<dyn ApiClient>`), `ObservationPolicy`, `CycleReport`, `CollectorError` (`Source(ApiError)` replaces the command variant), the `Collector` trait verbatim (same six methods), `build_collectors(config, registry, ...)` with the `register!` pattern. Shared helpers:

```rust
#[derive(serde::Deserialize)]
struct Envelope<T> { error_code: i64, result: T }

/// GET + parse. If bytes contain b"\"error_code\"" try Envelope<T> first
/// (error_code != 200 → CollectorError::Api{code}); fall back to bare T.
/// Parse error detail carries endpoint name + serde error, NEVER payload bytes.
pub async fn fetch_json<T: DeserializeOwned>(ctx: &CollectorCtx, ep: &'static Endpoint) -> Result<T, CollectorError>;

/// Single retry after 500ms+jitter for Timeout/Connect classes only.
pub async fn retry_once_if_transient<F, T>(f: F) -> Result<T, CollectorError>;

/// Keyed list shape used by all array endpoints: [{ "key": "N", "val": {...} }]
#[derive(serde::Deserialize)]
pub struct Keyed<T> { pub key: String, pub val: T }

/// First present key from a candidate list (guessed-schema tolerance).
pub fn field<'a>(map: &'a serde_json::Map<String, Value>, names: &[&str]) -> Option<&'a Value>;
/// Coercions for guessed fields: as_u64_lenient (u64 | f64 | numeric string),
/// as_bool_lenient (bool | int!=0 | "up"/"connected"/"enabled" case-insens.), as_str.
```

Every collector: parser unit tests against its fixture (normal, empty, malformed-row, truncated-JSON) + a metrics-encoding golden test (names/types/labels). **Malformed-row policy:** malformed document → cycle fails `parse`. Malformed row in an identity collector (`lldp`, `mac_fdb`) → snapshot `partial`: parsed rows still publish + write under a `status:"partial"` control record, but no transition derivation and no state-store update. Malformed row in a metrics-only collector → row skipped, counted in a `debug` log field, cycle complete.

Fixtures (`tests/fixtures/<endpoint>.json`, authored bare — no envelope): values from REQUIREMENTS §8 verbatim where observed (`about`, `system_board`, `system_info`, `system_sensor`, `ports_statistics` port 1, `ports_ddm` ports 9/14, `lldp_neighbors` the U7-Pro neighbor, `lacp_info`); guessed shapes below for the rest. Add `tests/fixtures/README.md`: "Hand-authored; §8-verified vs guessed noted per file; replace with `scripts/capture-fixtures.sh` output."

### 5.1 collectors/device_info.rs — policy EveryCycle, source_type `qss_switch`
Endpoints: `about` (verified: `{Hostname, Model, Product, ApiVersion}`), `system_board` (verified: `{MacAddr, SerialNumber, ChipId, Model, Product}`), `system_info` (verified: `{hostname, mac}` — lowercase keys).
Domain: `DeviceInfo { hostname, model, product, chip, api_version, serial, mac }`.
Metrics: `qss_device_info{hostname,model,product,chip,api_version} 1` (single series; values device-controlled singletons, sanitized: strip control chars, cap 64 chars). Serial and MAC are NOT labels.
Observation: one `kind="device"` record per cycle: `confidence="authoritative"`, `mac_address` = normalized board MacAddr, `hostname`, attributes `{serial, model, product, chip, api_version}`. identity_key = `serial`; content_key = pipe-joined `mac|hostname|model|product|chip|api_version`.
Event: `device_identity_changed` (state-keyed by serial; attributes prior/new mac+hostname).
Edges: any of the three endpoints failing fails the cycle (identity is cheap and slow-cadence). No uptime signal exists (§8.1) — no boot-time metric; calibration item.

### 5.2 collectors/sensor.rs — MetricsOnly
Endpoint: `system_sensor` (verified [S][U], §8.2). Domain struct with exact optional fields: `CPU, SwitchTemp, MaxSwitchTemp, Fan1Speed..Fan4Speed, FanCount, MinFanRpm, MaxFanRpm, PHY1..PHY8, SYS1..SYS3` (all `Option<f64>`, `#[serde(rename)]` exact key names; fan fields beyond FanCount ignored).
Metrics:
```text
qss_temperature_celsius{sensor}      # sensor = cpu|switch|phy1..phy8|sys1..sys3 (only present fields)
qss_temperature_max_celsius{sensor="switch"}   # MaxSwitchTemp
qss_fan_rpm{fan}                     # fan = "1".."{FanCount}"
qss_fan_rpm_min / qss_fan_rpm_max / qss_fan_count
```
PHY sensors are labeled `phy1..phy8` (sensor index), deliberately NOT `port` — the PHY→port mapping is unverified (§8.2); calibration item.
Edges: missing field → that series absent. Fan speed 0 is a real value (fan-fault alerting is dashboard-side).

### 5.3 collectors/port_stats.rs — MetricsOnly
Endpoint: `ports_statistics` (verified [S]: `Vec<Keyed<PortStats>>`, 24 entries; `PortStats { RxOctets: u64, RxErrors: u64, TxOctets: u64, FCSErrors: u64 }` exact keys).
Metrics — **gauges until [M] is confirmed** (§8.3/§9.7; flip procedure in calibration.md):
```text
qss_port_receive_bytes{port,kind}      # RxOctets
qss_port_transmit_bytes{port,kind}     # TxOctets
qss_port_receive_errors{port,kind}     # RxErrors
qss_port_fcs_errors{port,kind}         # FCSErrors
```
`port` from `parse_port_key(key)` (expected "1".."24" — `unverified — guessed; fixture-capture settles`), `kind` from `port_kind`. Unparsable key → row skipped + debug-logged.
Help text on all four: "raw device counter exported as gauge; monotonicity unconfirmed — rate() after flip to counter".

### 5.4 collectors/port_status.rs — MetricsOnly
Endpoint: `ports_status` ([R] only — whole val shape `unverified — guessed; fixture-capture settles`). Parse `Vec<Keyed<serde_json::Map<String, Value>>>`; per row: link = `as_bool_lenient(field(val, &["Link", "LinkStatus", "Status", "link"]))`.
Metrics: `qss_port_link_up{port,kind}` 0/1, only for rows where a link candidate field resolved. Speed is deliberately NOT emitted (unit + capability-vs-negotiated unresolved, §9.8) — calibration item.
Edges: zero resolvable rows on an otherwise-valid array → cycle fails `version_unsupported` (shape gate: the guess missed; visible, not silent-empty).

### 5.5 collectors/ddm.rs — MetricsOnly
Endpoint: `ports_ddm` (verified [S], §8.5: `Vec<Keyed<Ddm>>` 16 entries; `Ddm { Temperature, Vcc, TxBias, TxPower, RxPower }` all `f64`, exact keys).
Absence rule (§8.5): row is an **empty cage** when all five values == 0.0, or port ∉ 9..=16 → no series (absent, never 0/−inf).
Metrics (per populated SFP port):
```text
qss_sfp_temperature_celsius{port}   # direct, unit verified
qss_sfp_voltage_volts{port}         # Vcc, unit verified
qss_sfp_tx_bias_raw{port}           # unit unconfirmed (plausibly mA) — no unit suffix until [U]
qss_sfp_tx_power_raw{port}          # unit unconfirmed (plausibly mW)
qss_sfp_rx_power_raw{port}
```
Help text on `_raw`: "source unit unconfirmed; see docs/calibration.md". Flip to `_amperes`/`_watts` (or `_dbm`) is a calibration item.

### 5.6 collectors/cable.rs — MetricsOnly
Endpoint: `ports_cable` ([R]; val shape `unverified — guessed; fixture-capture settles`). Parse `Vec<Keyed<Map>>` (16 RJ45 rows); per row:
- status string = `as_str(field(val, &["Status", "Result", "State", "TestResult"]))`, lowercased, mapped to bounded set: contains "ok"/"normal" → `ok`; "open" → `open`; "short" → `short`; "cross" → `crosstalk`; else `other`. Absent → row skipped.
- length = `as_u64_lenient(field(val, &["Length", "CableLength", "CableLen"]))`.
Metrics: `qss_port_cable_state{port,state}` one-hot 1 (only the matched state's series); `qss_port_cable_length_meters{port}` when length present (meters assumed — QSS reports meters; noted in help text).
Edges: same `version_unsupported` shape gate as 5.4 (zero resolvable rows in a non-empty array).

### 5.7 collectors/fec.rs — MetricsOnly
Endpoint: `ports_fec` ([R], 24 entries; val shape `unverified — guessed; fixture-capture settles`). Parse `Vec<Keyed<Map>>`; corrected = `field(val, &["Corrected", "CorrectedErrors", "FecCorrected", "corrected"])`, uncorrected = `field(val, &["Uncorrected", "UncorrectedErrors", "FecUncorrected", "uncorrected"])`, both `as_u64_lenient`.
Metrics (gauges until [M], same rule as 5.3): `qss_port_fec_corrected{port,kind}`, `qss_port_fec_uncorrected{port,kind}`. Rows with neither field → skipped; zero resolvable rows → `version_unsupported` shape gate.

### 5.8 collectors/lacp.rs — MetricsOnly
Endpoints: `lacp_info` (verified [S]: `{StartIndex, MaxPortChannels, MaxPortsPerPortChannel}` ints), `lacp_group` ([R], 8 entries; val shape `unverified — guessed; fixture-capture settles`). Parse groups as `Vec<Keyed<Map>>`; members = first array-valued of `field(val, &["Members", "Ports", "MemberPorts", "member"])`; active count = members whose element (if object) has a truthy `field(&["Active", "Status", "Selected"])`, else `None`.
Metrics: `qss_lag_member_count{lag}` (member array length; `lag` = group key "1".."8"), `qss_lag_active_member_count{lag}` only when member status resolved. `lacp_info` values validate group count (log `warn` if > MaxPortChannels; no metric).
Edges: group with no member array → count 0 (an empty LAG is real). Zero groups → complete, no series.

### 5.9 collectors/lldp.rs — EveryCycle, source_type `qss_lldp`
Endpoint: `lldp_neighbors` (verified [S partial], §8.8): `Vec<Keyed<LldpNeighbor>>`; `LldpNeighbor { ChassisId: String, PortId: String, PortDescription: Option<String>, SystemName: Option<String>, SystemDescription: Option<String>, SystemCapabilities: Option<i64>, ManagementAddress: Option<String> }` exact keys; `key` = local port number.
Metric: `qss_lldp_neighbor_count` (single gauge, total — §9.12 names exactly this; identity never labels).
Observations (cap `LLDP_CAP = 16` via `enforce_cap`): per neighbor `kind="topology"`, `confidence="strong"`, `interface = format!("port{local_port}")`, `hostname` = SystemName, `ip_address` = ManagementAddress, attributes `{chassis_id, port_id, port_description, system_description, system_capabilities}` (sanitized: control chars stripped, each capped 256 chars). identity_key = `local_port|chassis_id|port_id` (§9.12); content_key = pipe-joined sorted remaining fields.
Events (state-keyed by identity_key): `lldp_neighbor_appeared`, `lldp_neighbor_changed` (SystemName, PortDescription, or ManagementAddress differ — attributes prior/new), `lldp_neighbor_disappeared`.
Edges: empty array → complete snapshot with 0 records (meaningful: all neighbors gone). Malformed row → partial per the global policy.

### 5.10 collectors/mac_fdb.rs — EveryCycle, source_type `qss_fdb`
Endpoint: `mac_fdb` ([R], live sample 73 entries; val shape `unverified — guessed; fixture-capture settles`). Parse `Vec<Keyed<Map>>`; per row: mac = `as_str(field(val, &["MacAddr", "Mac", "MacAddress", "mac"]))` normalized lowercase colon-separated (reject if not 6 hex octets after normalization); port = `parse_port_key(as_str(field(val, &["Port", "PortId", "Interface", "port"])))`; vlan = `as_u64_lenient(field(val, &["Vlan", "VlanId", "VLAN", "vlan"]))`; entry_type = `as_str(field(val, &["Type", "EntryType"]))` optional.
Metric: `qss_mac_table_entries{port}` — count per port; unparsable port → bucket `port="other"`. No `vlan` label ever (§9.13). Total = `sum()` dashboard-side (documented).
Observations (cap `FDB_CAP = 4096` via `enforce_cap`): per entry `kind="fdb_entry"`, `confidence="supporting"`, `mac_address`, `interface = "port{N}"` (or absent), attributes `{vlan, entry_type}`. identity_key = `mac|vlan` (§9.13); content_key = `port|entry_type`.
Events (state-keyed by identity_key): `fdb_entry_appeared`, `fdb_entry_moved` (port changed; attributes prior/new port), `fdb_entry_disappeared`.
Edges: rows failing MAC validation → skipped + counted (`debug`), snapshot `partial` if any skipped (identity collector rule). docs/observations.md carries §9.13's caveat verbatim: FDB = "MAC learned on port/VLAN", NOT authoritative device identity; correlate with VyOS DHCP for IP/hostname.

## Phase 6 — `check` command (check.rs)

Port the result types/format from `../vyos-exporter/src/check.rs` (`CheckResult`, `CheckStatus`, `ok:`/`FAIL:`/`skip:` lines, `all_ok`, exit 0 iff no FAIL, exit 2 usage). `check` is **read-only but device-contacting** (REQUIREMENTS §13): it uses a real `ProductionClient`. Checks in order:
1. `config` — parse + validate (failure returns immediately).
2. `credentials` — both files readable + non-empty after trim.
3. `state-directory` — writable probe (port vyos logic; does NOT take the lock).
4. `tls-config` — when `tls_ca_file` set: file reads + `Certificate::from_pem` succeeds. `tls_insecure` → `skip` with reason "TLS verification disabled by config (accepted risk)".
5. `about` — GET + `ApiVersion == "v2"` (mismatch → FAIL `version_unsupported`).
6. `login` — one login; FAIL with class on error.
7. One `read-<collector>` check per **enabled** collector: GET its endpoint(s) + full parse, results discarded, 5 s timeout each. Parse failure is a FAIL — on the real device this is the designed signal telling the operator which guessed schemas need fixture fixes.
8. `observation-directory` — when enabled: create/fsync/delete probe file (RAII cleanup; the only mutation, staging-suffixed). Never creates directories.
9. `record-encoding` — synthetic ObservationRecord + control record round-trip + 256 KiB cap.
10. `rotation-config` — suffixes distinct; quarantine absent-or-directory.
11. `listener-config` — bind + drop.
12. `session-exit` — POST users/exit; FAIL on error (a leaked session contends with the web GUI).
Explicitly does NOT: start collectors, write observations, acquire the process lock, or mutate the switch.
Tests: run against FixtureClient + tempdirs (steps 5–7,12 exercised via fixtures); assert exit codes, no `.ndjson` created, no lock taken.

## Phase 7 — main.rs wiring + e2e integration tests

`main.rs`: parse CLI → load config → init tracing → explicit 2-worker runtime → dispatch. `run`: `Credentials::load` → `ProductionClient::new` → `SystemClock` → `build_collectors` → `Runtime::start` → `wait()`. Exit codes: 0 clean/check-pass, 1 fatal/check-FAIL, 2 usage. `run` accepts env `QSS_EXPORTER_FIXTURES_DIR` ONLY when built with `--features fixtures` (swaps in FixtureClient; never in release artifacts).

Integration tests, flat files under `tests/` with `tests/common/mod.rs` harness (port the vyos harness shape: ephemeral `listen = "127.0.0.1:0"`, tempdir state+observations, FixtureClient, wait-for-readyz):
1. **e2e_metrics.rs** — all fixtures present; assert `/metrics` serves ≥2 exact-label series per collector (e.g. `qss_temperature_celsius{sensor="switch"} 48`, `qss_port_receive_bytes{port="1",kind="rj45"} 6416488521050`, `qss_sfp_voltage_volts{port="9"} 3.26`, `qss_lldp_neighbor_count 1`), `/healthz` 200, `/` has version, self-metrics present.
2. **e2e_observations.rs** — one lldp + one mac_fdb cycle: sealed files parse line-by-line, control record last with `status:"complete"` and correct `record_count`; observation ids stable across identical runs; second cycle with the neighbor removed (fixture swap) → `lldp_neighbor_disappeared` event in the next sealed file.
3. **e2e_isolation.rs** — `with_error("ports_statistics", ApiError::HttpStatus(500))`: port_stats cycle fails, sensor series still served, `qss_exporter_collector_runs_total{collector="port_stats",result="http_status"}` increments, no `qss_port_receive_bytes` series.
4. **e2e_shutdown.rs** — shutdown mid-cycle (`with_delay`); clean exit within `shutdown_timeout`, no `*.tmp` left, readyz → 503 before exit.
5. **e2e_restart_no_phantom_events.rs** — fresh state dir, one complete lldp+fdb cycle: zero transition events despite non-empty tables.
6. **e2e_emergency.rs** — tiny `emergency_max_bytes`: oldest sealed file deleted, `qss_exporter_observation_data_loss_records_total` in `/metrics`, gap event in next file.
7. **e2e_session.rs** — spawn a local axum mock (test-only router): `GET /api/about` → v2 JSON; `POST /api/v2/users/login` → counts calls, returns `{"error_code":200,"result":"tok-<n>"}`; `GET /api/v2/system/info` → first call after each login returns 200 JSON, then one 401 to force re-auth; `POST /api/v2/users/exit` → flags called. Config uses `insecure_http = true`, `url = "http://127.0.0.1:<port>"`. Assert: preflight logs in once; a 401 mid-stream triggers exactly one relogin + successful retry; body-peek path (`{"error_code":401}` with HTTP 200) also triggers relogin; `close()` hits exit; `qss_exporter_relogins_total == 2`.

## Phase 8 — Docs and example config

- `examples/qss-exporter.toml` — full commented config matching Phase 1 exactly (systemd-credential paths in comments; `tls_ca_file` provenance comment pointing at `scripts/capture-fixtures.sh` step 2).
- `docs/metrics.md` — every metric: name, type (note which are deliberate gauges pending [M]), labels + allowed values, source endpoint, absence semantics (3×interval disappearance; empty SFP cage; `data_age_seconds` never disappears). Include the §11 label prohibition verbatim, the whole-switch throughput recording-rule example (`sum(rate(...))` over ports 1–16 — dashboard-side, Aether-owned), and a note that Prometheus scrape interval must be ≥ 30 s (fastest collector).
- `docs/observations.md` — NDJSON schema v1 (same as vyos): record + control-record fields, id derivation, qss source_type/kind/confidence/event vocabularies, caps (16/4096) + `observation_cap_exceeded` semantics, FDB-is-not-identity caveat, filename/sealing/quarantine/emergency semantics.
- `docs/calibration.md` — the flip table; one row each: **(1)** port counters gauge→`_total` counter (evidence: `ports_statistics.t+60.json` monotonic + post-reboot reset sample; change: registration in `port_stats.rs`); **(2)** FEC same; **(3)** DDM `_raw`→unit suffix (evidence: compare one transceiver's values against its vendor DDM readout or the QSS UI; change: names+scale in `ddm.rs`, e.g. mA→amperes /1000); **(4)** port speed metric (evidence: `ports_status.json` field + unit; add gauge in `port_status.rs`); **(5)** guessed schemas → exact structs (status/cable/fec/lacp/fdb/syslog — replace candidate-list `field()` extraction with typed serde structs per real fixture); **(6)** `AUTH_BODY_CODES` + base64 variant + JWT lifetime (evidence: expiry fixture from a long-lived session); **(7)** sensor PHY→port mapping; **(8)** probe-to-ship ARP/uptime endpoints (add to `endpoints.rs` + new collector/metric only if the capture shows them populated); **(9)** envelope confirmation (drop the dual-parse fallback if capture shows one consistent form).
- `docs/fixture-capture.md` — written in Phase 2; verify it names every calibration item it feeds.
- `docs/otel-contract.md` — brief: filelog receiver globs for the observation dir (and syslog dir when enabled), `delete_after_read: true`, storage-cursor extension, records ≤256 KiB; reference `../vyos-exporter/docs/otel-contract.md` as the canonical estate pattern (same schema v1 → same ClickHouse ingest; Aether owns deployment).
- `README.md` — what/build/run/check, config pointer, fixture disclaimer ("developed device-blind; run scripts/capture-fixtures.sh then docs/calibration.md before trusting rates/units"), scope boundaries one-liner (§18). Update `CHANGELOG.md`.

## Phase 9 — Syslog collector (optional, default-off)

`collectors/syslog.rs`, enabled only by config (§9.15; user chose OTel-file delivery — no Loki client). MetricsOnly policy + its own file output (NOT the observation pipeline — different product, separate directory `collectors.syslog.directory`).
- Endpoint `system_syslog` ([R], array[1697]; entry shape `unverified — guessed; fixture-capture settles`): `Vec<Map>` or `Vec<Keyed<Map>>` (accept both — try `Keyed` first); fields: time = `field(&["Time", "Timestamp", "Date", "time"])` (string kept verbatim), severity = `field(&["Level", "Severity", "Type"])` mapped to bounded `emerg|alert|crit|err|warning|notice|info|debug|other`, message = `field(&["Message", "Desc", "Description", "Content"])`.
- Cursor: the endpoint returns full history; persist `PrevState<SyslogCursor { last_count: usize, last_line_hash: String }>` via state_store; a cycle emits only entries at index ≥ last_count when `last_line_hash` (sha256 hex of the entry at `last_count - 1`) still matches, else treats the log as rotated and emits the tail up to `max_entries_per_cycle`. Emit at most `max_entries_per_cycle` (default 500) per cycle, oldest first.
- Output: NDJSON lines `{"timestamp": <exporter clock RFC3339-millis>, "device_time": <verbatim>, "source_instance", "source_type": "qss_syslog", "severity", "message"}` — message: control chars stripped, capped `max_line_bytes` (default 2048). Written via a second, simpler writer reusing `delivery_files` mechanics with its own directory and the SAME suffix/seal/emergency config values (instantiate a second delivery actor pointed at the syslog directory; max 1 file per cycle).
- Metrics: `qss_syslog_entries_read_total`, `qss_syslog_entries_emitted_total`, `qss_syslog_rotations_detected_total`.
- Failure isolation: any syslog failure never affects metric health (it is just another independent collector).
- Redaction contract (documented in otel-contract.md): messages may contain MACs/IPs — the syslog directory routes to Loki (log store), never to the observation ClickHouse table.

## Phase 10 — Nix flake and CI

- `flake.nix`: copy `../vyos-exporter/flake.nix`; rename package/binary to `qss-exporter`; drop the `kea-helper` output; devShell keeps rustc/cargo/clippy/rustfmt/cargo-deny (drop otelcol-contrib — no contract jobs here). Commit `flake.lock`.
- `.gitlab-ci.yml`: copy from `../vyos-exporter/.gitlab-ci.yml`; keep `fmt-check`, `clippy`, `unit-tests`, `integration-tests` (list the seven e2e targets), `dependency-policy`, `nix-package`, `build:static-release` (single binary; musl static check + SHA256SUMS), `upload:gitlab:latest`, `upload:gitlab:release`, `release:gitlab` — all with `vyos-exporter` → `qss-exporter` renames and `kea-helper` lines removed. **Drop** the `contract-otel-filelog` and `contract-clickhouse-replay` jobs: the NDJSON schema and delivery mechanics are byte-identical to vyos-exporter, whose repo already proves that contract against pinned components; duplicating the jobs here adds CI cost for zero new coverage (stated in README).

## Critical files & anchors

- `../vyos-exporter/src/runtime.rs` — `Runtime::start` gates/scheduler/watchdog/shutdown; the porting base for Phase 3 (deltas listed there).
- `../vyos-exporter/src/outputs/delivery_files.rs` + `outputs/observations.rs` — staging/seal/rollback/emergency actor + `DeliveryHandle`; port unchanged in Phase 4.
- `../vyos-exporter/src/outputs/prometheus.rs` — `SelfMetrics::new`, `CachedSnapshot`, `render`; the naming/registration pattern for every qss metric.
- `../vyos-exporter/src/collectors/mod.rs` — `Collector` trait, `CollectorCtx`, `build_collectors` `register!` pattern; Phase 5 preamble mirrors it.
- `REQUIREMENTS.md` §8 (verified response shapes → fixtures), §9.6–§9.14 (metric names), §22 (open questions → calibration.md items).

## Verification

All from repo root:
1. After every phase and at the end: `cargo fmt --check && cargo clippy --all-targets --all-features -- -D warnings && cargo test --all-features` green.
2. New-behavior checks (each runnable individually):
   - `cargo test --test e2e_metrics` — fixture-driven runtime serves the exact §8-derived series listed in Phase 7.1 (e.g. `qss_port_receive_bytes{port="1",kind="rj45"} 6416488521050` from the verified live value).
   - `cargo test --test e2e_observations` — lldp fixture with 1 neighbor ⇒ sealed file has exactly 2 lines (1 topology + control `record_count:1`); neighbor-removal fixture swap ⇒ `lldp_neighbor_disappeared` in the next file.
   - `cargo test --test e2e_session` — mock-server assertions: single login at preflight, exactly one relogin on 401, one on body-peek `error_code:401`, users/exit on shutdown.
   - `cargo test --test e2e_isolation`, `e2e_shutdown`, `e2e_restart_no_phantom_events`, `e2e_emergency` — per Phase 7.
3. Manual smoke (no device): `cargo run -- --version` prints the two-line format; `cargo run -- check --config examples/qss-exporter.toml` fails *gracefully* (per-check `FAIL:` lines for credential files/device reachability, exit 1 — verifies check formatting and that no `.ndjson`/lock is created).
4. Release artifact: `cargo build --release && ls -lh target/release/qss-exporter` ≤ 20 MiB stripped; Linux: 60 s fixtures-mode run (`--features fixtures` build + `QSS_EXPORTER_FIXTURES_DIR`) with 1 s intervals → `VmRSS` < 40 MiB, `curl /metrics` mean < 10 ms.
5. `nix build .#packages.x86_64-linux.default && ./result/bin/qss-exporter --version` (or CI covers it).
6. `bash -n scripts/capture-fixtures.sh` (syntax) + a dry-read of docs/fixture-capture.md against `endpoints.rs` (every endpoint name appears in both).
7. On-device validation (running the capture script, calibration flips, soak, Aether deployment) is deliberately deferred to the operator and documented in README + docs/calibration.md.

## Assumptions & contingencies

- **Default listen port 9343** (vyos uses 9342; no estate registry was found). If it collides, it is one default in `config.rs` + example + docs; Aether config overrides regardless.
- **Data GETs may or may not be enveloped** — the dual-parse `fetch_json` handles both; if capture shows one consistent form, calibration item 9 removes the fallback.
- **Keyed-array guess** (`[{key,val}]`) is confirmed for statistics/LLDP and assumed for status/ddm/cable/fec/lacp/fdb. If a captured fixture shows a different container, only that collector's parse + fixture change; the shape gate (`version_unsupported` on zero resolvable rows) makes the mismatch loud on the real device rather than silently empty.
- **TLS trust = device cert as pinned root** (`tls_ca_file`, from the capture script). If the QSS cert rotates on firmware update, `check` fails with class `connect` and the operator re-captures the cert; `tls_insecure = true` is the documented accepted-risk escape hatch (REQUIREMENTS §3.5/§11 residual-risk clause).
- **Read-only QSS account**: config takes whatever credentials the files hold; whether the firmware supports a non-admin read-only user is an operator question (§22.6) — nothing in the code changes either way; example config comments state the preference.
- **base64 STANDARD-with-padding** for the login body (matches the `brainchillz/QNAP-Switch-API` prior art); if login fails on-device, flip the engine constant in `api/session.rs` (calibration item 6).
- **Caps (LLDP 16, FDB 4096)** are consts from REQUIREMENTS §9.12–9.13, not config — hard product contract, deliberately not operator-tunable.
- **No uptime/boot metric and no ARP collector in v1** — REQUIREMENTS §8.1/§7.2 probe-to-ship: they enter via calibration item 8 only if the operator's capture shows them served; do not scaffold speculative collectors for them.
- **Transition events are at-least-once** (state persisted only after successful seal), identical to vyos; deterministic observation ids make replay safe downstream.
- **Contract-test jobs omitted** (schema identical to vyos-exporter, proven there); if the qss schema ever diverges from v1, port the vyos `tests/contract/` scripts in the same change.
- **If `../vyos-exporter` is unavailable at execution time**, every ported file's full design also exists in `../vyos-exporter/PLAN.md` phases 3–6; but prefer the real source — it is the tested artifact.
