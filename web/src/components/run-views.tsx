"use client";

import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { type ReactNode, useCallback, useEffect, useMemo, useState } from "react";

import {
  allRun,
  allRunTimeline,
  cancelAnyRun,
  cancelMyRun,
  detectWorkflow,
  dispatchTask,
  githubRunStatus,
  myRun,
  myRunOutputs,
  myRunTimeline,
  publishTask,
  rerunMyRun,
  type AllRunsResponse,
  type BrowserRunResponse,
  type BrowserRunTimelineResponse,
  type BrowserRunOutputsResponse,
  type BrowserRunView,
  type GithubRepositoryView,
  type GithubRunStatusResponse,
  type MyRunsResponse,
  type PublishTaskResponse,
  type WorkspaceEvidence,
  type WorkflowDetectionResponse,
} from "@/api-client";
import { DiagnosticDetails } from "@/components/diagnostic-details";
import { DataTable, FilterChips } from "@/components/hs";
import { ConfirmationDialog } from "@/components/hs/confirmation-dialog";
import { classifyConnectionMutationFailure, type ConnectionMutationState } from "@/components/connection-mutation-state";
import { ExecutionLogPanel } from "@/components/run-log-view";
import { formatDuration, formatMoney } from "@/components/presentation-values";
import { classifyMutationFailure, type MutationFailureState } from "@/data/mutation-state";
import type { ExecutionLogStream } from "@/data/execution-log";
import { RepositoryResource, useGithubRepositories } from "@/data/github-repositories";
import { useApiResource } from "@/data/use-api-resource";
import { loadAllMyRuns, loadAllRuns } from "@/data/paginated-api";
import { useSession } from "@/session/session-context";
import { EmptyState, PageHeader, ResourceBoundary, StatusBadge } from "@/components/workspace-ui";

function dateTime(value: string): string {
  const parsed = new Date(value);
  return Number.isNaN(parsed.valueOf()) ? value : parsed.toLocaleString();
}

export function runOriginLabel(origin: BrowserRunView["origin"]): string {
  return ({
    api: "External caller",
    browser: "HyperShell",
    connections: "Connections",
    "github-actions": "GitHub Actions",
    unknown: "Earlier run",
  } as Record<string, string>)[origin] ?? origin;
}

export function runCallerLabel(run: BrowserRunView): string | null {
  return run.caller ? `Triggered by ${run.caller.service} · ${run.caller.label}` : null;
}

function safeCallerUrl(value: string | null | undefined): string | null {
  if (!value) return null;
  try {
    return new URL(value).protocol === "https:" ? value : null;
  } catch {
    return null;
  }
}

export function RunAttribution({ run }: Readonly<{ run: BrowserRunView }>) {
  const callerUrl = safeCallerUrl(run.caller?.url);
  return <>
    {run.trigger ? <div className="mt-2 text-sm text-muted-ink">Triggered by <strong className="font-medium text-ink">{run.trigger.actor}</strong> via {run.trigger.event} · <a href={run.trigger.runUrl} rel="noreferrer" target="_blank">{run.trigger.repository}@{run.trigger.ref} ({run.trigger.sha.slice(0, 7)})</a> · <RunDuration createdAt={run.createdAt} phase={run.phase} updatedAt={run.updatedAt} /></div> : run.caller ? <div className="mt-2 text-sm text-muted-ink">Triggered by <strong className="font-medium text-ink">{run.caller.service}</strong> · {callerUrl ? <a href={callerUrl} rel="noreferrer" target="_blank">{run.caller.label}</a> : run.caller.label} · <RunDuration createdAt={run.createdAt} phase={run.phase} updatedAt={run.updatedAt} /></div> : <div className="mt-2 text-sm text-muted-ink">Started {dateTime(run.createdAt)} · <RunDuration createdAt={run.createdAt} phase={run.phase} updatedAt={run.updatedAt} /></div>}
    <div className="mt-1 text-sm text-muted-ink">Origin: {runOriginLabel(run.origin)}{run.package ? ` · Package: ${run.package.source} @ ${run.package.revision} · ${run.package.path} · Prompt: ${run.package.promptSource}` : ""}</div>
  </>;
}

function workspaceHistoryLabel(value: unknown): string {
  if (value === "none") return "files only";
  if (value === "full") return "full history";
  if (value && typeof value === "object" && "depth" in value && typeof value.depth === "number") return `depth ${value.depth}`;
  return "history unavailable";
}

export function workspaceRepositoryLabel(value: string): string {
  try {
    const url = new URL(value);
    const segments = url.pathname.split("/").filter(Boolean);
    if (segments.length < 2) return value;
    const repository = segments.at(-1)?.replace(/\.git$/i, "");
    const owner = segments.at(-2);
    return owner && repository ? `${owner}/${repository}` : value;
  } catch {
    return value.replace(/\.git$/i, "");
  }
}

export function WorkspaceEvidencePanel({ workspace }: Readonly<{ workspace: WorkspaceEvidence }>) {
  return <section className="rounded-card border bg-panel p-5"><div className="flex flex-wrap items-start justify-between gap-3"><div><h2 className="font-semibold">Workspace</h2><p className="mt-1 text-xs text-muted-ink">Resolved and pinned before the run started.</p></div><code className="max-w-full break-all text-xs text-muted-ink">{workspace.workspaceDigest}</code></div><div className="mt-4 grid gap-3">{workspace.entries.map((entry) => entry.type === "git" ? <div className="rounded-control border p-4" key={entry.name}><div className="flex flex-wrap items-center justify-between gap-2"><div><strong className="block">{workspaceRepositoryLabel(entry.repository)}</strong><span className="block text-xs text-muted-ink">Workspace entry: {entry.name}</span><span className="text-xs text-muted-ink"><code className="text-ink">/sandbox/workspace/{entry.name}</code> · {entry.access}</span></div><span className="rounded-full border px-2 py-0.5 text-xs">Git · {entry.access}</span></div><p className="mt-2 text-xs text-muted-ink">{workspaceHistoryLabel(entry.history)}</p>{entry.paths?.length ? <p className="mt-2 text-xs text-muted-ink">Paths: {entry.paths.join(", ")}</p> : null}<details className="mt-3 text-xs text-muted-ink"><summary className="cursor-pointer font-semibold text-ink">Repository details</summary><dl className="mt-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-1"><dt>Repository URL</dt><dd><code className="break-all">{entry.repository}</code></dd><dt>Owner ID</dt><dd><code className="break-all">{entry.repositoryOwnerId}</code></dd><dt>Repository ID</dt><dd><code className="break-all">{entry.repositoryId}</code></dd><dt>Exact commit</dt><dd><code className="break-all">{entry.commit}</code></dd><dt>Content digest</dt><dd><code className="break-all">{entry.contentDigest}</code></dd></dl></details>{entry.submodules?.length ? <ul className="mt-3 space-y-1 text-xs">{entry.submodules.map((submodule) => <li key={submodule.path}><code>{submodule.path}</code> · {submodule.status}{submodule.commit ? ` · ${submodule.commit}` : ""}{submodule.reason ? <details className="mt-1 text-muted-ink"><summary className="cursor-pointer">Details</summary><code>{submodule.reason}</code></details> : null}</li>)}</ul> : null}</div> : <div className="rounded-control border p-4" key={entry.name}><div className="flex flex-wrap items-center justify-between gap-2"><strong>{entry.name}</strong><span className="rounded-full border px-2 py-0.5 text-xs">Scratch</span></div><p className="mt-2 text-xs text-muted-ink">Writable · capped at {entry.size}</p></div>)}</div></section>;
}

function runUpdatedAt(value: BrowserRunView): number {
  const parsed = new Date(value.updatedAt).valueOf();
  return Number.isNaN(parsed) ? Number.NEGATIVE_INFINITY : parsed;
}

function runtimeLabel(value: string | null | undefined): string {
  return value || "unassigned";
}

function relativeTime(value: string): string {
  const milliseconds = new Date(value).valueOf();
  if (!Number.isFinite(milliseconds)) return value;
  const seconds = Math.max(0, Math.round((Date.now() - milliseconds) / 1000));
  if (seconds < 60) return `${formatDuration(`${seconds}s`)} ago`;
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} h ago`;
  const days = Math.round(hours / 24);
  return days === 1 ? "Yesterday" : `${days} days ago`;
}

function durationLabel(createdAt: string, updatedAt: string): string {
  const start = new Date(createdAt).valueOf();
  const end = new Date(updatedAt).valueOf();
  if (!Number.isFinite(start) || !Number.isFinite(end) || end < start) return "Not reported";
  const seconds = Math.round((end - start) / 1000);
  return formatDuration(`${seconds}s`);
}

function durationBetween(start: string | undefined, end: string | undefined): string {
  return start && end ? durationLabel(start, end) : "—";
}

function stageDuration(stageId: string, createdAt: string, events: BrowserRunTimelineResponse["events"]): string {
  const at = (kind: BrowserRunTimelineResponse["events"][number]["kind"]) => events.find((event) => event.kind === kind)?.at;
  if (stageId === "admission") return durationBetween(createdAt, at("admitted"));
  if (stageId === "provision_runtime") return durationBetween(at("admitted"), at("runtimeBound"));
  if (stageId === "agent_execution") return durationBetween(at("executionStarted"), at("executionEnded"));
  if (stageId === "finalize") return durationBetween(at("finalizationRequested"), at("finalized"));
  return "—";
}

function isTerminalPhase(phase: string): boolean {
  return phase === "failed" || phase === "succeeded" || phase === "cancelled";
}

function RunDuration({ createdAt, phase, updatedAt }: Readonly<Pick<BrowserRunView, "createdAt" | "phase" | "updatedAt">>) {
  const terminal = isTerminalPhase(phase);
  const [currentTime, setCurrentTime] = useState(updatedAt);
  useEffect(() => {
    if (terminal) return;
    const tick = () => setCurrentTime(new Date().toISOString());
    tick();
    const timer = setInterval(tick, 1_000);
    return () => clearInterval(timer);
  }, [terminal]);
  return durationLabel(createdAt, terminal ? updatedAt : currentTime);
}

export function inferenceFailureGuidance(errorCategory: string | null | undefined): string | null {
  if (errorCategory === "inference-key-rejected") {
    return "The model service rejected your saved API key. Replace it in Connections, then retry the run.";
  }
  if (errorCategory === "inference-budget-exhausted") {
    return "The saved API key has no remaining budget. Replace it in Connections or ask an administrator to increase its budget.";
  }
  if (errorCategory === "inference-unreachable") {
    return "The coding agent could not reach the model service. Try again, or ask an administrator to check the model service connection.";
  }
  return null;
}

export function cancellationSummary(run: Pick<BrowserRunView, "cancellation">, admin: boolean): string | null {
  const cancellation = run.cancellation;
  if (!cancellation) return null;
  if (cancellation.requestedBy === "owner") {
    return admin ? "The person who started this run asked to cancel it." : "You asked to cancel this run.";
  }
  return admin && cancellation.requestedByDisplayEmail
    ? `${cancellation.requestedByDisplayEmail} asked to cancel this run.`
    : "An administrator asked to cancel this run.";
}

export function runtimeMinutesSummary(run: Pick<BrowserRunView,
  "taskRuntimeMinutesLimit" | "envelopeRuntimeMinutesLimit" | "envelopeRuntimeMinutesUsed"
>): string | null {
  const parts: string[] = [];
  if (run.taskRuntimeMinutesLimit) {
    const limit = formatRuntimeMinutes(run.taskRuntimeMinutesLimit);
    parts.push(`This run: up to ${limit} ${Number(limit) === 1 ? "minute" : "minutes"}`);
  }
  if (run.envelopeRuntimeMinutesLimit) {
    const limit = formatRuntimeMinutes(run.envelopeRuntimeMinutesLimit);
    const unit = Number(limit) === 1 ? "minute" : "minutes";
    parts.push(`Envelope: ${limit} ${unit} per month, ${formatRuntimeMinutes(run.envelopeRuntimeMinutesUsed ?? "0")} used`);
  }
  return parts.length ? parts.join(" · ") : null;
}

function formatRuntimeMinutes(value: string): string {
  const minutes = Number(value);
  if (!Number.isFinite(minutes)) return value;
  return (Math.round(minutes * 10) / 10).toString();
}

export function visibleRunFailureReason(run: Pick<BrowserRunView, "failureReason" | "phase">): string | null {
  return run.phase === "failed" ? run.failureReason ?? null : null;
}

type RunEventSnapshot = {
  eventId: number;
  run: BrowserRunView;
  timeline: BrowserRunTimelineResponse;
};

export function parseRunEventSnapshot(body: string): RunEventSnapshot | null {
  const data = body
    .split("\n")
    .find((line) => line.startsWith("data: "))
    ?.slice("data: ".length);
  if (!data) return null;
  return parseRunEventData(data);
}

export function parseRunEventData(data: string): RunEventSnapshot | null {
  try {
    const value = JSON.parse(data) as Partial<RunEventSnapshot>;
    return typeof value.eventId === "number" && value.run && value.timeline
      ? value as RunEventSnapshot
      : null;
  } catch {
    return null;
  }
}

function stageSummary(stage: BrowserRunView["stages"][number]): string {
  if (stage.id === "admission") return "The run was accepted under the selected Envelope.";
  if (stage.id === "provision_runtime") return stage.state === "succeeded"
    ? "The run environment is ready."
    : "HyperShell is preparing the run environment.";
  if (stage.id === "finalize") return stage.state === "succeeded"
    ? "The Task and its evidence were finalized."
    : "Steward will finalize the Task after execution ends.";
  return "No execution steps were reported.";
}

type RerunAttempt = {
  data?: { retryAfterMs?: number; taskUid?: string };
  error?: unknown;
  response?: { ok: boolean; status: number };
};

type RerunFailureState = ConnectionMutationState | "inference-key-missing";
type RerunOutcome = { taskUid: string } | { failure: RerunFailureState };

function errorCode(error: unknown): string | null {
  return typeof error === "object" && error !== null && "error" in error
    && typeof (error as { error?: unknown }).error === "string"
    ? (error as { error: string }).error
    : null;
}

export function rerunFailureMessage(state: RerunFailureState): string {
  if (state === "inference-key-missing") {
    return "Add a model API key in Connections, then retry the run.";
  }
  return {
    "orchestration-not-active": "Re-run is disabled until task runs are enabled for this installation.",
    "oauth-pending": "Finish the pending GitHub authorization, then retry the run.",
    conflict: "This run changed before it could be started again. Reload and try again.",
    rejected: "This run cannot be started again with its current settings.",
    forbidden: "You don't have permission to start this run again.",
    unavailable: "HyperShell couldn't start the run again. Try again in a moment.",
    error: "The run could not be started again. Try again.",
  }[state];
}

export function cancelFailureMessage(state: MutationFailureState): string {
  return {
    conflict: "This run changed before it could be cancelled. Reload and try again.",
    rejected: "This run can no longer be cancelled.",
    forbidden: "You don't have permission to cancel this run.",
    unavailable: "HyperShell couldn't cancel the run. Try again in a moment.",
    error: "The run could not be cancelled. Try again.",
  }[state];
}

function wait(milliseconds: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, milliseconds));
}

export async function pollRerun(
  attempt: () => Promise<RerunAttempt>,
  pause: (milliseconds: number) => Promise<void> = wait,
  maxAttempts = 60,
): Promise<RerunOutcome> {
  for (let index = 0; index < maxAttempts; index += 1) {
    const result = await attempt();
    if (result.response?.ok && result.data?.taskUid) return { taskUid: result.data.taskUid };
    if (result.response?.status !== 202) {
      if (result.response?.status === 422 && errorCode(result.error) === "inference_key_missing") {
        return { failure: "inference-key-missing" };
      }
      return { failure: classifyConnectionMutationFailure(result.response?.status, result.error) };
    }
    if (index + 1 < maxAttempts) {
      const retryAfterMs = Math.min(Math.max(result.data?.retryAfterMs ?? 1_000, 250), 5_000);
      await pause(retryAfterMs);
    }
  }
  return { failure: "unavailable" };
}

function RunStepRow({ admin, onStreamChange, selectedStream, showLiveStreams, step, taskUid }: Readonly<{
  admin: boolean;
  onStreamChange: (stream: ExecutionLogStream) => void;
  selectedStream: ExecutionLogStream | null;
  showLiveStreams: boolean;
  step: BrowserRunView["stages"][number]["steps"][number];
  taskUid: string;
}>) {
  const streams = step.logStreams.filter((value): value is ExecutionLogStream => value === "stdout" || value === "stderr");
  const [open, setOpen] = useState(Boolean(selectedStream));
  const [localStream, setLocalStream] = useState<ExecutionLogStream>(streams[0] ?? "stdout");
  const [streamChosen, setStreamChosen] = useState(false);
  const stream = selectedStream && streams.includes(selectedStream) ? selectedStream : localStream;
  const showAllStreams = showLiveStreams && streams.length > 1 && !selectedStream && !streamChosen;
  return (
    <li>
      <details className="group" onToggle={(event) => setOpen(event.currentTarget.open)} open={open || Boolean(selectedStream)}>
        <summary className="flex cursor-pointer list-none items-center gap-3 px-4 py-3.5">
          <span aria-hidden="true" className={`grid size-5 place-items-center rounded-full text-xs ${step.state === "succeeded" ? "bg-ok-soft text-ok" : step.state === "failed" ? "bg-err-soft text-err" : "bg-info-soft text-info"}`}>{step.state === "succeeded" ? "✓" : step.state === "failed" ? "×" : "•"}</span>
          <span className="min-w-0 flex-1 text-sm font-medium">{step.displayName}</span>
          <span aria-hidden="true" className="transition-transform group-open:rotate-90">›</span>
        </summary>
        {open && streams.length ? (
          <div className="space-y-3 border-t border-line-soft bg-subtle px-4 py-4">
            <div className="flex flex-wrap gap-2" role="tablist" aria-label={`${step.displayName} logs`}>
              {streams.map((availableStream) => <button aria-selected={!showAllStreams && stream === availableStream} className={`rounded-control border px-3 py-2 font-mono text-xs font-semibold ${!showAllStreams && stream === availableStream ? "border-brand bg-brand-soft" : "bg-panel"}`} key={availableStream} onClick={() => { setStreamChosen(true); setLocalStream(availableStream); onStreamChange(availableStream); }} role="tab" type="button">{availableStream}</button>)}
              <a className="ms-auto rounded-control border bg-panel px-3 py-2 font-mono text-xs font-semibold" href={`${admin ? "/admin/runs" : "/runs"}/${encodeURIComponent(taskUid)}/logs/${stream}`}>Open full page</a>
            </div>
            {showAllStreams ? <div className="space-y-4">{streams.map((liveStream) => <section aria-label={`${liveStream} live log`} className="space-y-2" key={liveStream}><h4 className="font-mono text-xs font-semibold">{liveStream}</h4><ExecutionLogPanel admin={admin} stream={liveStream} taskUid={taskUid} /></section>)}</div> : <ExecutionLogPanel admin={admin} stream={stream} taskUid={taskUid} />}
          </div>
        ) : null}
      </details>
    </li>
  );
}

function RunOutputs({ taskUid }: Readonly<{ taskUid: string }>) {
  const load = useCallback(() => myRunOutputs({ cache: "no-store", credentials: "same-origin", path: { task_uid: taskUid } }), [taskUid]);
  const state = useApiResource<BrowserRunOutputsResponse>(load);
  return <ResourceBoundary state={state}>{({ files }) => files.length ? <div className="mt-5 rounded-card border p-4"><h3 className="text-sm font-semibold">Outputs</h3><ul className="mt-3 space-y-2">{files.map((file) => <li className="flex items-center justify-between gap-4 text-sm" key={file.path}><a className="font-mono font-semibold text-brand" href={file.downloadUrl}>{file.path}</a><span className="text-muted-ink">{file.sizeBytes} bytes</span></li>)}</ul></div> : <p className="mt-5 text-sm text-muted-ink">This run produced no output files.</p>}</ResourceBoundary>;
}

export function packagePrompt(files: Record<string, string>): { label: string; text: string } | null {
  const definitionSource = files["task-definition.json"];
  if (!definitionSource) return null;
  try {
    const definition = JSON.parse(definitionSource) as Record<string, unknown>;
    if (typeof definition.promptText === "string") return { label: "Inline prompt", text: definition.promptText };
    if (typeof definition.prompt === "string" && typeof files[definition.prompt] === "string") return { label: definition.prompt, text: files[definition.prompt] };
  } catch {
    return null;
  }
  return null;
}

export function TaskGithubAutomationPanel({ taskUid }: Readonly<{ taskUid: string }>) {
  const session = useSession();
  const [selectedRepository, setSelectedRepository] = useState("");
  const [workflow, setWorkflow] = useState<WorkflowDetectionResponse | null>(null);
  const [workflowRepository, setWorkflowRepository] = useState("");
  const [publication, setPublication] = useState<PublishTaskResponse | null>(null);
  const [runStatus, setRunStatus] = useState<GithubRunStatusResponse | null>(null);
  const [githubRun, setGithubRun] = useState<{ runId: number; url: string } | null>(null);
  const [state, setState] = useState<"idle" | "checking" | "publishing" | "dispatching" | "error">("idle");
  const [failure, setFailure] = useState<string | null>(null);
  const repositories = useGithubRepositories();
  const repositoryList = useMemo(
    () => repositories.state.status === "ready" ? repositories.state.value.repositories : [],
    [repositories.state],
  );
  const defaultRepository = repositoryList.find((repository) => repository.ready) ?? repositoryList[0];
  const effectiveRepository = selectedRepository || (defaultRepository
    ? `${defaultRepository.owner}/${defaultRepository.name}`
    : "");
  const selected = repositoryList.find(
    (repository) => `${repository.owner}/${repository.name}` === effectiveRepository,
  );
  const selectedWorkflow = workflowRepository === effectiveRepository ? workflow : null;
  const csrf = session.status === "authenticated" ? session.value.csrf : null;

  const checkWorkflow = useCallback(async (repository: GithubRepositoryView) => {
    if (!csrf) return null;
    const result = await detectWorkflow({
      body: { owner: repository.owner, repository: repository.name },
      cache: "no-store",
      credentials: "same-origin",
      headers: { "X-Steward-CSRF": csrf },
      path: { task_uid: taskUid },
    });
    return result.data && result.response?.ok ? result.data : null;
  }, [csrf, taskUid]);

  useEffect(() => {
    if (!selected) return;
    let active = true;
    void checkWorkflow(selected).then((detected) => {
      if (!active) return;
      setWorkflow(detected);
      setWorkflowRepository(effectiveRepository);
      setState(detected ? "idle" : "error");
      if (!detected) setFailure("HyperShell couldn't check this repository for the generated workflow.");
    });
    return () => { active = false; };
  }, [checkWorkflow, effectiveRepository, selected]);

  useEffect(() => {
    if (!publication || !selected || selectedWorkflow?.compatible) return;
    const timer = window.setInterval(() => {
      void checkWorkflow(selected).then((detected) => {
        if (detected) {
          setWorkflow(detected);
          setWorkflowRepository(effectiveRepository);
        }
      });
    }, 5_000);
    return () => window.clearInterval(timer);
  }, [checkWorkflow, effectiveRepository, publication, selected, selectedWorkflow?.compatible]);

  useEffect(() => {
    if (!githubRun || !selected || runStatus?.phase === "completed") return;
    let active = true;
    async function refresh() {
      const result = await githubRunStatus({
        cache: "no-store",
        credentials: "same-origin",
        path: {
          task_uid: taskUid,
          run_id: githubRun!.runId,
        },
        query: { owner: selected!.owner, repository: selected!.name },
      });
      if (active && result.data && result.response?.ok) setRunStatus(result.data);
    }
    void refresh();
    const timer = window.setInterval(() => void refresh(), 5_000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [githubRun, taskUid, runStatus?.phase, selected]);

  async function publish() {
    if (session.status !== "authenticated" || !selected?.ready) return;
    setState("publishing");
    setFailure(null);
    const result = await publishTask({
      body: {
        owner: selected.owner,
        repository: selected.name,
        idempotencyKey: crypto.randomUUID(),
      },
      cache: "no-store",
      credentials: "same-origin",
      headers: { "X-Steward-CSRF": session.value.csrf },
      path: { task_uid: taskUid },
    });
    if (!result.data || !result.response?.ok) {
      setFailure("HyperShell couldn't open the pull request. Try again.");
      setState("error");
      return;
    }
    setPublication(result.data);
    setState("idle");
  }

  async function dispatch() {
    if (session.status !== "authenticated" || !selected || !selectedWorkflow?.compatible) return;
    setState("dispatching");
    setFailure(null);
    const result = await dispatchTask({
      body: {
        owner: selected.owner,
        repository: selected.name,
        inputs: {},
        idempotencyKey: crypto.randomUUID(),
      },
      cache: "no-store",
      credentials: "same-origin",
      headers: { "X-Steward-CSRF": session.value.csrf },
      path: { task_uid: taskUid },
    });
    if (!result.data || !result.response?.ok) {
      setFailure("HyperShell couldn't start the published workflow. Try again.");
      setState("error");
      return;
    }
    setGithubRun(result.data);
    setRunStatus(null);
    setState("idle");
  }

  return (
    <section className="mt-5 rounded-card border p-4" aria-labelledby="publish-task-title">
      <h3 className="text-sm font-semibold" id="publish-task-title">Publish this task to GitHub</h3>
      <p className="mt-2 text-sm text-muted-ink">HyperShell publishes the tested package and workflow on a new branch, then opens a pull request. It never writes to the default branch.</p>
      <RepositoryResource onRetry={repositories.refresh} state={repositories.state}>{({ repositories: available }) => available.length ? <>
        <label className="mt-4 grid gap-2 text-sm font-semibold">Repository<select className="min-h-11 w-full rounded-control border bg-panel px-3 font-mono font-normal" onChange={(event) => { setSelectedRepository(event.target.value); setPublication(null); setGithubRun(null); setRunStatus(null); setState("checking"); setFailure(null); }} value={effectiveRepository}>{available.map((repository) => <option key={repository.repositoryId} value={`${repository.owner}/${repository.name}`}>{repository.owner}/{repository.name}{repository.ready ? " · Ready" : " · Not ready"}</option>)}</select></label>
        <button className="mt-3 rounded-control border px-3 py-1.5 text-xs font-semibold" onClick={repositories.refresh} type="button">Refresh repositories</button>
        {selected && !selected.ready ? <p className="mt-3 text-sm text-warn" role="status">This repository is visible through GitHub but is not approved as a source. Ask an administrator to add it.</p> : null}
        {selected?.ready ? <p className="mt-3 text-sm text-muted-ink" role="status">{workflowRepository !== effectiveRepository || state === "checking" ? "Checking the default branch…" : selectedWorkflow?.compatible ? "The exact generated workflow is present on the default branch." : publication ? "Pull request opened. Merge it to enable Run on GitHub; Steward will detect the merge automatically." : "No matching generated workflow is present yet."}</p> : null}
        <div className="mt-4 flex flex-wrap gap-2">
          <button className="rounded-control border bg-panel px-4 py-2 text-sm font-semibold disabled:opacity-50" disabled={!selected?.ready || state === "publishing" || state === "checking"} onClick={() => void publish()} type="button">{state === "publishing" ? "Publishing…" : publication ? "Reopen publication" : "Publish as pull request"}</button>
          <button className="rounded-control bg-brand px-4 py-2 text-sm font-semibold text-on-brand disabled:opacity-50" disabled={!selectedWorkflow?.compatible || state === "dispatching"} onClick={() => void dispatch()} type="button">{state === "dispatching" ? "Starting…" : "Run on GitHub"}</button>
        </div>
      </> : <p className="mt-4 text-sm text-muted-ink">No GitHub repositories are visible to this connection.</p>}</RepositoryResource>
      {publication ? <div className="mt-4 rounded-control border bg-subtle p-3 text-sm"><p>Branch: <code>{publication.branch}</code></p><p className="mt-1">Package digest: <code className="break-all">{publication.packageDigest}</code></p><a className="mt-2 inline-block font-semibold text-brand" href={`${publication.pullRequestUrl}/files`} rel="noreferrer" target="_blank">Review the two-file pull request diff</a></div> : null}
      {githubRun ? <div className="mt-4 rounded-control border bg-subtle p-3 text-sm" aria-live="polite"><div className="flex flex-wrap items-center gap-3"><a className="font-semibold text-brand" href={githubRun.url} rel="noreferrer" target="_blank">GitHub run {githubRun.runId}</a><StatusBadge value={runStatus?.conclusion ?? runStatus?.phase ?? "queued"} /></div>{runStatus?.jobs.length ? <ul className="mt-3 space-y-2">{runStatus.jobs.map((job) => <li className="flex flex-wrap items-center justify-between gap-2" key={job.id}><a href={job.url} rel="noreferrer" target="_blank">{job.name}</a><span>{job.conclusion ?? job.status}</span></li>)}</ul> : null}{runStatus?.failureLog ? <pre className="mt-3 max-h-48 overflow-auto whitespace-pre-wrap rounded-control border bg-panel p-3 text-xs">{runStatus.failureLog}</pre> : null}{runStatus?.linkedTaskUid ? <Link className="mt-3 inline-block font-semibold text-brand" href={`/runs/${runStatus.linkedTaskUid}`}>Open HyperShell Task · {runStatus.linkedTaskPhase}</Link> : null}</div> : null}
      {failure ? <p className="mt-3 text-sm text-err" role="alert">{failure}</p> : null}
    </section>
  );
}

const SPEND_REPORT_REASONS: Readonly<Record<string, string>> = {
  notSupportedInManagedMode: "Spend reporting isn't available yet when runs use people's own model keys.",
  noSpendObservation: "The model gateway hasn't reported spend for this run.",
  usageNotReported: "The model gateway reported spend but not tokens used.",
};

/** Plain sentence for an admin spend reason code; unknown codes show no sentence. */
export function spendReportReasonText(reason: string | null | undefined): string | null {
  return reason && Object.hasOwn(SPEND_REPORT_REASONS, reason) ? SPEND_REPORT_REASONS[reason] : null;
}

function NotReported({ reason }: Readonly<{ reason?: string | null }>) {
  const text = spendReportReasonText(reason);
  if (!text) return <>Not reported</>;
  return <span title={text}>Not reported<span className="mt-0.5 block whitespace-normal font-sans text-xs font-normal text-muted-ink">{text}</span></span>;
}

export function RunCards({ admin = false, runs }: Readonly<{ admin?: boolean; runs: Array<BrowserRunView> }>) {
  if (runs.length === 0) return <p className="rounded-card border bg-panel p-6 text-sm text-muted-ink">No runs yet.</p>;
  const newestRuns = [...runs].sort((left, right) => runUpdatedAt(right) - runUpdatedAt(left));
  const columns = [
    { key: "workflow", label: "Workflow", className: "font-semibold", render: (run: BrowserRunView) => <span><span className="block truncate">{run.workflow}</span><span className="mt-0.5 block truncate font-mono text-xs font-normal text-muted-ink">{run.taskUid}</span></span> },
    ...(admin ? [{ key: "owner", label: "Owner", render: (run: BrowserRunView) => <span className="block truncate text-muted-ink">{"ownerDisplayEmail" in run ? String(run.ownerDisplayEmail ?? "Not reported") : "Not reported"}</span> }] : []),
    { key: "source", label: "Origin / package", render: (run: BrowserRunView) => <span><span className="block">{runOriginLabel(run.origin)}</span><span className={`mt-0.5 block max-w-64 truncate text-xs text-muted-ink${run.caller ? "" : " font-mono"}`}>{runCallerLabel(run) ?? (run.package ? `${run.package.source} @ ${run.package.revision}` : "No package details")}</span></span> },
    { key: "envelope", label: "Envelope", className: "font-mono text-xs text-muted-ink", render: (run: BrowserRunView) => run.userEnvelopeRevision ? `rev ${run.userEnvelopeRevision}` : "—" },
    { key: "status", label: "Status", render: (run: BrowserRunView) => <StatusBadge value={run.phase} /> },
    { key: "runtime", label: "Runtime", className: "font-mono text-xs text-muted-ink", render: (run: BrowserRunView) => <span className={run.runtimeUid ? "text-ink" : "text-faint-ink"}>{runtimeLabel(run.runtimeUid)}</span> },
    { key: "spend", label: "Spend", className: "text-right tabular-nums", render: (run: BrowserRunView) => run.observedSpend ? formatMoney(run.observedSpend.observedAmount, run.observedSpend.currency) : <NotReported reason={run.spendReportReason} /> },
    { key: "tokens", label: "Tokens used", className: "text-right tabular-nums", render: (run: BrowserRunView) => run.observedSpend?.totalTokens != null ? run.observedSpend.totalTokens.toLocaleString() : <NotReported reason={run.spendReportReason} /> },
    { key: "updated", label: "Updated", className: "text-right text-muted-ink", render: (run: BrowserRunView) => relativeTime(run.updatedAt) },
  ];
  return <DataTable
    ariaLabel={admin ? "All runs" : "Runs"}
    columns={columns}
    gridTemplateColumns={admin ? "minmax(180px,1.2fr) minmax(160px,1fr) minmax(220px,1.4fr) 90px 110px 110px 110px 120px 150px" : "minmax(190px,1.2fr) minmax(220px,1.4fr) 90px 110px 110px 110px 120px 150px"}
    minWidth={admin ? "1390px" : "1210px"}
    rowHref={(run) => `${admin ? "/admin/runs" : "/runs"}/${run.taskUid}`}
    rowKey={(run) => run.taskUid}
    rows={newestRuns}
  />;
}

export function RunsView({ admin = false }: Readonly<{ admin?: boolean }>) {
  const [phase, setPhase] = useState("all");
  const load = useCallback(() => admin
    ? loadAllRuns() as Promise<{ data?: AllRunsResponse; response?: Response }>
    : loadAllMyRuns() as Promise<{ data?: MyRunsResponse; response?: Response }>, [admin]);
  const state = useApiResource<AllRunsResponse | MyRunsResponse>(load);
  return (
    <section aria-labelledby="page-title" className="space-y-6">
      <PageHeader
        actions={!admin ? <Link className="rounded-control bg-brand px-4 py-2 text-sm font-semibold text-on-brand" href="/runs/new">Run now</Link> : null}
        description={admin ? "Every agent run across all users." : "Agent runs executed under your Envelopes."}
        title={admin ? "All runs" : "Runs"}
      />
      <ResourceBoundary state={state}>{(data) => (
        <div className="space-y-5">
          <FilterChips
            active={phase}
            items={[
              { count: data.runs.length, label: "All", value: "all" },
              ...(["running", "queued", "parked", "succeeded", "failed"] as const).map((value) => ({ count: data.facets.phase[value] ?? 0, label: value.charAt(0).toUpperCase() + value.slice(1), value })),
            ]}
            onChange={setPhase}
          />
          <RunCards admin={admin} runs={phase === "all" ? data.runs : data.runs.filter((run) => run.phase === phase)} />
        </div>
      )}</ResourceBoundary>
    </section>
  );
}

export function RunDetailView({ admin = false, taskUid }: Readonly<{ admin?: boolean; taskUid: string }>) {
  const router = useRouter();
  const search = useSearchParams();
  const session = useSession();
  const [cancelState, setCancelState] = useState<"idle" | "working" | "cancelled" | MutationFailureState>("idle");
  const [cancelOpen, setCancelOpen] = useState(false);
  const [rerunState, setRerunState] = useState<"idle" | "working" | RerunFailureState>("idle");
  const [liveRun, setLiveRun] = useState<BrowserRunResponse | null>(null);
  const [liveTimeline, setLiveTimeline] = useState<BrowserRunTimelineResponse | null>(null);
  const loadRun = useCallback(() => admin
    ? allRun({ cache: "no-store", credentials: "same-origin", path: { task_uid: taskUid } })
    : myRun({ cache: "no-store", credentials: "same-origin", path: { task_uid: taskUid } }), [admin, taskUid]);
  const loadTimeline = useCallback(() => admin
    ? allRunTimeline({ cache: "no-store", credentials: "same-origin", path: { task_uid: taskUid } })
    : myRunTimeline({ cache: "no-store", credentials: "same-origin", path: { task_uid: taskUid } }), [admin, taskUid]);
  const runState = useApiResource<BrowserRunResponse>(loadRun);
  const timelineState = useApiResource<BrowserRunTimelineResponse>(loadTimeline);
  useEffect(() => {
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let pollingDelay = 2_000;
    let eventSource: EventSource | undefined;

    function schedule(next: () => Promise<void>, delay: number) {
      if (active) timer = setTimeout(() => void next(), delay);
    }

    function apply(run: BrowserRunResponse, timeline: BrowserRunTimelineResponse) {
      if (!active) return true;
      setLiveRun(run);
      setLiveTimeline(timeline);
      return isTerminalPhase(run.run.phase) && run.run.finalized;
    }

    async function poll() {
      try {
        const [run, timeline] = await Promise.all([loadRun(), loadTimeline()]);
        if (run.data && timeline.data && run.response?.ok && timeline.response?.ok) {
          pollingDelay = 2_000;
          if (!apply(run.data, timeline.data)) schedule(poll, pollingDelay);
          return;
        }
      } catch {
        // The bounded polling fallback retries below.
      }
      pollingDelay = Math.min(pollingDelay * 2, 10_000);
      schedule(poll, pollingDelay);
    }

    function applyEvent(event: MessageEvent<string>) {
      const snapshot = parseRunEventData(event.data);
      if (!snapshot) return;
      if (apply({ apiVersion: "steward.browser-runs/v1", run: snapshot.run }, snapshot.timeline)) {
        eventSource?.close();
      }
    }

    if (admin) void poll();
    else {
      eventSource = new EventSource(`/app/api/v1/runs/${encodeURIComponent(taskUid)}/events`);
      for (const eventName of ["snapshot", "run", "job", "output", "log"]) {
        eventSource.addEventListener(eventName, applyEvent as EventListener);
      }
    }
    return () => {
      active = false;
      if (timer) clearTimeout(timer);
      eventSource?.close();
    };
  }, [admin, loadRun, loadTimeline, taskUid]);

  function selectLocation(stageId: string, stream: ExecutionLogStream | null = null) {
    const parameters = new URLSearchParams(search.toString());
    parameters.set("job", stageId);
    if (stream) parameters.set("stream", stream);
    else parameters.delete("stream");
    router.push(`${admin ? "/admin/runs" : "/runs"}/${encodeURIComponent(taskUid)}?${parameters.toString()}`, { scroll: false });
  }
  async function cancelRun() {
    if (session.status !== "authenticated") return;
    setCancelState("working");
    const options = { body: {} as never, cache: "no-store" as const, credentials: "same-origin" as const, headers: { "X-Steward-CSRF": session.value.csrf }, path: { task_uid: taskUid } };
    const result = admin ? await cancelAnyRun(options) : await cancelMyRun(options);
    if (result.response?.status === 409) {
      window.location.reload();
      return;
    }
    setCancelState(result.data && result.response?.ok ? "cancelled" : classifyMutationFailure(result.response?.status));
  }
  return (
    <section aria-labelledby="page-title" className="space-y-6">
      <ResourceBoundary state={runState}>{(initial) => {
        const { run } = liveRun ?? initial;
        const pinnedWorkflow = run.workflowName && run.workflowVersion
          ? `${run.workflowName}@${run.workflowVersion}`
          : run.workflow;
        const requestedStageId = search.get("job");
        const requestedStream = search.get("stream");
        const selectedStream = requestedStream === "stdout" || requestedStream === "stderr" ? requestedStream : null;
        const selectedStage = run.stages.find((stage) => stage.id === requestedStageId) ?? run.stages.find((stage) => stage.state === "running" || stage.state === "failed") ?? run.stages[0];
        const timelineEvents = liveTimeline?.events ?? (timelineState.status === "ready" ? timelineState.value.events : []);
        const admitted = timelineEvents.find((event) => event.kind === "admitted");
        const runtimeBound = timelineEvents.find((event) => event.kind === "runtimeBound");
        const inferenceGuidance = run.phase === "failed" ? inferenceFailureGuidance(run.errorCategory) : null;
        const failureReason = visibleRunFailureReason(run);
        const runtimeMinutes = runtimeMinutesSummary(run);
        const cancellation = cancellationSummary(run, admin);
        return (
          <article className="space-y-6">
            <header className="flex flex-wrap items-start justify-between gap-5">
              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-3"><h1 className="text-[28px] font-semibold tracking-tight" id="page-title">{pinnedWorkflow}</h1><StatusBadge value={run.phase} /></div>
                <p className="mt-1 break-all font-mono text-xs text-muted-ink">{run.taskUid}</p>
                <RunAttribution run={run} />
                {runtimeMinutes ? <div className="mt-1 text-sm text-muted-ink">{runtimeMinutes}</div> : null}
                {cancellation ? <div className="mt-1 text-sm text-muted-ink">{cancellation}</div> : null}
              </div>
              {!admin || !isTerminalPhase(run.phase) ? <div className="flex flex-wrap gap-2">{!admin ? <button className="min-h-10 rounded-control border bg-panel px-4 py-2 text-sm font-semibold disabled:opacity-50" disabled={rerunState === "working" || !run.rerunSupported} title={run.rerunSupported ? undefined : "This run cannot be re-run."} onClick={async () => {
                if (session.status !== "authenticated") return;
                setRerunState("working");
                const idempotencyKey = crypto.randomUUID();
                const outcome = await pollRerun(() => rerunMyRun({ body: { idempotencyKey }, cache: "no-store", credentials: "same-origin", headers: { "X-Steward-CSRF": session.value.csrf }, path: { task_uid: taskUid } }));
                if ("taskUid" in outcome) router.push(`/runs/${outcome.taskUid}`);
                else setRerunState(outcome.failure);
              }} type="button">{rerunState === "working" ? "Starting…" : "Re-run"}</button> : null}{!isTerminalPhase(run.phase) ? <details className="relative"><summary aria-label="More run actions" className="grid min-h-10 min-w-10 cursor-pointer list-none place-items-center rounded-control border bg-panel px-3 text-lg font-semibold">···</summary><div className="absolute left-0 z-10 mt-1 min-w-40 sm:left-auto sm:right-0 rounded-control border bg-panel p-1 shadow-lg"><button className="w-full rounded-control px-3 py-2 text-left text-sm font-semibold text-err hover:bg-err-soft" disabled={cancelState === "working" || cancelState === "cancelled"} onClick={() => setCancelOpen(true)} type="button">{cancelState === "working" ? "Cancelling…" : cancelState === "cancelled" ? "Cancellation requested" : "Cancel run"}</button></div></details> : null}</div> : null}
            </header>
            {rerunState !== "idle" && rerunState !== "working" ? <p className="text-sm text-err" role="alert">{rerunFailureMessage(rerunState)}{rerunState === "inference-key-missing" ? <> <Link className="font-semibold underline" href="/connections">Open Connections</Link></> : null}</p> : null}
            {!run.rerunSupported ? <DiagnosticDetails items={[{ label: "Reason", value: run.rerunUnavailableReason }]} /> : null}
            {cancelState !== "idle" && cancelState !== "working" && cancelState !== "cancelled" ? <p className="text-sm text-err" role="alert">{cancelFailureMessage(cancelState)}</p> : null}
            {inferenceGuidance ? <p className="rounded-control border border-err/30 bg-err-soft px-4 py-3 text-sm text-err" role="alert">{inferenceGuidance} <Link className="font-semibold underline" href="/connections">Open Connections</Link></p> : null}
            {failureReason ? <p className="rounded-control border border-err/30 bg-err-soft px-4 py-3 text-sm text-err" role="alert">{failureReason}</p> : null}
            <ConfirmationDialog cancelLabel="Keep running" confirmLabel="Cancel run" description="The agent will stop and its temporary credentials will be revoked. This cannot be undone." onConfirm={() => void cancelRun()} onOpenChange={setCancelOpen} open={cancelOpen} pending={cancelState === "working"} title="Cancel this run?" />
            {run.workspace ? <WorkspaceEvidencePanel workspace={run.workspace} /> : null}
            <div className="grid min-h-[540px] overflow-hidden rounded-panel border bg-panel lg:grid-cols-[260px_minmax(0,1fr)]">
              <nav aria-label="Run jobs" className="border-b border-line lg:border-b-0 lg:border-r">
                <div className="border-b border-line-soft px-5 py-4 text-sm font-semibold">Jobs</div>
                {run.stages.length ? <ol className="p-2">{run.stages.map((stage) => <li key={stage.id}><button aria-current={stage.id === selectedStage?.id ? "true" : undefined} className={`flex w-full items-center gap-3 rounded-control px-3 py-3 text-left text-sm ${stage.id === selectedStage?.id ? "bg-brand-soft" : "hover:bg-subtle"}`} onClick={() => selectLocation(stage.id)} type="button"><span aria-hidden="true" className={`size-2.5 shrink-0 rounded-full ${stage.state === "succeeded" ? "bg-ok" : stage.state === "failed" ? "bg-err" : stage.state === "running" ? "bg-info" : "bg-line"}`} /><span className="min-w-0 flex-1 font-medium">{stage.displayName}</span><span className="font-mono text-xs text-faint-ink">{stageDuration(stage.id, run.createdAt, timelineEvents)}</span></button></li>)}</ol> : <div className="p-5"><EmptyState title="No stages reported" /></div>}
                <div className="mx-5 border-t border-line-soft py-4 text-xs text-muted-ink"><p className="font-mono">{taskUid}</p><p className="mt-2">Created {dateTime(run.createdAt)}</p></div>
              </nav>
              <main className="min-w-0">
                <div className="grid border-b border-line-soft bg-subtle sm:grid-cols-2 xl:grid-cols-6">{([
                  ["Workflow version", pinnedWorkflow],
                  ["User envelope revision", admitted?.kind === "admitted" ? admitted.envelopeRevision ?? "—" : run.userEnvelopeRevision ?? "—"],
                  ["Runtime", runtimeBound?.kind === "runtimeBound" ? runtimeBound.runtimeUid : run.runtimeUid ?? "unassigned"],
                  ["Spend", run.observedSpend ? formatMoney(run.observedSpend.observedAmount, run.observedSpend.currency) : <NotReported key="spend" reason={run.spendReportReason} />],
                  ["Tokens used", run.observedSpend?.totalTokens != null ? run.observedSpend.totalTokens.toLocaleString() : <NotReported key="tokens" reason={run.spendReportReason} />],
                  ["Agent", run.codingAgentRuntime],
                ] satisfies Array<[string, ReactNode]>).map(([label, value]) => <div className="min-w-0 border-b border-line-soft px-4 py-3 last:border-b-0 sm:border-r xl:border-b-0" key={label}><p className="text-xs text-muted-ink">{label}</p><p className="mt-1 truncate font-mono text-sm font-medium">{value}</p></div>)}</div>
                <section aria-labelledby="selected-stage" className="p-5">
                  <div className="flex items-center justify-between gap-4"><h2 className="text-lg font-semibold" id="selected-stage">{selectedStage?.displayName ?? "Run stages"}</h2>{selectedStage ? <StatusBadge value={selectedStage.state} /> : null}</div>
                  <p className="mt-5 rounded-control border border-warn/30 bg-warn-soft px-4 py-3 text-sm text-warn"><strong className="block font-semibold text-warn" id="sensitivity-notice">Sensitivity notice</strong>Execution logs may reproduce arbitrary user, tool, or agent output.</p>
                  {selectedStage?.steps.length ? <ol className="mt-5 divide-y divide-line-soft rounded-card border">{selectedStage.steps.map((step) => <RunStepRow admin={admin} key={step.id} onStreamChange={(stream) => selectLocation(selectedStage.id, stream)} selectedStream={selectedStream} showLiveStreams={run.phase === "running"} step={step} taskUid={taskUid} />)}</ol> : selectedStage ? <p className="mt-5 rounded-card border p-4 text-sm text-muted-ink">{stageSummary(selectedStage)}</p> : null}
                  {!admin && run.phase === "succeeded" && run.finalized ? <RunOutputs taskUid={taskUid} /> : null}
                  {!admin && run.origin === "browser" && run.package?.source === "inline" && run.package.contentDigest ? <p className="mt-5 text-sm"><Link className="font-semibold text-brand" href={`/tasks/${encodeURIComponent(run.package.contentDigest)}`}>Open Task</Link> · package definition and run history</p> : null}
                </section>
              </main>
            </div>
          </article>
        );
      }}</ResourceBoundary>
    </section>
  );
}
