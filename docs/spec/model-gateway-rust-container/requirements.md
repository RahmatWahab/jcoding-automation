# Requirements Document

## Epic

- **Epic ID**: #20 — Migrate the scoped model gateway to a hardened Rust Docker
  service
- **Status**: Accepted baseline
- **Author**: repository owner
- **Accepted**: 2026-12-29
- **Related**: [design.md](design.md), [tasks.md](tasks.md)

## Introduction

The current scoped model gateway is a per-run Python process embedded in
`WorkerIsolation`. It is the security boundary between the sandboxed Codex
worker and the model provider:

- the worker has no provider credential and no general outbound network;
- the worker sends model traffic to a per-run Unix socket;
- the controller-side gateway validates the request, pins an allowlisted public
  HTTPS origin, enforces model and output limits, and keeps the provider secret
  outside the worker.

The feature works, but its implementation is coupled to Python and its lifetime
is tied to a Java child process. A standalone Rust container can provide
stronger isolation and clearer lifecycle, but migration must not weaken the
existing security, limits, compatibility or fail-closed behavior.

## Goal

Deliver a containerized Rust model gateway that:

- serves the existing worker-facing Responses data contract;
- accepts bounded per-run grants over a controller-only control socket;
- keeps the provider credential only in the gateway container;
- enforces the same origin, payload, request, output, time and streaming
  boundaries;
- is independently restartable, observable, resource-bounded and
  Docker-hardened;
- integrates through an opt-in Java adapter without giving the Java controller
  Docker-socket access;
- becomes the container-first selection only after parity and failure tests
  pass; and
- preserves the Python gateway as the legacy and rollback path.

## Explicit non-goals

- Changing the Java workflow, retry, locking or SQLite state machine.
- Allowing the worker to reach arbitrary provider hosts or credentials.
- Moving GitHub, Codex or project-under-test execution into the gateway.
- Removing the Python gateway in this Epic. Removal requires separate evidence
  and authorization.
- Adding multi-tenant hosting, persistent grant storage, public network
  listeners or HTTP management endpoints.
- Replacing Bubblewrap or the Codex CLI.

## Scope

In scope:

- Rust gateway crate and hardened Docker image.
- Controller-only grant creation/revocation over a Unix socket.
- Worker-facing `/v1/responses` and `/v1/responses/compact` over a separate
  Unix socket.
- Provider-origin pinning, HTTPS proxy, streaming, limits, concurrency and
  graceful shutdown.
- Java configuration and `WorkerIsolation` adapter behind explicit runtime
  selection.
- Cross-language contract, concurrency, fault, security and canary tests.
- Container-first rollout documentation and legacy fallback.

Out of scope:

- Replacing the provider protocol or Codex request format.
- Changing controller-side prompts, workflow phases or delivery policy.
- Persisting grants across gateway restarts.
- Exposing the gateway as a public TCP service.

## Glossary

- **Gateway container**: long-lived, least-privilege Rust process holding
  provider and control secrets.
- **Control socket**: controller-only Unix socket used to create and revoke run
  grants.
- **Data socket**: worker-visible Unix socket implementing the Responses
  endpoints.
- **Grant**: short-lived immutable policy containing model, provider route,
  deadline, request quota and output ceiling.
- **Run token**: random capability issued for one grant; it is the only model
  credential available to a worker.
- **Provider route**: named startup configuration for an allowlisted HTTPS base
  URL and host set.
- **Legacy runtime**: current per-run Python process launched by
  `WorkerIsolation`.

## Functional requirements

### R1 — Preserve the worker-facing contract

- **R1.1** WHEN a valid grant uses the data socket, THE GATEWAY SHALL accept
  the same `/v1/responses` and `/v1/responses/compact` request framing and
  produce compatible status, response headers and streamed response behavior.
- **R1.2** WHEN authentication, model scope, hosted-tool scope, remote-media
  scope, request framing, body size or output-ceiling validation fails, THE
  GATEWAY SHALL fail closed with the current observable rejection or an
  equivalent compatible result.
- **R1.3** THE GATEWAY SHALL set `store=false`, remove `background`, cap output
  tokens, forward only the required provider headers and never forward
  redirects, provider credentials, cookies or arbitrary client headers.
- **R1.4** THE GATEWAY SHALL accept normal SSE streaming and JSON responses
  without buffering an unbounded body.

Story #21 records the accepted Python compact endpoint as a compatibility
baseline: `/v1/responses/compact` preserves `store`, `background` and
`max_output_tokens` instead of applying the R1.3 response transform. R1.3
suppression applies to the target `/v1/responses` transform path and is not
claimed as implemented on compact. Story #23 must obtain an explicit
owner-approved compatibility decision and update Python, the contract fixture
and this SDD together before introducing any compact difference.

### R2 — Preserve and strengthen the credential/origin boundary

- **R2.1** THE PROVIDER SECRET SHALL exist only inside the gateway container
  via an operator-provisioned secret and SHALL never appear in Java
  configuration, a grant payload, worker environment, command line, logs,
  socket response or repository file.
- **R2.2** THE WORKER SHALL mount or access only the data socket surface, never
  the control socket, provider route configuration or secret.
- **R2.3** THE GATEWAY SHALL use named provider routes configured at container
  startup. A grant selects an existing route and cannot invent an upstream
  origin or allowed-host set.
- **R2.4** EVERY UPSTREAM REQUEST SHALL use HTTPS, exact allowlisted host
  validation, public-address resolution and certificate verification;
  redirects and non-public resolved addresses SHALL be rejected.
- **R2.5** THE GATEWAY SHALL authenticate run tokens and compare secrets in
  constant time.

### R3 — Make grants bounded and independently manageable

- **R3.1** THE CONTROLLER SHALL create a grant through the control socket,
  receiving a random run token and grant identifier bound to model, provider
  route, deadline, request limit and output ceiling.
- **R3.2** THE GATEWAY SHALL enforce grant expiry and request/output quotas
  atomically. A dispatched, failed, timed-out or uncertain upstream attempt
  SHALL consume its reservation.
- **R3.3** THE CONTROLLER SHALL be able to revoke a grant on worker completion
  or failure; reuse after revocation, expiry or quota exhaustion SHALL be
  rejected.
- **R3.4** CONCURRENT grant operations and data requests SHALL maintain the
  quota and authorization invariants without lost updates.
- **R3.5** GRANTS SHALL be ephemeral. Gateway restart SHALL invalidate every
  grant and fail closed rather than reconstructing authority.

### R4 — Bound reliability and resource behavior

- **R4.1** THE GATEWAY SHALL enforce finite limits for concurrent active data
  requests, request body, streamed response, control requests, grants,
  connection duration and shutdown time.
- **R4.2** WHEN capacity is exhausted, THE GATEWAY SHALL reject or close excess
  work deterministically without queueing unbounded memory or work.
- **R4.3** THE GATEWAY SHALL expose a non-secret local health check reporting
  ready/not-ready without making a provider call.
- **R4.4** ON SIGTERM, THE GATEWAY SHALL stop accepting new grants and requests,
  reject or finish bounded active work within the configured grace period,
  remove socket files and exit without leaving permanent state.
- **R4.5** THE GATEWAY SHALL emit structured operational events without
  prompts, response bodies, provider secrets, run tokens or credentials.

### R5 — Integrate without privilege expansion or legacy breakage

- **R5.1** THE JAVA CONTROLLER SHALL support explicit `python_process` and
  `rust_container` gateway runtimes. `python_process` SHALL remain the default
  until the rollout story is accepted.
- **R5.2** THE `rust_container` ADAPTER SHALL create/revoke grants over the
  control socket, pass only the run token and data-socket access to
  `WorkerIsolation`, and preserve closing behavior.
- **R5.3** THE JAVA CONTROLLER SHALL NOT require a Docker socket, provider
  secret, gateway source checkout or container-management privilege.
- **R5.4** THE EXISTING configuration, provider-canary behavior and worker
  isolation SHALL remain valid. Unknown runtime values SHALL fail
  configuration validation.
- **R5.5** A GATEWAY startup, protocol, restart, revocation or availability
  failure SHALL fail closed and preserve the existing worker-run cleanup
  semantics.

### R6 — Operate as a hardened Docker component

- **R6.1** THE IMAGE SHALL use a pinned runtime base, contain only the Rust
  binary and required trust data, run as non-root, drop all capabilities,
  enable `no-new-privileges`, use a read-only root filesystem and define a
  health check.
- **R6.2** THE CONTAINER SHALL receive secrets and provider-route configuration
  through versioned operator configuration/Docker secrets, never image build
  args or baked files.
- **R6.3** THE CONTROL AND DATA SOCKET VOLUMES SHALL have explicit ownership and
  mode requirements; the worker-visible volume SHALL expose only the data
  socket.
- **R6.4** THE SERVICE SHALL support bounded restart behavior, structured logs
  with rotation limits and an operator rollback to `python_process`.
- **R6.5** THE GATEWAY SHALL NOT require persistence. In-memory grants and
  socket files are disposable across restart.

### R7 — Prove parity and controlled rollout

- **R7.1** THE DELIVERY SHALL include executable cross-language parity evidence
  for accepted and rejected requests, streaming, quotas, revocation, expiry,
  concurrency and upstream failure.
- **R7.2** THE EXISTING focused/business-value test suite SHALL exercise both
  gateway runtimes without sleeping/soak tests or unrelated full-repository
  runs.
- **R7.3** THE PROVIDER CANARY SHALL complete through `rust_container` without
  exposing the provider secret to the worker.
- **R7.4** CONTAINER-FIRST SELECTION SHALL occur only after R7.1–R7.3 pass.
  Existing configurations without container sockets SHALL continue using
  `python_process` without breaking changes.
- **R7.5** THE ROLLBACK RUNBOOK SHALL restore `python_process` without data
  migration because grants are ephemeral and no durable state moves.

## Accepted Epic acceptance criteria

- **E1** Every story is merged, its issue is closed, and its acceptance
  evidence is linked.
- **E2** Both gateway runtimes pass the shared compatibility and security
  contract tests.
- **E3** A worker using `rust_container` reaches the model only through its
  scoped data socket and never receives the provider secret.
- **E4** Grant expiry, request exhaustion, revocation, concurrency saturation,
  gateway restart and upstream failure all fail closed.
- **E5** The container satisfies the hardening, resource-bound, health,
  socket-permission and redacted-observability requirements.
- **E6** Provider canary passes through the Rust container with the provider
  credential absent from worker-visible configuration and evidence.
- **E7** Container-first selection works when configured, while existing
  installations retain a tested `python_process` rollback.
- **E8** README, configuration example, SDD documents and rollout/rollback
  procedures match the implemented behavior.
- **E9** No legacy workflow, GitHub, persistence, branch-protection or worker
  behavior changes outside this gateway migration.

## Requirement-to-story traceability

| Requirement | Primary stories | Required verification |
|---|---|---|
| R1.1 | #21, #23, #26 | Shared fixtures through Python and Rust data sockets |
| R1.2 | #21, #23, #26 | Rejection matrix for auth, scope, framing and ceilings |
| R1.3 | #21, #23, #26 | Upstream transform/header assertions and differential parity |
| R1.4 | #21, #23, #26 | Incremental SSE flush and bounded stream tests |
| R2.1 | #21, #24, #25, #26 | Response/log redaction and worker visibility inspection |
| R2.2 | #22, #23, #24, #25, #26 | Separate socket mounts and worker access tests |
| R2.3 | #21, #22, #23, #25 | Named-route configuration and unknown-route rejection |
| R2.4 | #21, #23, #26 | Origin, HTTPS, resolver, certificate and redirect tests |
| R2.5 | #21, #22, #23, #25 | Token capability and constant-time comparison tests |
| R3.1 | #22, #25 | Control create request/response and Java adapter tests |
| R3.2 | #21, #22, #23, #26 | Atomic reservation, failed-attempt and expiry scenarios |
| R3.3 | #22, #25, #26 | Revoke and cleanup-path tests |
| R3.4 | #22, #23, #26 | Deterministic concurrent create/data tests |
| R3.5 | #22, #24, #26 | Restart invalidation test |
| R4.1 | #21, #22, #23, #24 | Limit constants and boundary tests |
| R4.2 | #22, #23, #26 | Non-blocking saturation and bounded memory evidence |
| R4.3 | #22, #24, #26 | Local readiness/health without provider call |
| R4.4 | #22, #23, #24, #26 | Bounded SIGTERM and socket cleanup test |
| R4.5 | #22, #23, #24, #26 | Structured event and redaction assertions |
| R5.1 | #25, #27 | Default and explicit runtime selection tests |
| R5.2 | #25, #26 | Grant lifecycle and worker mount/environment tests |
| R5.3 | #25, #26 | Controller command/configuration inspection |
| R5.4 | #25, #27 | Legacy config, canary and unknown-runtime tests |
| R5.5 | #25, #26 | Gateway unavailable/invalid/lost-service failure tests |
| R6.1 | #24, #26 | Pinned image build and `docker image inspect` evidence |
| R6.2 | #24, #26 | Mounted secret/config inspection and image history check |
| R6.3 | #24, #26 | Volume, ownership and permission inspection |
| R6.4 | #24, #26, #27 | Restart/log-limit inspection and rollback runbook |
| R6.5 | #24, #26 | Restart invalidation and no-persistence inspection |
| R7.1 | #21, #23, #26 | Differential fixture and fault-matrix evidence |
| R7.2 | #21, #25, #26 | Focused `autonomyReleaseGate` execution on exact head |
| R7.3 | #24, #26 | Rust-container canary with worker-secret inspection |
| R7.4 | #27 | Container-first selection and legacy fallback tests |
| R7.5 | #27 | Executed rollback exercise |

## Story #21 executable baseline evidence

The versioned fixture `contracts/model-gateway/v1/gateway-contract.json`
contains 6 origin cases, 6 resolver cases, 12 request scenarios and 2
production-entrypoint cases. The generic driver
`scripts/tests/model_gateway_contract.py` asserts:

- exact successful and rejected `/v1/responses` and
  `/v1/responses/compact` outcomes;
- compact `store=true` pass-through, which fails if the gateway forces
  `store=false` or otherwise rewrites the accepted compact baseline;
- response and upstream header allowlisting;
- model, hosted-tool, remote-media, output-ceiling and payload limits;
- malformed JSON, ambiguous, missing, incomplete, oversized and chunked
  request framing;
- incremental SSE flush before upstream completion;
- quota consumption on success, redirect and uncertain upstream disconnect;
- expired grants rejected without a provider attempt;
- non-public or mixed DNS resolutions rejected before socket creation;
- provider/run-token redaction from worker responses and logs; and
- the production `main()` entrypoint binds a 0600 socket, fails closed on
  invalid origin configuration and does not emit test credentials.

The suite is registered in `businessValueMockTest`, the task executed by the
repository's `autonomyReleaseGate` CI workflow. No workflow YAML is edited by
Story #21.

## Story #22 control-plane evidence

Story #22 implements the grant-control requirements without introducing any
provider data-plane or production selection path:

- Startup loader validation proves every named route, exact allowed-host set,
  provider secret, control secret and socket path before readiness. Invalid
  configurations emit only a bounded `gateway_not_ready` reason and never bind
  a socket.
- The controller-only Unix socket exposes version-1 `health`, `create` and
  `revoke` operations over one newline-terminated JSON request per connection.
- Create responses contain only protocol success fields, a random 128-bit
  grant identifier, a random 256-bit run token and the configured data-socket
  metadata. Provider/control secrets, route and model values do not cross back
  through responses or operational events.
- The synchronized in-memory authority enforces route/model and finite policy
  bounds before allocation, uniquely generates identifiers/tokens, checks
  monotonic expiry at the exact deadline, consumes request quota atomically
  and isolates duplicate or unknown revocation identifiers.
- Fixed-seed authority tests, barrier-synchronized socket concurrency tests,
  restart tests, subprocess SIGTERM tests and captured-event scans cover
  deterministic malformed input, non-partial allocation, expiry, revocation,
  saturation, cleanup and redaction without a live provider.

The finite control limits and exact fail-closed behavior are normative in
`design.md`. The checks are invoked through `rustGatewayChecks` from the
unchanged `autonomyReleaseGate` workflow.
