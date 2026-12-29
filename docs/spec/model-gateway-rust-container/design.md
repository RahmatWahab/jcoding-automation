# Design Document

## Epic

- **Epic ID**: #20 — Migrate the scoped model gateway to a hardened Rust Docker
  service
- **Status**: Accepted baseline
- **Related**: [requirements.md](requirements.md), [tasks.md](tasks.md)

## Overview

The migration replaces the execution and packaging of the security boundary,
not the worker protocol. The target is a long-lived Rust gateway started by
the operator. It exposes two Unix sockets with different authority:

- a controller-only **control socket** for ephemeral grant lifecycle
  operations; and
- a worker-visible **data socket** implementing only `/v1/responses` and
  `/v1/responses/compact`.

The Java controller never receives Docker authority and never receives the
provider secret. It asks the existing gateway service for a bounded grant, then
gives Bubblewrap only the returned run token and data-socket visibility. The
existing per-run Python gateway remains available for rollback.

Story #21 does not proxy traffic through Rust and does not alter Java runtime
selection. It records the accepted design and makes the Python behavior
executable as the compatibility oracle for later stories.

## Current architecture (as-is)

```mermaid
flowchart LR
  Worker[Codex worker<br/>private network] -->|127.0.0.1:18443| Bridge[model_bridge.py]
  Bridge -->|/home/worker/provider.sock| Python[model_gateway.py<br/>per-run Python process]
  Python -->|pinned HTTPS| Provider[allowlisted provider]
  Controller[WorkerIsolation] -->|run token + secret env| Python
  Controller -->|copy scripts into throwaway home| Worker
```

The Python gateway currently receives its grant values as environment
variables when `WorkerIsolation` starts it. The worker namespace sees the
limited response contract through `model_bridge.py`; it never receives the
provider secret.

## Target architecture (to-be)

```mermaid
flowchart LR
  Operator[Operator deployment] -->|provider secret + named routes| Gateway[Rust gateway container]
  Controller[Java controller<br/>no Docker socket] -->|control.sock<br/>create/revoke/health| Gateway
  Worker[Codex worker<br/>only data volume|data.sock] --> Gateway
  Gateway -->|pinned public HTTPS| Provider[allowlisted provider]
  Controller -->|legacy rollback| Legacy[Python per-run gateway]
```

### Deployment boundary

- The gateway is a long-lived, independently restartable container.
- `control.sock` is mounted only into the controller context.
- `data.sock` is the only gateway artifact exposed to the worker namespace.
- Provider route configuration and the provider secret are startup-mounted
  operator data, never grant fields or worker-visible files.
- The process listens on no public TCP socket.
- The worker-side bridge keeps its existing loopback-to-Unix-socket behavior.

### Data-plane authority

The data plane accepts HTTP/1.0-compatible POST requests on the two Responses
paths. The current accepted behavior is the compatibility baseline:

1. Reject unsupported paths with 403 before authentication.
2. Compare the supplied bearer credential with the grant run token in constant
   time; reject missing/wrong credentials with 401.
3. Enforce a single bounded Content-Length or chunked framing, rejecting
   ambiguous/incomplete framing and bodies over 8 MiB with 400.
4. Parse JSON and require the grant's exact model.
5. Reject hosted tools other than `function` and `custom`, and reject remote
   `file_url`/`image_url` values that are not inline `data:` values.
6. Atomically reserve one request against the grant deadline and request quota;
   exhausted/expired grants return 429.
7. For `/v1/responses`, set `store=false`, remove `background`, and clamp
   `max_output_tokens` to the grant ceiling. Preserve normal optional fields.
8. Route only through the configured provider route, reject redirects, strip
   arbitrary response headers, and stream provider bytes without an unbounded
   buffer.
9. A reserved request remains consumed whether upstream succeeds, fails,
   redirects, times out or produces an uncertain connection outcome.

### Compact endpoint compatibility

The accepted Python baseline treats `/v1/responses/compact` as a distinct
contract: it performs authentication, model/tool/media validation, quota and
route enforcement, but does not rewrite `store`, `background` or
`max_output_tokens`. The fixture therefore sends `store=true` and asserts that
the upstream request also contains `store=true`, distinguishing pass-through
from forced suppression. Story #21 pins the accepted compact baseline; Epic
R1.3 suppression applies to the target `/v1/responses` transform path and is
not claimed as implemented on compact. Story #23 must obtain an explicit
owner-approved compatibility decision and update Python, the fixture and this
SDD together before introducing any compact difference. A silent Rust/Python
difference is not permitted.

### Control-plane authority

Story #22 establishes the versioned controller-only protocol. The shape is
fixed here so grant authority does not leak into the data contract:

```mermaid
sequenceDiagram
  participant J as Java controller
  participant G as Rust gateway
  participant W as Worker
  participant P as Provider
  J->>G: create(route, model, ttl, requests, output ceiling)
  G-->>J: grant_id + random run_token + data endpoint metadata
  J->>W: only run token + data socket visibility
  W->>G: POST /v1/responses (Bearer run_token)
  G->>P: pinned HTTPS request (provider secret)
  P-->>G: JSON or SSE
  G-->>W: bounded compatible response
  J->>G: revoke(grant_id)
  G-->>J: idempotent acknowledgement
```

- A grant is immutable after creation and is bound to one named provider route,
  model, monotonic deadline, request limit and output ceiling.
- Run tokens and grant identifiers are cryptographically random.
- Create, revoke reserve/check, quota consumption and expiry use synchronized
  in-memory state so concurrent operations cannot lose updates.
- The gateway stores no grant after process exit. Restart starts empty and is
  therefore fail-closed for all old tokens.
- Creating/revoking unknown or duplicate identifiers cannot mutate another
  grant.

The data socket has no route listing, grant administration, health-management
or secret-bearing control operation.

#### Implemented Story #22 wire contract

Story #22 implements the controller surface in `gateway/` with newline-
terminated JSON over a controller-only Unix `SOCK_STREAM`. A connection carries
exactly one request; responses are one newline-terminated JSON object of at
most 4 KiB. The common fields are integer `"version": 1` and `"operation"`.
Boolean values are never interpreted as integers, duplicate or unknown fields
are rejected, and unsupported versions return `unsupported_version` before
authority is inspected.

Health is local-only and requires no control credential:

```json
{"version":1,"operation":"health"}
{"version":1,"ok":true,"ready":true,"surface":"control"}
```

Create requires the exact fields `control_token`, `route`, `model`, `ttl_ms`,
`max_requests` and `max_output_tokens` in addition to the common fields. The
success response contains only the common success fields, the grant ID, run
token and fixed data-endpoint metadata:

```json
{
  "version": 1,
  "ok": true,
  "grant_id": "<32 lowercase hex characters>",
  "run_token": "<64 lowercase hex characters>",
  "data_endpoint": {
    "transport": "unix_http",
    "socket": "/run/gateway/data.sock",
    "paths": ["/v1/responses", "/v1/responses/compact"]
  }
}
```

Revoke requires `control_token` and a syntactically valid 32-character
lowercase-hex `grant_id`. An existing grant returns `"result":"revoked"`;
repeated or unknown identifiers return `"result":"not_found"` and cannot
mutate another grant. Create and revoke authenticate `control_token` by
decoding 256 bits and comparing the fixed-size value in constant time. A
health request succeeds only while the service is accepting work.

Error responses contain only:

```json
{"version":1,"ok":false,"code":"invalid_request"}
```

The stable codes are `invalid_request`, `unsupported_version`, `unauthorized`,
`invalid_route`, `invalid_model`, `invalid_limit`, `capacity_exhausted`,
`not_ready` and `internal`. Route identifiers are 1–64 ASCII bytes. Models are
1–128 printable non-whitespace ASCII bytes. Limits must be integer values
inside their documented ranges. Malformed, unauthorized or out-of-range
requests allocate no grant. CSPRNG failure and repeated identifier collisions
return `internal` without partially inserting state.

#### Implemented configuration contract

The version-1 configuration schema is:

```json
{
  "version": 1,
  "control_socket": "/run/gateway/control.sock",
  "data_socket": "/run/gateway/data.sock",
  "control_secret_file": "/run/secrets/gateway-control-token",
  "routes": {
    "primary": {
      "base_url": "https://api.openai.com/v1",
      "allowed_hosts": ["api.openai.com"],
      "provider_secret_file": "/run/secrets/provider-api-key"
    }
  }
}
```

The configuration contains secret-file references only. The control secret
file must contain exactly 64 lowercase hexadecimal characters with one
optional trailing LF. Provider secret files are read as 1–8,192 raw bytes. A
route's `base_url` starts with `https://`, may use only the lowercase valid
DNS host form and optional explicit port 443, and rejects user info, queries,
fragments, control characters and whitespace. `allowed_hosts` is a non-empty,
duplicate-free set of valid lowercase hostnames and must contain the base
host. The configured route and its provider secret are loaded before readiness
but never appear in responses or events.

Both socket paths are absolute, distinct, at most 256 bytes, and cannot contain
`.`/`..` traversal segments or doubled separators. The direct control-socket
parent must already exist as a non-symlink directory owned by the effective
user with exact mode `0700`. A pre-existing path at the control socket is never
deleted: startup fails closed unless this process creates that inode. Binding
uses a restrictive process umask, then sets and verifies owner-only mode `0600`
before readiness. Shutdown removes only the verified server-owned socket
inode.

### Provider route pinning

Startup configuration defines named routes. Each route contains an exact HTTPS
base URL and allowed host set. Validation rejects plain HTTP, user info, query
or fragment components, unknown hosts and ambiguous/duplicate configuration
before the socket becomes ready.

For every upstream attempt the transport:

- selects only the grant's named route;
- resolves the configured host and rejects an empty result or any non-public
  address;
- connects to a validated resolved address;
- verifies the certificate for the configured hostname;
- refuses redirects; and
- sends only the provider credential, JSON content type and fixed Accept
  header required for the Responses call.

No client cookie, arbitrary client header, run token or redirect target is
forwarded upstream. No provider response header except bounded Content-Type is
forwarded to the worker.

### Resource bounds and failure behavior

The accepted Python baseline establishes these concrete defaults:

| Boundary | Accepted baseline |
|---|---|
| Active data handlers | 8; excess connection closes without queueing |
| Request body | 8 MiB |
| Provider response body | 32 MiB |
| Per-connection socket timeout | 30 seconds |
| Upstream attempt timeout | 1–300 seconds, bounded by grant deadline |
| Request quota | Grant-provided positive integer |
| Output ceiling | Grant-provided positive integer |
| Grant lifetime | Grant-provided monotonic TTL |
| Active control connections | 32; excess accepted connections close without queueing |
| Control listener backlog | 64 |
| Control request frame | 16 KiB excluding the terminating LF |
| Control response frame | 4 KiB including the terminating LF |
| Control operation deadline | 2 seconds per connection using one absolute monotonic deadline |
| Live grants | 1,024; expired grants are pruned before capacity admission |
| Grant TTL | 1–86,400,000 milliseconds |
| Request quota | 1–4,096 |
| Output ceiling | 1–131,072 tokens |
| Configuration file | 64 KiB |
| Socket path | 256 bytes |
| Provider secret file | 1–8,192 raw bytes |
| Control secret file | 64 lowercase hex characters plus one optional LF |
| Graceful shutdown | 5 seconds |

Story #22 implements the control-side limits above and the five-second SIGTERM
grace period; Stories #23–#24 add the finite data-plane values and container
restart/volume checks. Saturation rejects or closes excess work instead of
starting unbounded tasks. A shutdown flag rejects already-accepted authority
operations with `not_ready`, stops acceptance, waits for active connection
guards up to the deadline, removes server-owned socket files and exits without
durable state. A worker that cannot finish by the deadline is forced out when
the process exits; the shutdown event records the remaining active count.

Operational events are single-line JSON written to stderr. Their allowed
names are `gateway_ready`, `gateway_not_ready`, `control_request`,
`control_connection`, `control_saturation` and `control_shutdown`. They contain
event name, outcome, recognized fixed operation, bounded counts and fixed
reason codes only. They never include prompts, response bodies, provider
secrets, control/run tokens, grant identifiers, routes, models,
authorization headers or complete invalid inputs. Invalid startup
configuration emits exactly a bounded `gateway_not_ready` reason and exits
nonzero before binding authority.

### Java integration and runtime selection

Story #25 adds explicit `codex.gateway.runtime`:

- `python_process` — existing per-run implementation and default for
  configurations that omit `runtime`;
- `rust_container` — controller client for the already-deployed gateway.

Story #27 may add `auto`, which selects Rust only when the full required
control/data endpoint configuration is present and valid; otherwise it retains
the documented safe legacy selection. Unknown values fail validation.

The Java adapter:

- calls create over the controller-only socket;
- puts only the run token in `WorkerIsolation.modelEnvironment()`;
- mounts only the data socket path into the worker namespace;
- revokes by grant ID in every normal, failed and interrupted cleanup path; and
- treats unavailable service, malformed metadata, lost service and refused
  revocation as fail-closed run failures.

The adapter contains no Docker CLI/API client and has no Docker-socket
dependency.

### Hardened container

Story #24 supplies the operator image and Compose definition:

- multi-stage build with pinned base images;
- final image contains the Rust binary, required CA trust data and minimal
  runtime metadata only;
- non-root user, all capabilities dropped, `no-new-privileges`, read-only root
  filesystem and explicit health check;
- separate host-mounted control and data directories with explicit ownership
  and modes;
- bounded CPU, memory, PIDs and log rotation;
- bounded restart policy; and
- provider secret and route configuration mounted from operator-owned
  versioned configuration or secret files, never baked into an image layer.

## Story #21 executable contract oracle

### Versioned reusable fixtures

`contracts/model-gateway/v1/gateway-contract.json` is the single expected
behavior source. Its top-level contract includes:

- fixed synthetic provider route, model, run token and provider secret;
- requirement-level redaction markers;
- origin acceptance cases;
- resolver public-address cases;
- production entrypoint cases; and
- named request scenarios containing upstream specifications, client requests
  and observable expectations.

The fixture is outside the Java resource tree so a future Rust test runner can
load the identical file without Java resource plumbing.

### Python injection seam

To test the real handler and Unix-socket transport deterministically, Story #21
separates module setup from process startup:

- `GatewayConfig.from_environment()` performs the existing production
  environment loading, secret removal and origin validation;
- `GrantState` owns the per-server deadline, request counter and lock;
- `Server` accepts optional trusted `upstream_factory` and `clock` callables
  from in-process code; and
- `main()` calls `serve(GatewayConfig.from_environment())`, preserving the
  production process behavior.

No environment variable, request field, CLI argument or socket message can
enable the test transport or fake clock. Only trusted in-process code can
inject them. The production entrypoint is separately exercised by the driver
with all required environment variables and no provider connection.

The injected upstream implements the same small connection interface used by
the handler, returns deterministic JSON/SSE chunks, records upstream headers,
can hold a stream after its first chunk to prove incremental flushing, and can
simulate connection loss. Expiry advances are armed before the client connects
but applied only inside the accepted request-handler thread when it checks
grant authority. The accept loop therefore stays alive regardless of client
scheduling, so expiry and quota cases contain no sleeps.

### Driver and Gradle registration

`scripts/tests/model_gateway_contract.py`:

1. loads the gateway module without running `main()`;
2. checks origin and resolver acceptance;
3. starts one temporary Unix-socket server per scenario;
4. sends real HTTP wire bytes and validates status, headers, body, stream
   timing, upstream path/JSON/headers, request count and redaction;
5. verifies socket mode `0600`; and
6. launches the production entrypoint as a subprocess for valid and invalid
   startup checks.

`ModelGatewayContractTest` invokes the driver with `python3`, enforces a
bounded 60-second timeout and asserts the summary plus secret-free output. The
class is included in `businessValueMockTest`, so `autonomyReleaseGate` executes
it in required CI. Workflow YAML and branch protection are unchanged.

## Trusted container validation plane

The three Codex role containers remain Docker-free. They contain no Docker
Engine, receive no Docker socket and use no privileged Docker-in-Docker.

Container build and runtime validation runs through the trusted repository
workflow `.github/workflows/agentic-mat-container-validation.yml` on an
ephemeral GitHub-hosted runner. It:

- receives read-only repository permission and no provider or production
  secrets;
- builds Dockerfiles whose context contains changed files;
- validates changed Compose files;
- runs a bounded `.github/agentic-mat/container-test.sh` when present;
- uploads image-build, image-inspection, Compose and lifecycle evidence; and
- exposes the exact-head check `agentic-mat-container-validation`.

Feature PRs may add or update container test code but must not edit that
workflow. The controller and reviewer require successful exact-head workflow
evidence before merge.

## Residual migration risks

- The Python compact endpoint's pass-through behavior is pinned by Story #21
  as the legacy baseline. Epic R1.3 suppression applies to the target
  `/v1/responses` transform path; Story #23 must obtain an explicit
  owner-approved compatibility decision and update Python, the fixture and the
  SDD together before changing compact behavior.
- The Python baseline suppresses operational logs. Story #22's structured
  redacted events are therefore additive for Rust and must not become a new
  disclosure surface.
- Socket directory ownership and chmod-restored modes depend on operator
  volume setup. Story #24 must test restart and host ownership, not only
  in-container creation.
- Rollback restores a new per-run Python process; it never migrates grants
  because no grant authority is durable.
