import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";

import type { BrowserRunView, WorkspaceEvidence } from "@/api-client";

import { cancelFailureMessage, cancellationSummary, inferenceFailureGuidance, packagePrompt, parseRunEventSnapshot, pollRerun, rerunFailureMessage, RunAttribution, RunCards, runCallerLabel, runOriginLabel, runtimeMinutesSummary, spendReportReasonText, visibleRunFailureReason, WorkspaceEvidencePanel } from "./run-views";

function run(overrides: Partial<BrowserRunView>): BrowserRunView {
  return {
    codingAgentRuntime: "codex@0.140.0",
    createdAt: "2026-08-25T20:00:00Z",
    executionLog: "off",
    finalizationRequested: false,
    finalized: true,
    origin: "unknown",
    phase: "succeeded",
    rerunSupported: false,
    runtimeOwnership: "provisioned",
    stages: [],
    taskUid: "task-default",
    updatedAt: "2026-08-25T20:00:00Z",
    workflow: "test-wf@3",
    ...overrides,
  };
}

test("run event snapshots retain their monotonic resume identifier", () => {
  const snapshot = parseRunEventSnapshot(`retry: 2000\nid: 42\nevent: snapshot\ndata: ${JSON.stringify({
    eventId: 42,
    run: run({ taskUid: "task-live", phase: "running" }),
    timeline: { apiVersion: "steward.browser-runs/v1", taskUid: "task-live", events: [] },
  })}\n\n`);
  expect(snapshot?.eventId).toBe(42);
  expect(snapshot?.run.phase).toBe("running");
});

describe("run table", () => {
  test("renders newest-first in an internally scrollable table with conventional outcome colors", () => {
    const html = renderToStaticMarkup(<RunCards runs={[
      run({ taskUid: "task-older", runtimeUid: "oldruntime-0000-0000-0000-000000000000", updatedAt: "2026-08-25T20:00:00Z", phase: "failed", origin: "api" }),
      run({
        taskUid: "task-newer",
        runtimeUid: "newruntime-0000-0000-0000-000000000000",
        updatedAt: "2026-08-25T21:00:00Z",
        phase: "succeeded",
        origin: "browser",
        package: { source: "inline", revision: `steward:sha256:${"a".repeat(64)}`, path: "task-definition.json", promptSource: "inline" },
        userEnvelopeRevision: 7,
      }),
    ]} />);

    expect(html.indexOf("newruntime")).toBeLessThan(html.indexOf("oldruntime"));
    expect(html).toContain('aria-label="Runs"');
    expect(html).toContain('class="overflow-x-auto rounded-panel border bg-panel"');
    expect(html).toContain('role="table"');
    expect(html).toContain('href="/runs/task-newer"');
    expect(html).toContain('data-tone="ok"');
    expect(html).toContain('data-tone="err"');
    expect(html).toContain("task-newer");
    expect(html).toContain("task-older");
    expect(html).toContain("newruntime-0000-0000-0000-000000000000");
    expect(html).toContain("oldruntime-0000-0000-0000-000000000000");
    expect(html).toContain("Origin / package");
    expect(html).toContain("HyperShell");
    expect(html).toContain("External caller");
    expect(html).toContain("steward:sha256:");
    expect(html).toContain("rev 7");
    expect(html).not.toContain("uppercase");
  });

  test("shows external caller context in plain language", () => {
    const external = run({
      origin: "api",
      caller: {
        service: "event-worker",
        label: "Jira trigger jira_read · PROJ-123",
        url: "https://jira.example.com/browse/PROJ-123",
      },
    });
    const html = renderToStaticMarkup(<RunCards runs={[external]} />);

    expect(runOriginLabel(external.origin)).toBe("External caller");
    expect(runCallerLabel(external)).toBe("Triggered by event-worker · Jira trigger jira_read · PROJ-123");
    expect(html).toContain("External caller");
    expect(html).toContain("Triggered by event-worker · Jira trigger jira_read · PROJ-123");
    expect(html).not.toContain(">api<");
  });

  test("shows reported token usage and labels missing usage", () => {
    const html = renderToStaticMarkup(<RunCards runs={[
      run({
        taskUid: "task-reported",
        observedSpend: {
          observedAmount: "0.02",
          currency: "USD",
          exhausted: false,
          totalTokens: 12_345,
        },
      }),
      run({ taskUid: "task-unreported" }),
    ]} />);

    expect(html).toContain("Tokens used");
    expect(html).toContain("12,345");
    expect(html).toContain("Not reported");
  });

  test("explains in plain language why admin spend or tokens are not reported", () => {
    expect(spendReportReasonText("notSupportedInManagedMode")).toBe("Spend reporting isn't available yet when runs use people's own model keys.");
    expect(spendReportReasonText("noSpendObservation")).toBe("The model gateway hasn't reported spend for this run.");
    expect(spendReportReasonText("usageNotReported")).toBe("The model gateway reported spend but not tokens used.");
    expect(spendReportReasonText(undefined)).toBeNull();
    expect(spendReportReasonText("somethingNew")).toBeNull();

    const html = renderToStaticMarkup(<RunCards admin runs={[
      run({ taskUid: "task-managed", spendReportReason: "notSupportedInManagedMode" }),
      run({
        taskUid: "task-no-tokens",
        observedSpend: { observedAmount: "0.02", currency: "USD", exhausted: false },
        spendReportReason: "usageNotReported",
      }),
    ]} />);
    expect(html).toContain("Spend reporting isn&#x27;t available yet when runs use people&#x27;s own model keys.");
    expect(html).toContain("The model gateway reported spend but not tokens used.");
    expect(html).not.toContain("notSupportedInManagedMode");
  });

  test("shows external caller context in run detail and preserves historical API runs", () => {
    const external = run({
      origin: "api",
      caller: {
        service: "event-worker",
        label: "Jira trigger jira_read · PROJ-123",
        url: "https://jira.example.com/browse/PROJ-123",
      },
    });
    const externalHtml = renderToStaticMarkup(<RunAttribution run={external} />);
    expect(externalHtml).toContain("Triggered by");
    expect(externalHtml).toContain("event-worker");
    expect(externalHtml).toContain("Jira trigger jira_read · PROJ-123");
    expect(externalHtml).toContain('href="https://jira.example.com/browse/PROJ-123"');
    expect(externalHtml).toContain("Origin: External caller");

    const historicalHtml = renderToStaticMarkup(<RunAttribution run={run({ origin: "api" })} />);
    expect(historicalHtml).toContain("Started");
    expect(historicalHtml).toContain("Origin: External caller");
    expect(historicalHtml).not.toContain("Triggered by");
  });

  test("renders only safe caller links and escapes caller labels", () => {
    for (const url of ["javascript:alert(1)", "http://jira.example.com/browse/PROJ-123"]) {
      const html = renderToStaticMarkup(<RunAttribution run={run({
        origin: "api",
        caller: { service: "event-worker", label: "<script>alert(1)</script>", url },
      })} />);
      expect(html).not.toContain("href=");
      expect(html).toContain("&lt;script&gt;alert(1)&lt;/script&gt;");
      expect(html).not.toContain("<script>");
    }

    const safe = renderToStaticMarkup(<RunAttribution run={run({
      origin: "api",
      caller: {
        service: "event-worker",
        label: "PROJ-123",
        url: "https://jira.example.com/browse/PROJ-123",
      },
    })} />);
    expect(safe).toContain('href="https://jira.example.com/browse/PROJ-123"');
    expect(safe).toContain('rel="noreferrer"');
  });

  test("maps every persisted origin to a readable label", () => {
    expect([
      runOriginLabel("api"),
      runOriginLabel("browser"),
      runOriginLabel("connections"),
      runOriginLabel("github-actions"),
      runOriginLabel("unknown"),
    ]).toEqual(["External caller", "HyperShell", "Connections", "GitHub Actions", "Earlier run"]);
  });
});

test("package viewer resolves inline and file prompts to the same text", () => {
  const text = "Write hello to out/hello.txt.";
  expect(packagePrompt({
    "task-definition.json": JSON.stringify({ promptText: text }),
  })).toEqual({ label: "Inline prompt", text });
  expect(packagePrompt({
    "task-definition.json": JSON.stringify({ prompt: "prompt.md" }),
    "prompt.md": text,
  })).toEqual({ label: "prompt.md", text });
});

test("run details show pinned Git and skipped submodule workspace evidence", () => {
  const workspace = {
    entries: [{
      type: "git",
      name: "source",
      access: "read-only",
      repository: "https://github.com/example-org/source.git",
      repositoryId: "1001",
      repositoryOwnerId: "1000",
      commit: `git:sha1:${"a".repeat(40)}`,
      history: { depth: 25 },
      submodules: [{ path: "vendor/optional", status: "skipped", reason: "repository_not_admitted" }],
      contentDigest: `steward:sha256:${"b".repeat(64)}`,
    }],
    workspaceDigest: `steward:sha256:${"c".repeat(64)}`,
  } as unknown as WorkspaceEvidence;
  const html = renderToStaticMarkup(<WorkspaceEvidencePanel workspace={workspace} />);

  expect(html).toContain("Workspace");
  expect(html).toContain('<strong class="block">example-org/source</strong><span class="block text-xs text-muted-ink">Workspace entry: source</span><span class="text-xs text-muted-ink"><code class="text-ink">/sandbox/workspace/source</code> · read-only</span>');
  expect(html).toContain("depth 25");
  expect(html).toContain("Repository details");
  expect(html).toContain("1000");
  expect(html).toContain("1001");
  expect(html).toContain(`git:sha1:${"a".repeat(40)}`);
  expect(html).toContain("vendor/optional");
  expect(html).toContain("repository_not_admitted");
  expect(html).toContain("<summary");
  expect(html).toContain("Details");
});

test("managed inference failures tell the user what to do next", () => {
  expect(inferenceFailureGuidance("inference-key-rejected"))
    .toContain("Replace it in Connections");
  expect(inferenceFailureGuidance("inference-budget-exhausted"))
    .toContain("Replace it in Connections");
  expect(inferenceFailureGuidance("inference-unreachable"))
    .toBe("The coding agent could not reach the model service. Try again, or ask an administrator to check the model service connection.");
  expect(inferenceFailureGuidance("agent")).toBeNull();
});

test("runtime minutes distinguish the run cap from the Envelope allowance", () => {
  expect(runtimeMinutesSummary({
    taskRuntimeMinutesLimit: "1",
    envelopeRuntimeMinutesLimit: "600",
    envelopeRuntimeMinutesUsed: "45.2853909333333333",
  })).toBe("This run: up to 1 minute · Envelope: 600 minutes per month, 45.3 used");
  expect(runtimeMinutesSummary({
    taskRuntimeMinutesLimit: undefined,
    envelopeRuntimeMinutesLimit: "600",
    envelopeRuntimeMinutesUsed: undefined,
  })).toBe("Envelope: 600 minutes per month, 0 used");
  expect(runtimeMinutesSummary({
    taskRuntimeMinutesLimit: undefined,
    envelopeRuntimeMinutesLimit: undefined,
    envelopeRuntimeMinutesUsed: undefined,
  })).toBeNull();
});

test("failed runs show their bounded server-provided reason", () => {
  expect(visibleRunFailureReason(run({
    phase: "failed",
    failureReason: "This run reached its limit of 30 minutes.",
  }))).toBe("This run reached its limit of 30 minutes.");
  expect(visibleRunFailureReason(run({
    phase: "succeeded",
    failureReason: "This run reached its limit of 30 minutes.",
  }))).toBeNull();
});

describe("GitHub reruns", () => {
  test("polls a pending rerun with one idempotent request until its task is correlated", async () => {
    const attempts = [
      { data: { retryAfterMs: 750 }, response: { ok: true, status: 202 } },
      { data: { taskUid: "task-rerun" }, response: { ok: true, status: 201 } },
    ];
    const waits: number[] = [];
    let calls = 0;

    const outcome = await pollRerun(
      async () => {
        const result = attempts[calls];
        calls += 1;
        if (!result) throw new Error("unexpected poll");
        return result;
      },
      async (milliseconds) => { waits.push(milliseconds); },
    );

    expect(outcome).toEqual({ taskUid: "task-rerun" });
    expect(calls).toBe(2);
    expect(waits).toEqual([750]);
  });

  test("stops polling on a terminal mutation failure", async () => {
    const outcome = await pollRerun(
      async () => ({ response: { ok: false, status: 409 } }),
      async () => { throw new Error("must not wait"); },
    );

    expect(outcome).toEqual({ failure: "conflict" });
  });

  test("preserves the staged-orchestration diagnostic", async () => {
    const outcome = await pollRerun(
      async () => ({
        error: { error: "connections.orchestration_not_active" },
        response: { ok: false, status: 503 },
      }),
      async () => { throw new Error("must not wait"); },
    );

    expect(outcome).toEqual({ failure: "orchestration-not-active" });
    expect(rerunFailureMessage("orchestration-not-active"))
      .toBe("Re-run is disabled until task runs are enabled for this installation.");
  });

  test("directs a rerun with no managed key to Connections", async () => {
    const outcome = await pollRerun(
      async () => ({
        error: { error: "inference_key_missing" },
        response: { ok: false, status: 422 },
      }),
      async () => { throw new Error("must not wait"); },
    );

    expect(outcome).toEqual({ failure: "inference-key-missing" });
    expect(rerunFailureMessage("inference-key-missing"))
      .toContain("Add a model API key in Connections");
  });

  test("bounds server-controlled retry delays and times out as unavailable", async () => {
    const waits: number[] = [];
    const outcome = await pollRerun(
      async () => ({ data: { retryAfterMs: 60_000 }, response: { ok: true, status: 202 } }),
      async (milliseconds) => { waits.push(milliseconds); },
      2,
    );

    expect(outcome).toEqual({ failure: "unavailable" });
    expect(waits).toEqual([5_000]);
  });

  test("uses plain action messages without exposing failure state codes", () => {
    expect(rerunFailureMessage("conflict")).toBe("This run changed before it could be started again. Reload and try again.");
    expect(rerunFailureMessage("oauth-pending")).toBe("Finish the pending GitHub authorization, then retry the run.");
    expect(cancelFailureMessage("unavailable")).toBe("HyperShell couldn't cancel the run. Try again in a moment.");
  });
});

test("cancellation summary names who asked to cancel without exposing emails to members", () => {
  expect(cancellationSummary(run({}), false)).toBeNull();
  expect(cancellationSummary(run({ cancellation: { requestedBy: "owner" } }), false)).toBe("You asked to cancel this run.");
  expect(cancellationSummary(run({ cancellation: { requestedBy: "administrator" } }), false)).toBe("An administrator asked to cancel this run.");
  expect(cancellationSummary(run({ cancellation: { requestedBy: "owner" } }), true)).toBe("The person who started this run asked to cancel it.");
  expect(cancellationSummary(run({ cancellation: { requestedBy: "administrator", requestedByDisplayEmail: "bob@example.org" } }), true)).toBe("bob@example.org asked to cancel this run.");
  expect(cancellationSummary(run({ cancellation: { requestedBy: "administrator" } }), true)).toBe("An administrator asked to cancel this run.");
});
