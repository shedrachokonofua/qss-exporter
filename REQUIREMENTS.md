# QSS Exporter — Product Requirements

**Status:** Draft 2 (hardened per independent review 2026-07-12)
**Project:** `qss-exporter`
**Primary environment:** Aether homelab
**Target device:** QNAP QSW-M3216R-8S8T managed switch (QSS firmware, API **v2**)
**Implementation language:** Rust (see §17)

## 1. Product summary

`qss-exporter` is a read-only telemetry and observation service for the QNAP
QSW-M3216R-8S8T — the rack aggregation switch that uplinks the Proxmox hosts and
edge devices on the `192.168.2.0/24` segment. There is **no off-the-shelf
Prometheus exporter** for QSW switches (the `qnapexporter`/`qnap-exporter`
projects target QNAP **NAS** boxes, not the QSW line — see §21), so this is a
purpose-built bridge over the switch's private QSS REST API.

It produces two data products: **Prometheus metrics** (health, per-port traffic
and errors, per-SFP optical, thermals) and **structured observations** (L2
identity/topology). v1 is **metrics-first**; the observation product (LLDP, MAC
FDB) ships only once its cardinality/retention contract (§9.12–§9.13, §10) is
defined.

The exporter runs on `monitoring-stack` and scrapes the switch **remotely**. It
authenticates once, reuses one session, and never mutates the device.

## 1a. Evidence taxonomy (used throughout)

Claims in this document are tagged with how far they were verified. These are
**distinct** levels — a successful response does not imply all of them:

- **[R] reachable** — endpoint returned a success response on the live device.
- **[S] schema-verified** — field names/types/enums observed and stable.
- **[U] units-calibrated** — numeric scaling/unit confirmed.
- **[M] semantics-verified** — counter monotonicity, reset/reboot behavior known.
- **[C] cardinality-bounded** — a hard maximum on series/observations is known.

A requirement built on data below the needed level is marked **candidate** and
must be backed by a captured fixture before it becomes a shipped collector. No
metric or observation is published from a `candidate` source until it reaches at
least **[R][S][U]** (and **[M]** for counters, **[C]** for anything labeled/emitted
per-entity).

## 2. Vision

The rack switch is the L2 convergence point for the homelab: every Proxmox
host's uplink, the edge devices, and the inter-VLAN trunk pass through it. Its
per-port counters, per-SFP optical health, and learned topology are signals **no
host-side exporter can see**. Surfaced as metrics and observations, they let
operators — and estate correlation (Argos) — reason about uplink transceiver
degradation, port faults, and switch health. Ambition is in **coverage**, within
reason: only probe-verified data becomes a shipped requirement; cardinality
stays bounded; the exporter complements — never duplicates — the host, router,
and GigaHub exporters.

## 3. Product principles

### 3.1 Remote collection with snapshot caching
Runs on `monitoring-stack`, not the switch. Each collector fetches on its own
schedule, caches the parsed result, and serves `/metrics` from the latest
snapshot. A stale snapshot (with a visible age metric) beats a blocked scrape.

### 3.2 Metrics for aggregates, observations for identity
Bounded-cardinality numerics are metrics; MAC addresses, LLDP neighbor
identities, and the forwarding table are observations, never metric labels.
**This extends to dynamic string values** — alarm/state strings, VLAN ids, and
per-entity identifiers must be mapped to bounded enumerations (unknown → `other`),
never emitted as free-form labels.

### 3.3 One authenticated session
One JWT login, reused across collectors, refreshed on auth error, `users/exit`
on shutdown. Never a new session per scrape (avoids web-GUI contention). **JWT
lifetime and the exact expiry error are not yet probe-verified (§22) — treated as
candidate; the refresh path must handle both 401 and any QSS-specific auth-error
body.**

### 3.4 Bounded concurrency
Independent schedules do **not** imply unbounded parallelism. The exporter shall
enforce a global maximum in-flight request count (default 1–2) and a minimum
inter-request spacing, so the switch's lightweight web service is never
overloaded. One shared JWT does not serialize requests by itself.

### 3.5 Read-only, least-privilege
Only `GET` reads (plus `POST /users/login` and `POST /users/exit`). No
`PUT`/`POST`/`DELETE` mutation. **Client-side GET-only does not make an admin
credential safe** — the exporter shall use a **least-privilege / read-only QSS
account** where the firmware supports one; if it does not, that residual risk is
documented and accepted explicitly by the operator (§11, §22).

### 3.6 Transport security
The QSS API is available over HTTP **and HTTPS (:443)**. The exporter shall use
**HTTPS**; the QSS certificate is device-managed/self-signed, so the exporter
shall pin or explicitly trust it rather than disable verification silently.
Because the base64 login body is **encoding, not encryption**, and the
`192.168.2.0/24` segment bypasses the VyOS firewall, plaintext HTTP is
prohibited for production. A host/network ACL restricting switch management
access to `monitoring-stack` is a required compensating control.

### 3.7 Operational discipline
Read-only `check` preflight (device-contacting, see §13); `Type=notify` systemd
with watchdog; explicit startup gates; bounded/enumerated telemetry error
classes (raw errors/identifiers/secrets never become attributes); injected time.

### 3.8 Useful when partially deployed
Prometheus collection remains useful without ClickHouse or Loki. Observation and
log delivery are additive; their absence must not make the exporter unhealthy.

## 4. System context

```text
                 +------------------------------+
                 |  QSW-M3216R-8S8T (192.168.2.221)
                 |  QSS v2 private REST API (HTTPS)
                 |  16 phys ports + 8 LAG        |
                 +---------------+--------------+
                                 | HTTPS GET (JWT), remote, ACL-restricted
                                 |
                 +---------------v--------------+
                 |  qss-exporter                |
                 |  on monitoring-stack 10.0.2.3|
                 |  session mgr + snapshot cache|
                 |  bounded-concurrency fetch   |
                 +---------------+--------------+
                                 | /metrics (cache)   observations/logs (optional)
                                 |
             +-------------------v----------------------+
             | Prometheus -> Grafana / alerts           |
             | (optional) ClickHouse observations, Loki |
             +------------------------------------------+
```

Management address `192.168.2.221` (VLAN 1 / gigahub segment). NOTE: this
address and the switch's SFP28/25G port capability are not yet reflected in
`aether/docs/networking.md` (which lists the rack switch as 10G SFP+) — a
docs-drift item to reconcile separately; the live probe is authoritative for the
exporter.

## 5. Users and use cases
- **Network operator:** per-port link/traffic/errors; per-SFP optical health on
  the 25G uplinks; switch thermals/fans; reboot/over-temp awareness.
- **Security/topology operator:** "what is on port N" (LLDP); learned MAC table
  by port/VLAN; correlate with DHCP identity from other exporters.
- **Platform maintainer:** one small read-only service, SOPS-managed creds,
  Prometheus scrape, optional syslog→Loki.

## 6. Goals
1. Export high-value QSW state using Prometheus conventions.
2. Provide reliable per-port throughput via the API's wide counters.
3. Provide per-SFP optical diagnostics, thermals, and port health.
4. Provide L2 topology/identity as bounded observations.
5. Make collection failures, auth/session issues, and staleness diagnosable.
6. Ship as a reproducible, low-footprint, systemd-supervised service.

## 7. Scope

### 7.1 Initial product scope (verified sources only)
Runtime, config, health endpoints, self-observability; QSS v2 session
management; collectors whose sources reach **[R][S][U]** (§8/§9): device
identity, sensors, port statistics, port status, per-SFP DDM (units pending —
candidate until calibrated). Prometheus metrics output; read-only `check`;
Aether deployment.

### 7.2 Candidate scope (probe-reachable, schema NOT yet verified)
Cable diagnostics, FEC, LACP status, LLDP observations, MAC FDB observations,
optional syslog→Loki. Endpoints returned arrays **[R]** but their fields/enums/
units/semantics/cardinality are unverified — each requires a captured fixture
before promotion.

### 7.3 Out of scope / not present
PoE (endpoint 400s — non-PoE switch). VLAN membership, ARP/IPv6 neighbor tables,
loop-protect, RMON, per-port resource/breakout exist in the ~212-endpoint v2 map
but are unprobed.

## 8. Verified live findings

Grounded in read-only probes of the real switch (QSS API **v2**). Evidence tags
per §1a.

### 8.1 Identity — [R][S]
- `GET /api/about` → `{Hostname:"QSW-M3216R-8S8T", Model:"M3216R-8S8T", Product:"QSW-M3216R-8S8T", ApiVersion:"v2"}` (unauthenticated).
- `GET /api/v2/system/board` → `{MacAddr, SerialNumber, ChipId:"AC5X", Model, Product}`.
- `GET /api/v2/system/info` → `{hostname, mac}`.
- **Uptime NOT found** in `info`/`board` — reboot detection is **candidate** pending a verified boot/uptime signal (§9.5, §20).

### 8.2 Sensors — [R][S][U] — `GET /api/v2/system/sensor`
`{CPU:48, SwitchTemp:48, MaxSwitchTemp:75, Fan1Speed:3846, Fan2Speed:3913, FanCount:2, MinFanRpm:1360, MaxFanRpm:10450, PHY1..PHY8:67-71, SYS1..SYS3:43-48}`.
Units: °C, RPM. PHY→physical-port mapping assumed 1:1 with RJ45 ports 1–8 —
**verify mapping** before labeling per port ([S] partial).

### 8.3 Port statistics — [R][S], counter semantics candidate — `GET /api/v2/ports/statistics`
`array[24]` (16 physical + 8 LAG). Each `{key, val:{RxOctets, RxErrors, TxOctets, FCSErrors}}`.
Observed port 1: `RxOctets 6416488521050`, `TxOctets 12042657408975`. These
values **exceed 32-bit**, which shows they are not ordinary 32-bit octet counts
at this instant — but the **declared width, wrap behavior, and reset/reboot
semantics are NOT verified [M pending]**. Requirement: parse as unbounded
integers, capture repeated samples + a post-reboot sample to establish
monotonicity/width before relying on `rate()`. At 10/25 Gb/s a 32-bit octet
counter wraps in ~3.4/1.4 s, so width verification is mandatory, not cosmetic.
`RxErrors`/`FCSErrors` semantics (per-what, reset) are likewise **candidate**.

### 8.4 Port status — [R], schema candidate — `GET /api/v2/ports/status`
Per-port link + speed. Field shape, speed unit, and whether speed is capability
vs negotiated are **unverified** — candidate.

### 8.5 Per-SFP optical DDM — [R][S], units candidate — `GET /api/v2/ports/ddm/status`
`array[16]`. RJ45 ports 1–8 = zeros; SFP28 ports 9–16 populated when a
transceiver is present. Observed port 9 `{Temperature:49.785, Vcc:3.26, TxBias:6.742, TxPower:0.456, RxPower:0.453}`; ports 10–13 similar; 14–16 empty (0).
**Units:** Temperature °C and Vcc V appear direct; `TxBias` appears mA;
`TxPower`/`RxPower` are **UNCONFIRMED** (~0.45 — plausibly mW ≈ −3.5 dBm, but not
verified). Power/bias metrics are **candidate until [U] calibrated** and MUST NOT
be published before then (§9.9).

### 8.6 Cable diagnostics — [R] only — `GET /api/v2/ports/cable/status` → `array[16]` (RJ45). Fields/enums unverified — candidate.
### 8.7 FEC — [R] only — `GET /api/v2/ports/fec` → `array[24]`. Counter fields/semantics unverified — candidate.
### 8.8 LLDP — [R][S partial] — `GET /api/v2/lldp/neighbors/status`
`array`. Observed neighbor: `{key:"2", val:{ChassisId, PortId, PortDescription:"eth0", SystemName:"U7-Pro", SystemDescription:"U7-Pro, 8.6.11.18870", SystemCapabilities:12, ManagementAddress:"10.0.2.240"}}`. One neighbor currently advertising. **Cardinality unbounded [C pending]** — see §9.12.
### 8.9 MAC FDB — [R] — `GET /api/v2/mac/fdb/status` → `array[73]` (learned MAC↔port↔VLAN). 73 is a **sample, not a bound** [C pending] — see §9.13.
### 8.10 LAG — [R] — `GET /api/v2/lacp/group/status` → `array[8]`; `GET /api/v2/lacp/info` → `{StartIndex, MaxPortChannels, MaxPortsPerPortChannel}`. Member/status field schema unverified — candidate.
### 8.11 Syslog — [R] — `GET /api/v2/system/syslog` → `array[1697]`. Optional Loki shipping only, with its own redaction/size/retention contract (§9.15). Not core.
### 8.12 Not available (verified) — `ports/transceiver` → 501; `poe/port/status` → 400 (non-PoE); `arp/count` → 500.
### 8.13 Auth and transport — [R][S], JWT lifetime candidate
- `GET /api/about` (unauth) → `ApiVersion "v2"` → base `/api/v2`.
- `POST /api/v2/users/login` JSON `{"username":<user>, "password": base64(<plaintext>)}` → `{"error_code":200, "result":"<JWT>"}`. **base64 is encoding, not encryption** — use HTTPS (§3.6).
- Bearer `Authorization: Bearer <JWT>`; `POST /api/v2/users/exit` to end.
- JWT lifetime, exact expiry-error shape, and base64 variant/padding are
  **unverified** — candidate (§22). A redacted login + expiry fixture is required.
- Port layout: 1–8 = 10GBASE-T RJ45, 9–16 = SFP28 25G, 17–24 = LAG.
- Prior art (API/auth shape only, not a fork): `github.com/brainchillz/QNAP-Switch-API`.
- **Contextual (verified elsewhere this session, cite as context not as this doc's probe):** SNMP on this firmware exposes no 64-bit HC counters or sensors (ifXTable genErrors) and PoE MIBs are absent; Aether retains SNMPv3 rack-switch creds in SOPS (`snmp.rack_switch.*`) — superseded by this exporter's API path.

## 9. Functional requirements

### 9.1 Exporter runtime
Run under systemd; load/validate config; start collectors on independent
schedules (bounded by §3.4) with intervals/timeouts/jitter; expose `/metrics`
and health endpoints; graceful shutdown within a deadline; structured logs;
build/version + self-metrics; **notify systemd readiness only after config load,
credential load, HTTPS reachability, API-version detection, and one successful
login+read** (aligned with §12 — readiness = "logged in AND one collector
succeeded"). CLI: `qss-exporter` | `qss-exporter check` | `qss-exporter --version`.

### 9.2 Session management
Detect version (`/api/about`); login (base64 password, HTTPS); cache JWT; Bearer
auth; on auth failure (401 **or** QSS auth-error body — both handled since the
exact shape is candidate) re-authenticate once; `users/exit` on shutdown; single
session; credential from a root-owned systemd credential file (§11).

### 9.3 Snapshot cache
Per-collector timestamped snapshot; `/metrics` renders from snapshots; each
collector exposes a `data_age_seconds`. Define exactly when a source's metrics
**disappear** vs. continue serving stale (e.g. drop after N× interval; distinguish
"absent" from "zero").

### 9.4 Collector framework
Typed fetch → parse to typed records → validate → publish bounded metrics →
optional observations → record duration/success/error-class/last-success.
Collectors respect the global concurrency/rate budget (§3.4).

### 9.5 Device identity — [R][S] — `system/board`,`system/info`,`/api/about`
Info metric (bounded labels: hostname, model, product, chip, api_version);
identity observations (serial, MAC). Uptime/reboot detection **candidate** until
a verified signal is found.

### 9.6 Sensors — [R][S][U] — `system/sensor`
Gauges: `qss_temperature_celsius{sensor="switch|cpu|phy1..8|sys1..3"}`,
`qss_temperature_max_celsius`, `qss_fan_rpm{fan}`, `qss_fan_rpm_min/max`,
`qss_fan_count`. Alerts on temp approaching `MaxSwitchTemp` and fan at 0 / below
`MinFanRpm`. PHY-port mapping verified before per-port labeling.

### 9.7 Port statistics — [R][S], ship after [M] — `ports/statistics`
Counters `qss_port_receive_bytes_total`, `qss_port_transmit_bytes_total`,
`qss_port_receive_errors_total`, `qss_port_fcs_errors_total`; bounded labels
`port`, `kind="rj45|sfp28|lag"`. Parse as unbounded ints. **Publish only after
counter width/monotonicity/reset semantics are verified** (§8.3); until then,
ship raw device counters and document rate-derivation as dashboard-side.
Whole-switch throughput = recording rule summing physical ports 1–16.

### 9.8 Port status — candidate — `ports/status`
`qss_port_link_up{port}` + speed. Requires schema/unit verification; distinguish
capability vs negotiated speed.

### 9.9 DDM optical — [R][S], power/bias candidate — `ports/ddm/status`
Per SFP (9–16): `qss_sfp_temperature_celsius`, `qss_sfp_voltage_volts` ship at
[U]. `qss_sfp_tx_bias_amperes` (source mA → **/1000**) and `qss_sfp_tx_power_*` /
`qss_sfp_rx_power_*` are **withheld until units are confirmed**; metric names
carry the confirmed unit suffix (`_watts`/`_dbm`), never a guessed one. Empty
cages (all-zero) are reported absent, not as valid 0/−inf. Alerts on optical
drift only after calibration.

### 9.10 Cable diagnostics — candidate — `ports/cable/status`
Fixture-backed schema required before shipping.

### 9.11 FEC — candidate — `ports/fec`
Corrected/uncorrected counters only after field/semantics verification.

### 9.12 LLDP observations — candidate — `lldp/neighbors/status`
Observation per neighbor (local port, ChassisId, PortId, PortDescription,
SystemName, SystemDescription, ManagementAddress). **Requires a cardinality/
retention contract before shipping:** max response size, deterministic
observation id, snapshot/diff (add/remove) semantics, retention. Only a bounded
`qss_lldp_neighbor_count` may be a metric.

### 9.13 MAC FDB observations — candidate — `mac/fdb/status`
MAC↔port↔VLAN observations under the same contract as §9.12 (max size,
pagination if any, diff semantics, retention, backpressure). Metrics limited to
bounded aggregates (e.g. `qss_mac_table_entries`, optionally `by (port)` only if
port cardinality × churn is proven bounded — **no `by (vlan)` unless explicitly
bounded**). **FDB means "MAC learned on port/VLAN," not authoritative device
identity** — a distinct source type from VyOS DHCP/neighbor and GigaHub host
observations.

### 9.14 LAG — candidate — `lacp/group/status`
Per-group member count / up-down after schema verification.

### 9.15 Syslog (optional, non-core) — `system/syslog`
Off by default. If enabled: tail new entries → Loki with an explicit redaction,
max-line-size, and retention contract; must not affect metric health.

## 10. Metrics vs. observations
- **Metrics:** port counters (post-[M]), link/speed, SFP temp/Vcc (SFP power/bias
  post-[U]), temps, fans, cable/FEC (post-schema), LAG (post-schema), self-metrics.
- **Observations:** LLDP neighbors, MAC FDB, device identity — under the §9.12/§9.13
  contract; never required for metric health; distinct source type from DHCP/host.
- **Logs (optional):** syslog → Loki.

## 11. Security requirements
- **HTTPS only** (§3.6); pin/trust the device cert; no plaintext HTTP in prod.
- **Least-privilege account** (§3.5): read-only QSS user if the firmware supports
  one; otherwise the admin-account residual risk is documented and accepted.
- Credentials (`qss.rack_switch.admin_user`/`admin_password` in SOPS) delivered
  at runtime via the estate path **SOPS → OpenBao → vault-agent → root-owned
  systemd credential file**. The exporter reads the final credential file and
  **never decrypts SOPS itself**. Secrets never in Git, args, logs, metrics, or
  observation attributes.
- Listener bound to `monitoring-stack` loopback/internal only; management-plane
  ACL restricting switch access to `monitoring-stack`.
- All emitted label values bounded/enumerated (alarm/state/enum strings → known
  set + `other`); no MAC/IP/hostname/VLAN-id or dynamic strings as labels.

## 12. Health, readiness, self-observability
- `/metrics`, `/healthz` (liveness), `/readyz` (200 once **logged in AND ≥1
  collector has succeeded** — consistent with §9.1), `/` (version/build).
- Self-metrics: build info; per-collector `success`, `duration_seconds`,
  `last_success_timestamp_seconds`, `data_age_seconds`; auth/session state;
  bounded error-class counters; in-flight request gauge.
- Distinguish **"exporter ready" (started + first success)** from **"switch
  currently healthy."**

## 13. `check` — read-only, device-contacting preflight
Validates config, credential file, **HTTPS reachability + cert trust**,
`/api/about` version, one login, and one read per enabled collector; then calls
`users/exit` to release its temporary session. It does **not** open the metrics
listener, run scheduled collection, or mutate the switch. `check` is read-only
but **does contact the device** (explicitly stated to avoid ambiguity). Exit 0
iff no FAIL.

## 14. Reliability and failure behavior
Self-metrics always exposed while alive. On collector failure, `last_success`
holds; error metrics update; snapshot serves with rising age until the §9.3
disappearance rule triggers. Auth failure → single transparent re-auth.
Schema drift → parse error class + typed error, no crash. Device unreachable →
independent per-collector failure + rising cache age.

## 15. Configuration
Credentials via systemd credential file path, not inline. Per-collector
enable/interval/timeout. Global max-in-flight + min-spacing. Target host, HTTPS
scheme, cert trust source. Listener address.

## 16. Performance and cadence
Defaults: fast collectors (statistics, status, sensor, DDM) ~30 s; slow (cable,
FEC, LLDP, MAC, LACP, board) ~2–5 min; syslog tail if enabled. All within the
global concurrency/rate budget. Scrape interval ≥ fastest collector interval.

## 17. Non-functional requirements
Reproducible, pinned, low-footprint artifact for `x86_64-linux`, ≤64 MiB RSS
target; graceful shutdown; `Type=notify` systemd unit with watchdog + restart
policy. **Implementation language: Rust** — consistent with the sibling `vyos-exporter` (network-exporter family, shared blueprint), a zero-runtime single static binary with strict typed modeling. Rust natively covers HTTPS+JSON, JWT bearer auth, base64, Prometheus exposition, structured logging, and systemd notify.

## 18. Scope boundaries — what this exporter does NOT own
- **host node-exporter** owns host NIC/CPU/mem/disk; switch adds per-port +
  per-SFP-optical + L2 topology, not a replacement.
- **vyos-exporter** owns routing/PPPoE/firewall/NAT/DHCP + VLAN identity. Its
  future switch-FDB/LLDP scope should be narrowed to *router-visible* topology so
  it does not compete with this exporter's switch-side FDB/LLDP.
- **gigahub-exporter** owns the WAN/GPON fibre path.
- **Aether** owns install, systemd unit, credential delivery, Prometheus scrape
  config, dashboards, alert routing.

## 19. Aether deployment expectations
- Placement: `monitoring-stack` (10.0.2.3); scrapes 192.168.2.221 over HTTPS.
- Prometheus scrape job → exporter `/metrics`.
- Grafana dashboards: port traffic/errors, per-SFP optical, thermals/fans,
  topology (once observations ship), LAG.
- Alerts: over-temp / fan fault; port down (expected-up); rising errors/FCS; SFP
  optical drift (post-calibration); collector staleness. **Reboot alert deferred
  until a verified uptime/boot signal exists.**
- Credentials via the SOPS→vault-agent→systemd-credential path (§11).
- Optional: ClickHouse observations, Loki syslog.

## 20. Milestones
- **M0 Foundation:** runtime, config, HTTPS session manager (about→login→bearer→
  exit), snapshot cache, bounded-concurrency fetch, health/readiness.
- **M1 Core metrics [R][S][U]:** sensors; port statistics (after counter-width
  verification); port status (after schema); SFP temp/Vcc; whole-switch
  throughput recording rule.
- **M2 Calibration + candidates→verified:** DDM power/bias units; cable/FEC/LACP
  schemas via captured fixtures; LLDP/MAC observation contract.
- **M3 Hardening/release:** `check`, dashboards, alerts, multi-day soak, schema-
  drift handling, optional syslog→Loki.

## 21. Product decisions
| Topic | Decision |
|---|---|
| Data source | QSS v2 REST API over **HTTPS** (SNMP inadequate: 32-bit counters, no sensors/HC on this firmware) |
| Transport | Remote HTTPS from monitoring-stack, one reused JWT, bounded concurrency |
| Credential | Least-privilege account preferred; runtime via systemd credential, not direct SOPS |
| Throughput | Wide `ports/statistics` counters (width to verify); whole-switch = sum ports 1–16 |
| Identity/topology | Bounded observations, not labels; distinct source type from DHCP |
| PoE | Out of scope (400s) |
| Evidence bar | No candidate source ships without a captured fixture ≥ [R][S][U] |
| Language | **Rust** (twins with `vyos-exporter`) |

## 22. Open questions
1. ~212 v2 endpoints; only §8 probed. VLAN membership, ARP/IPv6 neighbor, loop-
   protect, RMON, per-port resource/breakout are unprobed candidates.
2. DDM `TxPower`/`RxPower` units (mW? → dBm) and `TxBias` scaling — confirm before publishing.
3. Port-statistics counter width, wrap, and reset/reboot behavior — verify via repeated + post-reboot samples.
4. JWT lifetime, expiry-error shape, base64 variant/padding.
5. A verified switch uptime/boot signal for reboot detection (absent from info/board).
6. Whether QSS supports a read-only account; if not, accepted-risk sign-off.
7. LLDP/MAC observation cardinality bounds, diff semantics, retention.
8. `ports/status` speed as numeric gauge vs bounded label; capability vs negotiated.
9. HTTPS certificate trust model (pin vs explicit CA) for the device's self-signed cert.
10. `docs/networking.md` drift (rack switch listed 10G SFP+ vs probed SFP28/25G; `.221` absent) — reconcile separately.

## 23. Definition of done
Ready for first stable release when it runs as a trusted Aether component:
reproducibly deployed on `monitoring-stack` over HTTPS with a least-privilege
credential, quiet when healthy, loud when stale/failing, publishing only
fixture-backed verified metrics (per-port traffic with verified counter
semantics, calibrated SFP optical, thermals) plus a bounded topology/identity
observation product — a switch-level view no host-side sensor can provide, with
every capability traceable to a captured probe fixture.
