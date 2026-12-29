# Spec: Rust Containerized Scoped Model Gateway

Status: Accepted baseline; Stories #21 and #22 implemented

This specification defines the migration of the controller-side scoped model
gateway from a per-run Python process to a long-lived, hardened Rust container.
It preserves the worker-facing Responses contract, credential boundary,
quotas, origin pinning, streaming behavior and fail-closed cleanup while
leaving the Python gateway installed as the legacy and rollback runtime.

The accepted baseline is tracked by [Epic #20](https://github.com/RahmatWahab/jcoding-automation/issues/20).
Implementation is delivered one dependency-ordered story and pull request at a
time.

## Documents

Read in order:

1. [requirements.md](requirements.md) — problem, scope, EARS requirements and
   requirement-to-story traceability.
2. [design.md](design.md) — socket boundaries, grant authority, upstream
   pinning, runtime selection, packaging and the executable contract oracle.
3. [tasks.md](tasks.md) — story order, verification, rollback impact and
   completion evidence.

## Accepted baseline artifacts

Story #21 materializes this specification and establishes one versioned
contract fixture set for both implementations:

- `contracts/model-gateway/v1/gateway-contract.json` contains provider-route,
  resolver, request, streaming, framing, quota, expiry, failure and production
  entrypoint cases.
- `scripts/tests/model_gateway_contract.py` drives the legacy Python gateway
  against those fixtures using an injected in-process transport and monotonic
  clock. It creates temporary Unix sockets only; it does not resolve or connect
  to a provider, call Codex or GitHub, or open a database.
- `ModelGatewayContractTest` runs that oracle in `businessValueMockTest`, which
  is also the test task behind `autonomyReleaseGate`.

Story #23 must consume the same fixture set rather than copying expected values
into a Rust-only interpretation.

## Story #22 control-plane implementation

Story #22 adds the standard-library-only Rust package under `gateway/`. It is
an additive control-plane service; no Java runtime path selects it yet and it
does not expose the worker-facing data socket or proxy provider traffic.

- `gateway/config.example.json` defines the version-1 operator configuration:
  separate absolute control/data socket paths, file-backed control and provider
  secrets, and named HTTPS provider routes with exact allowed-host sets.
- The controller-only Unix socket accepts one newline-terminated JSON request
  per connection for version-1 `health`, `create` and `revoke` operations.
- Grants are ephemeral in-memory authority binding one configured route,
  model, monotonic deadline, request quota and output ceiling.
- Invalid startup configuration emits a structured `gateway_not_ready` event
  and exits before binding authority. The implemented service also validates
  socket parent ownership/mode, creates an owner-only `0600` socket, bounds
  connections/frames/time/grants, redacts operational events and performs
  bounded SIGTERM/SIGINT cleanup.
- `./gradlew --no-daemon rustGatewayChecks` runs the toolchain preflight,
  formatter check, strict offline Clippy and focused Cargo tests. The existing
  `autonomyReleaseGate` depends on both that aggregate and the
  `businessValueMockTest` suite, so the unchanged required workflow executes
  both surfaces.

The exact wire contract, configuration fields, finite limits and failure
semantics are recorded in `design.md`; Story #22's verification evidence is
tracked in `tasks.md`. The control plane consumes no provider, DNS, TCP,
database or production credential.

## Baseline behavior note

The Python oracle characterizes the implementation as accepted on 2026-12-29.
For `/v1/responses`, the gateway forces `store=false`, removes `background`,
and clamps `max_output_tokens` to the grant ceiling. For
`/v1/responses/compact`, the current Python implementation preserves those
payload fields as supplied; the contract fixture asserts that a caller-supplied
`store=true` remains true upstream, which distinguishes pass-through from
forced suppression. Story #21 pins this compact pass-through baseline; Epic
R1.3 suppression applies to the target `/v1/responses` transform path and is
not claimed as implemented on compact. Story #23 must obtain an explicit
owner-approved compatibility decision and update Python, the fixture and this
SDD together before introducing any compact difference.

## Conventions

- One directory per feature specification, using a lowercase hyphenated slug.
- Each specification contains `README.md`, `requirements.md`, `design.md` and
  `tasks.md`.
- Requirements use stable `R#.#` identifiers. Stories and executable evidence
  refer back to those identifiers.
- Grants are ephemeral. No SQLite migration or durable grant state is
  permitted.
- The Python `model_bridge.py`, Python `model_gateway.py`, Bubblewrap worker
  boundary and Codex CLI remain present throughout this Epic.
