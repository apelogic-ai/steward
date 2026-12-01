# Steward administrator Agent Runs API v1

Status: source-backed browser contract. This document defines the server
contract for the Agent Runs dashboard. It deliberately distinguishes
recorded facts from desired configuration and from data Steward does not
persist. The browser must never fill an unavailable field from a heuristic.

Applies to Steward 0.3.36.

The always-visible execution-log additions described below are part of Steward
0.3.27. The inference-usage additions are part of Steward 0.3.28. The
`spendReportReason` addition is part of Steward 0.3.30. Administrator cancel
and the `cancellation` field are part of Steward 0.3.36.

## Authority and privacy boundary

User operations are below `/app/api/v1/runs`; reads are restricted to the exact
canonical owner and mutations additionally require the browser CSRF proof.
Administrator reads and the administrator cancel mutation are below
`/admin/api/v1/all-runs` and require exact browser administrator authority;
the mutation also requires the browser CSRF proof. A member-role identity, Task identity,
runtime identity, provider credential, or Kubernetes bearer token is not
browser authority.

The run read model contains no input or output archives, command arguments,
provider payloads, raw logs, prompts, model output, token contents or input/output token breakdowns, credentials,
assertions, HTTP headers or bodies. A Task failure is reduced to a bounded
category and, for an allowlisted set of actionable failures, a fixed or
strictly validated plain-language `failureReason`; arbitrary stored failure
text is not returned. Execution logs are available only through the separate
bounded stream endpoint.

## Source and gap matrix

| Field | Source | Freshness | v1 representation |
|---|---|---|---|
| Canonical run ID | `task_submissions.task_uid` | Durable | Available. This identity is never replaced by an external correlation. |
| Workflow and coding-agent runtime | `task_submissions` | Submission snapshot | Available. |
| Submitter service, acting user and owner | `task_submissions` | Submission snapshot | Available under administrator authority. |
| Runtime UID and ownership | `task_submissions` | Durable binding | Available after binding; otherwise explicitly unavailable. |
| Current Task phase and finalization | `task_submissions` | Current durable state | Available with `updatedAt`. |
| Lifecycle timeline | append-only `task_lifecycle_events` | Recorded transactionally after migration | Complete for newly recorded Tasks. Migrated Tasks are explicitly `partial` because intermediate historical transitions cannot be reconstructed. |
| User Envelope revision | immutable Task authority snapshot | Submission snapshot | Available for v0.2 user Tasks; historical legacy-authority Tasks report unavailable. |
| Configured models and tool grants | immutable `task_submissions.runtime_spec` snapshot | Submission snapshot | Available as configured authority only, never described as calls. |
| Budget allocation | `task_submissions.runtime_spec.budget` | Submission snapshot | Available. |
| Observed spend | LiteLLM request logs, recorded in the latest append-only `spend_observations` row joined by `runtime_uid` | Observation timestamp | Available when request logs are readable; otherwise unavailable. A virtual-key budget counter is never presented as run spend. |
| Total tokens used | LiteLLM request logs, recorded in the latest append-only `spend_observations` row joined by `runtime_uid` | Observation timestamp | Returned as optional `observedSpend.totalTokens`. Missing, invalid, refused, or incomplete usage reports are `Not reported`; unknown request-log fields are ignored. Historical key-counter rows are not relabelled as request usage. |
| Per-run runtime limit | immutable direct or browser Task evidence | Submission snapshot | Available as `taskRuntimeMinutesLimit` when the Task requests an explicit limit at or below its effective ceiling. |
| Runtime-minute authority and usage | immutable User Envelope snapshot plus append-only `task_lifecycle_events` and runtime-minute observations/grants | Envelope-instance period/current observation | Available when the Envelope sets a limit. Usage is derived from running-to-terminal intervals clipped to the UTC month; it is not inferred from runtime age or added to the AgentRuntime CRD. |
| Inference calls, actual model, input/output token breakdowns | Not persisted by Steward | Unknown | Explicitly unavailable. Configured models and the aggregate total-token count are returned separately. |
| Tool calls and outcomes | Not persisted by Steward | Unknown | Explicitly unavailable. Granted tools are returned separately. |
| Runtime CPU, memory, storage and network use | Not persisted by Steward | Unknown | Explicitly unavailable. |
| GitHub repository/workflow/run URL | validated `DirectTaskBindingEvidence.sourceProvenance` submission snapshot | Submission snapshot | Available for direct GitHub Tasks; otherwise absent. The submitter idempotency key is never interpreted as GitHub metadata. |
| Workspace repositories and checkout paths | immutable direct or browser Task evidence | Submission snapshot | Available when the Task requested a workspace. Each entry preserves the exact repository, revision, destination, history request, and resolved evidence used for the Run. |
| Stages | append-only lifecycle stage events plus current Task binding/state | Transactional/current | Admission, runtime binding, execution, and finalization are available. |
| Execution step | bounded run presentation | Current | One agent-execution step names its stdout/stderr streams. Fine-grained agent steps are not claimed. |
| Failure | `task_submissions.failure_reason` | Terminal Task snapshot | A bounded category is always derived when possible. `failureReason` is returned only for allowlisted actionable cases such as an agent that could not start, an approved tool that could not complete a request, invalid coding-agent settings, missing required output, runtime or spending limits, and rejected inference requests; other stored text is withheld. |

`runtime_events` is not used for this API. It is not populated by the Task
controller and current runtime phase remains a CRD-status concern. Treating it
as a Task timeline would create an unaudited join and an incorrect source of
truth.

## Operations

### `GET /app/api/v1/runs` and `GET /admin/api/v1/all-runs`

Returns newest-first runs ordered by immutable `(created_at, task_uid)`. The
optional `cursor` is the last Task UUID from the preceding page. The store
resolves its immutable creation boundary, so concurrent phase or spend updates
cannot move a row between pages. An unknown or malformed cursor fails closed.

Supported query parameters:

- `limit`: 1 through 100; default 50;
- `cursor`: Task UUID;
- `phase`: one Task phase;
- `workflow`: exact non-empty workflow name;
- user list only: `runtimeUid` and `envelopeInstanceId`;
- administrator list only: `runtimeUid` and opaque `ownerUserId`.

Unknown query parameters are rejected.

Each response includes counts for every Task phase. Counts use the current
query with `phase` removed so phase chips remain useful while one phase is
selected. Administrator rows also include `ownerDisplayEmail` under the same
administrator authority as the list.

### Run detail and timeline

`GET /app/api/v1/runs/{taskUid}` and
`GET /admin/api/v1/all-runs/{taskUid}` return one canonical Steward Task read
model. A valid but absent Task UUID is `404`. The response uses the same summary
shape as the list and never resolves an external run in place of the Task UUID.

The corresponding `/timeline` routes return lifecycle events in `(at, id)`
order. Events include phase/finalization changes and bounded structured stage
events such as `admitted`, `runtimeBound`, `executionStarted`, and
`executionEnded`. Their payloads are typed: admission carries the pinned
Envelope revision and digest, runtime binding carries runtime UID and ownership,
and execution end carries a terminal exit category. Consumers must not invent
missing transitions.

An accepted coding-agent launch records `executionStarted` even when execution
logs are disabled and the process reaches a terminal state before the next
observation. `agent-start` means the launcher refused the process before that
acceptance. `tool-failed` means an approved tool could not complete the request;
it takes precedence over `output-missing` when the tool failure prevented the
required output.

With managed inference, releases after v0.3.36 also report
`inference-unreachable`: the coding agent could not complete a request to the
model gateway because the connection failed (refused or reset connection, DNS,
timeout, TLS, redirect, or a stream that ended early). `inference-key-rejected`,
`inference-budget-exhausted`, and `tool-failed` take precedence over it. The
Task's `failureReason` is then `inference_unreachable`.

`GET /app/api/v1/runs/{taskUid}/events` is the owner-scoped live-refresh
boundary. It holds one `text/event-stream` response open, emits a complete
atomic run-and-timeline `snapshot`, then emits `run` events when that state
changes. Events have monotonically increasing IDs. A reconnect with
`Last-Event-ID` replays retained events after that ID; a missing or expired gap
receives a new snapshot. Steward retains at most 128 events per Task, permits
at most four concurrent streams per user, returns `429` when that cap is
reached, sends a heartbeat comment every 15 seconds, and closes after the Task
is terminal and finalized. The browser uses `EventSource`; it does not fetch
poll this endpoint. An edge that fronts this route must disable response
buffering, preserve `Last-Event-ID`, and use an idle timeout longer than the
heartbeat interval.

`GET /app/api/v1/runs/{taskUid}/outputs` and its file-download subroute return
`409` with `{ "error": "outputs_pending" }` until the Task is finalized. The
run detail requests outputs, and exposes the inline-task save panel, only after
the atomic stream snapshot reports `Succeeded`.

### Execution logs

Beginning with Steward 0.3.16, a live OpenShell transcript is readable before
the Task becomes terminal, and terminal captured output remains readable
afterward.

Every ordinary Agent Task now retains its bounded streams after the process starts. The
snapshotted compatibility value `executionLog: off` does not suppress capture or hide streams in
Agent Runs. Provider-control operations remain structurally excluded, and a pre-execution
rejection has no process output.

`GET .../{taskUid}/logs/{stream}?after={byteOffset}` accepts only `stdout` or
`stderr`. It returns
`{ stream, content, truncated, sizeBytes, complete, partial }` and at most 64
KiB per read. `complete` becomes true when the Task is terminal and no more
bytes can arrive. `partial` is true when that terminal Task has no saved final
transcript and the response is the last bounded live snapshot; clients stop
polling but label that output as partial. The owner/admin scope of the parent
route applies unchanged.

For compatibility with the original endpoint, a request that omits `after`
receives the complete captured stream as `text/plain; charset=utf-8`. Both
representations are `no-store` and `nosniff`; new clients use the bounded JSON
representation with an explicit byte offset.

The task-authenticated alias
`GET /v1/tasks/{taskUid}/logs/{stream}?after={byteOffset}` returns the same bounded JSON shape.
It requires the Task bearer identity's exact submitter service and canonical owner; a mismatch is
indistinguishable from an absent Task. It does not grant browser or administrator authority.

### Cancel and re-run

`POST /app/api/v1/runs/{taskUid}/cancel` transitions the caller's eligible Task
to `cancelled` and returns `409` if the Task is already terminal; another
member's run returns `404`. `POST /admin/api/v1/all-runs/{taskUid}/cancel`
does the same for any run in the deployment and returns the administrator run
view, `404` for an unknown run and `409` for a terminal one; a non-administrator
session receives `403`. Administrator run detail does not expose re-run.

The first browser request to cancel a run is recorded. Run views then carry
`cancellation.requestedBy` (`owner` or `administrator`); administrator views
also carry `cancellation.requestedByDisplayEmail` when the requester has a
display email. Runs cancelled before this field existed, or cancelled only by a
service caller, have no `cancellation`.

`POST
/app/api/v1/runs/{taskUid}/rerun` takes an idempotency key
and creates a fresh Task against the same active Envelope instance for a
versioned Steward workflow. For a direct GitHub Task, it invokes GitHub's re-run
operation through the caller's governed connection with the exact
`github/actions_run_trigger/write` authority. Steward returns `202` while it
waits for a Task whose validated provenance has the same repository and GitHub
run ID and a higher attempt; browser retries reuse the same idempotency key.
This works for any valid workflow filename. Cloning the Task, copying old
provenance, or treating an idempotency key as provenance is forbidden.

## Availability model

Provider activity and correlation objects use one of:

- `available`: the named authoritative source supplied a value;
- `partial`: Steward has a bounded historical anchor but not the complete
  history;
- `unavailable`: Steward does not persist the value or no observation exists.

Every such object names its source and, when applicable, `observedAt`. An
unavailable object supplies a stable reason code, not a guessed value.

## Lifecycle and migration

The read model adds an append-only Task lifecycle table. A database trigger
records phase changes, finalization requests and finalization completion in the
same transaction as the Task row update. Migration anchors existing Tasks with
backfilled events but does not pretend to recover transitions that were not
stored. New Task reservations also snapshot the envelope revision used for
admission; existing rows retain `NULL` and surface that gap explicitly.

## Extension rules

- Add provider call summaries only when a reviewed persistence path records
  bounded metadata keyed to `task_uid` or its immutable `runtime_uid`.
- Never put raw logs, prompts, model output, request/response bodies or
  credentials into this read model.
- GitHub correlation writes validate structured repository, workflow, actor,
  ref, SHA, run ID/attempt, and caller-workflow fields. They never reinterpret
  `idempotency_key`.
- Live diagnostics are a separate bounded contract; this API remains useful
  when they are absent.
