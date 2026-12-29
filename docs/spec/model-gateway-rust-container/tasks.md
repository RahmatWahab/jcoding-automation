# Tasks Document

## Epic

- **Epic ID**: #20 — Migrate the scoped model gateway to a hardened Rust Docker
  service
- **Status**: Accepted baseline; Stories #21–#22 implemented, Stories #23–#27
  pending
- **Related**: [requirements.md](requirements.md), [design.md](design.md)

## Delivery principles

- One dependency-ordered story and pull request at a time.
- Every story owns its implementation, focused tests, documentation delta and
  rollback impact.
- Python remains installed and functional until separate removal
  authorization.
- No story adds persistence for grants, a public TCP listener, a Java Docker
  dependency, or durable workflow-state changes.
- Container validation uses the trusted ephemeral GitHub workflow; feature PRs
  never edit that workflow or mount a Docker socket into an application
  container.
- Tests are deterministic and bounded. Do not add soak, overnight or unrelated
  full-repository runs.

## Story map

```mermaid
flowchart LR
  S21[#21 SDD baseline<br/>and Python oracle] --> S22[#22 Rust grant<br/>control plane]
  S22 --> S23[#23 Rust Responses<br/>data plane]
  S23 --> S24[#24 Hardened<br/>Docker service]
  S24 --> S25[#25 Java opt-in<br/>rust_container adapter]
  S25 --> S26[#26 Cross-runtime parity<br/>and fault evidence]
  S26 --> S27[#27 Container-first<br/>rollout and runbook]
```

## Story #21 — Establish the model-gateway SDD baseline and executable parity oracle

**Validates:** R1.1–R1.4 baseline, R2.3–R2.5 baseline, R3.2 baseline, R4.1
baseline, R7.1–R7.2 foundation<br>
**Depends:** none<br>
**Rollback impact:** none; production behavior is preserved and configured
workers still start the legacy Python process.

- [x] Add `README.md`, `requirements.md`, `design.md` and `tasks.md` under
  `docs/spec/model-gateway-rust-container/`.
- [x] Map R1–R7 to stories #21–#27 and named verification.
- [x] Record the accepted target architecture, limits, credential boundary,
  container hardening and trusted validation plane.
- [x] Separate Python gateway environment loading, grant state, server
  construction and `main()` without changing the production entrypoint.
- [x] Add trusted in-process transport and monotonic-clock injection points
  that cannot be enabled by worker input or an environment switch.
- [x] Add `contracts/model-gateway/v1/gateway-contract.json` as the shared
  versioned fixture set.
- [x] Add request scenarios for JSON, compact, SSE, auth, model/tool/media
  scope, output ceilings, ambiguous/invalid/oversized/chunked framing, quotas,
  redirects, uncertain upstream failure and expiry.
- [x] Pin the accepted Python compact baseline by sending `store=true` and
  asserting `store=true` upstream; Epic R1.3 suppression applies to the target
  `/v1/responses` transform path and is not claimed as implemented on compact.
- [x] Add origin, public-address resolver and production-entrypoint cases.
- [x] Assert provider response headers, worker headers, redirects, logs and
  responses do not leak credentials.
- [x] Add the reusable offline driver
  `scripts/tests/model_gateway_contract.py`.
- [x] Add `ModelGatewayContractTest` and include it in
  `businessValueMockTest` / `autonomyReleaseGate`.
- [x] Do not edit workflow YAML or branch protection.

**Focused verification**

```bash
./gradlew --no-daemon businessValueMockTest
```

Required evidence:

- `ModelGatewayContractTest` executes all 6 origin, 6 resolver, 12 request and
  2 production-entrypoint fixtures.
- The task output contains no synthetic provider secret or run token.
- The focused suite passes through the same Gradle task used by the required
  `autonomyReleaseGate` workflow.
- No live provider, Codex, GitHub, DNS, TCP provider connection or database is
  used.

**Completion evidence**

- SDD documents and traceability matrix.
- Versioned contract fixture and Python contract driver.
- Gradle registration and exact-head CI evidence.
- One reviewed PR linked to Epic #20.

## Story #22 — Implement the Rust gateway grant-control plane

**Validates:** R2.1, R2.3, R2.5, R3.1–R3.5, R4.1–R4.5, R5.5<br>
**Depends:** #21<br>
**Rollback impact:** none; no production path selects Rust yet.

- [x] Add the Rust workspace/crate and library/application boundaries.
- [x] Load named provider routes and provider/control secrets from startup
  configuration or secret files.
- [x] Reject missing, duplicate, ambiguous, non-HTTPS or non-allowlisted route
  configuration before readiness.
- [x] Implement a controller-only Unix socket with versioned health, grant
  create and grant revoke operations.
- [x] Bind every grant to one route, model, monotonic deadline, maximum request
  count and output ceiling.
- [x] Generate cryptographically strong identifiers/run tokens and compare
  credentials without timing leakage.
- [x] Bound control connections, request bytes, grants and operation duration.
- [x] Make create/revoke/quota/expiry updates atomic and ephemeral.
- [x] Emit generic structured events with no secret, token or sensitive input.
- [x] Add deterministic unit/property-style tests for accepted authority,
  malformed input, concurrency, expiry, duplicate/unknown identifiers and
  redaction.
- [x] Document the control protocol and fail-closed behavior in this SDD.

**Focused verification**

```bash
./gradlew --no-daemon rustGatewayChecks
```

`rustGatewayChecks` verifies `cargo`, `rustc`, `rustfmt`, and Clippy are present,
checks formatting, runs strict offline Clippy with `-D warnings`, and executes
all Rust targets with `--locked --offline`. The unchanged
`autonomyReleaseGate` depends on this aggregate and the existing
`businessValueMockTest` suite. The integration tests also inspect the real
`0700` parent and `0600` socket ownership/mode, capture structured events, and
exercise the compiled binary with SIGTERM.

**Completion evidence:** standard-library-only crate and example config,
deterministic unit/socket/restart/shutdown/redaction tests, exact-head Gradle
evidence, control protocol delta and PR linked to Epic #20.

**Rollback impact:** deleting/stopping the new service has no durable state or
production-path effect.

## Story #23 — Implement the Rust Responses data plane and pinned upstream proxy

**Validates:** R1.1–R1.4, R2.2–R2.5, R3.2–R3.4, R4.1–R4.2, R4.5<br>
**Depends:** #22<br>
**Rollback impact:** none; Java remains on the legacy Python process.

- [ ] Expose only `/v1/responses` and `/v1/responses/compact` on a separate
  data socket.
- [ ] Consume `contracts/model-gateway/v1/gateway-contract.json` directly in a
  Rust contract runner.
- [ ] Authenticate run tokens and bind model, route, deadline, request quota
  and output ceiling to the grant.
- [ ] Preserve JSON/SSE, framing, body, output, hosted-tool and remote-media
  behavior recorded by the Python oracle.
- [ ] Obtain an explicit owner-approved compatibility decision for the compact
  endpoint's R1.3 treatment and update Python, the fixture and this SDD
  together before introducing any intentional difference from Story #21's
  pinned pass-through baseline.
- [ ] Pin named routes to exact allowlisted public HTTPS addresses, verify
  certificates and reject redirects and non-public/mixed resolution.
- [ ] Forward only provider credential, content type and fixed Accept; strip
  cookies, arbitrary request headers and provider response headers.
- [ ] Reserve quota atomically before dispatch; consume it on every dispatched,
  failed, timed-out, cancelled or uncertain attempt.
- [ ] Enforce bounded active requests, connections, bodies, streams and
  deadlines with deterministic saturation.
- [ ] Add deterministic injected-transport/resolver tests for boundary,
  concurrency, cancellation, redirect and upstream failure cases.
- [ ] Prove the data socket cannot invoke control operations.
- [ ] Document intentional compatibility decisions and update this SDD.

**Focused verification**

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

No live provider or network is used.

**Completion evidence:** shared fixture results, security/quota/stream tests,
updated protocol design and PR linked to Epic #20.

**Rollback impact:** none; the deployed legacy workflow remains unchanged.

## Story #24 — Package the Rust gateway as a hardened Docker service

**Validates:** R2.1–R2.2, R4.3–R4.5, R6.1–R6.5, R7.3 support<br>
**Depends:** #23<br>
**Rollback impact:** additive operator artifacts; Java does not select them
yet.

- [ ] Add a multi-stage Dockerfile using pinned base images.
- [ ] Produce a minimal final image with only binary, CA trust data and
  required metadata.
- [ ] Add operator Compose/service configuration with separate control/data
  socket mounts and mounted versioned provider routes/secret.
- [ ] Run non-root; drop all capabilities; set `no-new-privileges`; use
  read-only root filesystem; define bounded memory, CPU, PIDs and log rotation;
  set an explicit restart policy.
- [ ] Define a local readiness health check that does not call a provider.
- [ ] Preserve socket ownership/modes across restart and bound SIGTERM cleanup.
- [ ] Ensure only the data socket is present in the worker-visible mount.
- [ ] Add focused `.github/agentic-mat/container-test.sh` build, inspection,
  health, restart, failure and shutdown checks without provider credentials or
  a Docker socket in application containers.
- [ ] Document secret provisioning, routes, socket ownership, health/logs,
  restart and operator rollback.
- [ ] Do not edit the trusted validation workflow.

**Focused verification**

```bash
./gradlew --no-daemon businessValueMockTest
```

The exact PR head must also pass `agentic-mat-container-validation`, and the
reviewer must inspect the uploaded `agentic-mat-container-evidence`.

**Completion evidence:** Docker build/inspect, Compose validation, image
contents/user/capabilities/limits, socket permissions, health, restart and
SIGTERM evidence, operator docs and PR linked to Epic #20.

**Rollback impact:** stop the additive container service; Python remains
unchanged.

## Story #25 — Integrate an opt-in `rust_container` gateway runtime into `WorkerIsolation`

**Validates:** R2.2, R3.1, R3.3, R5.1–R5.5<br>
**Depends:** #24<br>
**Rollback impact:** `python_process` is default when `runtime` is absent, so
existing installations are unchanged.

- [ ] Extend gateway config validation with `python_process` and
  `rust_container`; default to `python_process`.
- [ ] Require explicit valid controller control-socket and worker data-socket
  paths for `rust_container`.
- [ ] Create one bounded grant using configured model, route, timeout, request
  quota and output ceiling.
- [ ] Pass only the run token and data-socket visibility to
  `WorkerIsolation`; never expose control socket, route config, provider secret
  or Docker socket to Bubblewrap.
- [ ] Revoke in normal, failed, exception and interrupted cleanup; make repeat
  close idempotent.
- [ ] Fail closed on unavailable service, refused/invalid grant, lost service
  and cleanup failure.
- [ ] Preserve provider-canary and command construction for both runtimes.
- [ ] Keep Java free of Docker CLI/API/socket dependencies.
- [ ] Add offline tests for legacy defaults, validation, selection, grant
  lifecycle, cleanup and secret isolation.
- [ ] Document configuration and cleanup trace.

**Focused verification**

```bash
./gradlew --no-daemon businessValueMockTest
```

The focused run must exercise `Config`, `WorkerIsolation`, command
construction, cleanup and injected fake-gateway canary paths.

**Completion evidence:** focused tests, configuration examples/contract,
cleanup trace, proof of legacy default, absence of Java Docker authority and PR
linked to Epic #20.

**Rollback impact:** remove `runtime: rust_container` or set
`runtime: python_process`; restart the controller. No data migration is
required.

## Story #26 — Prove Rust-container parity, fault behavior and provider-canary compatibility

**Validates:** R1.1–R1.4, R2.1–R2.5, R3.2–R3.5, R4.1–R4.5, R5.2–R5.5,
R7.1–R7.3<br>
**Depends:** #25<br>
**Rollback impact:** defect fixes may harden either runtime, but selection
defaults remain unchanged.

- [ ] Run the same versioned fixtures through legacy Python and Rust container
  data planes and compare observable status, headers, stream framing and
  JSON/SSE behavior.
- [ ] Cover authentication, grant scope, model/tool/media restrictions,
  malformed/boundary bodies, output ceilings, quotas, expiry, revocation,
  saturation, restart and upstream refusal/timeout.
- [ ] Prove restart invalidates every old grant, restores sockets and ready
  state, and leaves Java cleanup/fail-closed semantics intact.
- [ ] Exercise fake-provider canary and one bounded live canary when credentials
  are supplied.
- [ ] Inspect worker environment/filesystem/mounts for provider-secret,
  control-socket and Docker-socket absence.
- [ ] Assert no prompt, response body, provider secret, run token or
  authorization value appears in logs or evidence.
- [ ] Exercise rollback from `rust_container` to `python_process` and confirm
  the same contract result.
- [ ] Register affected tests in the existing focused/business-value CI path
  without editing trusted workflow YAML or adding soak tests.
- [ ] Publish the R1–R4 and R7.1–R7.3 requirement-to-evidence matrix and
  residual risks.

**Focused verification**

```bash
./gradlew --no-daemon businessValueMockTest
```

`agentic-mat-container-validation` must pass on the exact final SHA for
container lifecycle/restart evidence. The reviewer must inspect the uploaded
image/runtime artifacts.

**Completion evidence:** cross-language differential results, failure matrix,
restart/Java lifecycle evidence, redacted fake/live canary receipt, rollback
exercise, exact-head CI and PR linked to Epic #20.

**Rollback impact:** restore `python_process`; grants are ephemeral and no
durable state moves.

## Story #27 — Enable container-first gateway selection and complete migration operations documentation

**Validates:** R5.1, R5.4, R6.4, R7.4–R7.5, E7–E9<br>
**Depends:** #26<br>
**Rollback impact:** `auto` selects Rust only for a fully configured valid
service; existing configurations and explicit `python_process` remain valid.

- [ ] Add validated container-first `auto` selection for a fully configured
  gateway service, with safe legacy fallback where documented.
- [ ] Preserve explicit `python_process` and `rust_container`; preserve missing
  `runtime` on legacy configs.
- [ ] Update `config/config.json.example`, setup, readiness, canary and
  deployment examples.
- [ ] Document control/data socket paths and ownership, secrets, resources, log
  limits, health/restart and ephemeral grants.
- [ ] Add a rollback runbook that switches to `python_process`, verifies worker
  contract and requires no data/state migration.
- [ ] Update this SDD and root README so requirements, design, config and
  operations agree.
- [ ] Record final R1–R7 story/test traceability, every story/PR, final main
  commit, focused CI/canary evidence and residual risks.
- [ ] Add focused configuration/readiness tests for legacy, explicit Rust,
  `auto` and partial/invalid combinations.
- [ ] Exercise one rollback path and retain the legacy Python resources.

**Focused verification**

```bash
./gradlew --no-daemon businessValueMockTest
```

Verify commands and links in the final documentation against the repository,
and confirm the exact-head `autonomyReleaseGate` and
`agentic-mat-container-validation` results.

**Completion evidence:** final SDD traceability, rollout/rollback exercise,
configuration/readme updates, exact-head CI/canary evidence and Epic #20
completion comment.

**Rollback impact:** explicit `runtime: python_process` restores the legacy
runtime without grants or durable state to migrate.

## Verification ownership summary

| Verification surface | Owner story | Required CI/evidence |
|---|---|---|
| Versioned contract fixture | #21 | `ModelGatewayContractTest` in `autonomyReleaseGate` |
| Rust control authority/properties | #22 | Focused Rust tests, formatting/clippy in #22 |
| Rust data plane and shared fixtures | #23 | Shared fixture + Rust focused tests in #23 |
| Image hardening/lifecycle | #24 | Exact-head `agentic-mat-container-validation` evidence |
| Java opt-in adapter/default preservation | #25 | Focused offline `businessValueMockTest` |
| Cross-runtime parity/restart/canary/rollback | #26 | Both focused Java/Rust suites + container validation |
| Container-first rollout/final docs | #27 | `businessValueMockTest`, rollback exercise, exact-head checks |

## Definition of Epic completion

Epic #20 is complete only when every story PR is merged and linked, all
R1–R7 rows have executable evidence on the final main commit, the container
inspection and canary prove no provider-secret leakage into worker-visible
surfaces, container-first selection and Python rollback both pass, and no
out-of-scope workflow or durable-state behavior changed.
