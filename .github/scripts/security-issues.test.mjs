import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, it } from "node:test";
import {
  cvssBaseScore,
  denyIgnores,
  issueBody,
  issueTitle,
  markerOf,
  mergeFindings,
  parseBunAudit,
  parseCargoDeny,
  plan,
  severityLabel,
} from "./security-issues.mjs";

const fixture = (name) => readFileSync(new URL(`./testdata/${name}`, import.meta.url), "utf8");
const IGNORES = new Set(["RUSTSEC-2026-0387", "RUSTSEC-2026-0543", "RUSTSEC-2026-0620"]);
const scan = () => {
  const root = parseCargoDeny(fixture("cargo-deny.jsonl"), "Cargo.lock", IGNORES);
  const e2e = parseCargoDeny(fixture("cargo-deny-e2e.jsonl"), "e2e/Cargo.lock", IGNORES);
  const npm = parseBunAudit(JSON.parse(fixture("bun-audit.json")), "bun.lock");
  return {
    findings: mergeFindings([...root.findings, ...e2e.findings, ...npm]),
    ignored: [...root.ignored, ...e2e.ignored],
  };
};
const findingById = (id) => scan().findings.find((finding) => finding.id === id);
const SHA = "a".repeat(40);
const issueFor = (finding, number, overrides = {}) => ({
  number, state: "open", title: issueTitle(finding), body: issueBody(finding, SHA),
  labels: ["security", `severity:${finding.severity}`], user: { login: "github-actions[bot]", type: "Bot" }, ...overrides,
});

describe("reading deny.toml", () => {
  it("reads the advisory IDs of the ignore list, as strings and as tables", () => {
    const config = [
      "[advisories]",
      "version = 2",
      "# RUSTSEC-2000-0001 is only mentioned in a comment.",
      "ignore = [",
      '  "RUSTSEC-2026-0387", # reason',
      '  { id = "RUSTSEC-2026-0543", reason = "unmaintained" },',
      "  'GHSA-aaaa-bbbb-cccc',",
      "]",
      "[bans]",
      'skip = ["RUSTSEC-2999-0001"]',
    ].join("\n");
    assert.deepEqual([...denyIgnores(config)].sort(), ["GHSA-aaaa-bbbb-cccc", "RUSTSEC-2026-0387", "RUSTSEC-2026-0543"]);
  });

  it("reads the repository's own deny.toml", () => {
    const ignores = denyIgnores(readFileSync(new URL("../../deny.toml", import.meta.url), "utf8"));
    assert.ok(ignores.size > 0);
    for (const id of ignores) assert.match(id, /^(RUSTSEC-\d{4}-\d{4}|GHSA-[a-z0-9-]+)$/u);
  });

  it("finds nothing ignored when there is no ignore list", () => {
    assert.equal(denyIgnores("[advisories]\nversion = 2\n").size, 0);
  });
});

describe("reading cargo deny", () => {
  it("makes one finding per failing advisory, with its lockfile, version and fixed version", () => {
    const { findings } = parseCargoDeny(fixture("cargo-deny-e2e.jsonl"), "e2e/Cargo.lock", IGNORES);
    assert.deepEqual(findings.map(({ id }) => id), ["RUSTSEC-2026-0285", "RUSTSEC-2026-0346", "RUSTSEC-2026-0414"]);
    const rustls = findings[0];
    assert.equal(rustls.packageName, "rustls");
    assert.deepEqual(rustls.installed, [{ lockfile: "e2e/Cargo.lock", versions: ["0.23.43"] }]);
    assert.equal(rustls.fixedVersion, "0.23.45");
    assert.deepEqual(rustls.aliases, ["CVE-2026-123613", "GHSA-2mjx-qc3c-rqvc"]);
    assert.equal(rustls.severity, "medium");
    assert.equal(rustls.summary, "TLS 1.3 handshake messages incorrectly accepted across encryption level boundaries");
    assert.equal(rustls.url, "https://rustsec.org/advisories/RUSTSEC-2026-0285");
    assert.equal(findings[2].severity, "high");
  });

  it("reports advisories ignored in deny.toml as ignored and makes no finding for them", () => {
    const { findings, ignored } = parseCargoDeny(fixture("cargo-deny.jsonl"), "Cargo.lock", IGNORES);
    assert.deepEqual(findings, []);
    assert.deepEqual(ignored.map(({ id, packageName }) => [id, packageName]),
      [["RUSTSEC-2026-0387", "crypto-bigint"], ["RUSTSEC-2026-0543", "chrono"], ["RUSTSEC-2026-0620", "curve25519-dalek"]]);
  });

  it("makes no finding for an advisory cargo deny reports only as a note", () => {
    // At --log-level info cargo deny also prints advisories it doesn't fail on; only errors and warnings count.
    const { findings, ignored } = parseCargoDeny(fixture("cargo-deny.jsonl"), "Cargo.lock", new Set());
    assert.deepEqual(findings, []);
    assert.deepEqual(ignored, []);
  });

  it("refuses output from a cargo deny run that didn't finish", () => {
    const partial = fixture("cargo-deny-e2e.jsonl").split("\n").filter((line) => !line.includes('"type":"summary"')).join("\n");
    assert.throws(() => parseCargoDeny(partial, "e2e/Cargo.lock", IGNORES), /no summary/u);
  });

  it("reads the fixed version from cargo deny's solution note", () => {
    const withNote = (note) => JSON.stringify({ type: "diagnostic", fields: {
      code: "vulnerability", severity: "error", notes: [note], graphs: [{ Krate: { name: "acme", version: "1.0.0" } }],
      advisory: { id: "RUSTSEC-2026-9999", package: "acme", title: "t", aliases: [], cvss: null },
    } });
    const fixed = (note) => parseCargoDeny(`${withNote(note)}\n{"type":"summary","fields":{}}`, "Cargo.lock", new Set()).findings[0].fixedVersion;
    assert.equal(fixed("Solution: Upgrade to >=1.2.3 (try `cargo update -p acme`)"), "1.2.3");
    assert.equal(fixed("Solution: Upgrade to >=1.2.3, <2.0.0 OR >=2.0.1 (try `cargo update -p acme`)"), ">=1.2.3, <2.0.0 OR >=2.0.1");
    assert.equal(fixed("Solution: No safe upgrade is available!"), "");
  });
});

describe("reading bun audit", () => {
  it("makes one finding per advisory and package, joining its vulnerable ranges", () => {
    const findings = parseBunAudit(JSON.parse(fixture("bun-audit.json")), "bun.lock");
    assert.deepEqual(findings.map(({ id, packageName }) => `${id} ${packageName}`), [
      "GHSA-6j4f-fj2g-mc7p brace-expansion", "GHSA-ghv9-86vm-4v8m cross-spawn", "GHSA-mfr8-8qww-v76h next",
      "GHSA-q2hr-2g5m-vwhr brace-expansion", "GHSA-qhr7-859c-m2p7 brace-expansion",
    ]);
    const brace = findings[0];
    assert.equal(brace.severity, "high");
    assert.equal(brace.fixedVersion, "1.1.19, 5.0.10");
    assert.deepEqual(brace.installed, [{ lockfile: "bun.lock", versions: ["<1.1.19", ">=4.0.0 <5.0.10"] }]);
    assert.equal(brace.url, "https://github.com/advisories/GHSA-6j4f-fj2g-mc7p");
  });

  it("uses the advisory's own severity when it has no CVSS score", () => {
    const findings = parseBunAudit(JSON.parse(fixture("bun-audit.json")), "bun.lock");
    const crossSpawn = findings.find(({ packageName }) => packageName === "cross-spawn");
    assert.equal(crossSpawn.severity, "critical");
    assert.equal(crossSpawn.fixedVersion, "7.1.0");
    const next = findings.find(({ packageName }) => packageName === "next");
    assert.equal(next.severity, "medium");
    assert.equal(next.fixedVersion, "a release after 16.4.4");
  });

  it("reads a clean audit", () => {
    assert.deepEqual(parseBunAudit({}, "bun.lock"), []);
  });

  it("refuses an answer that isn't advisories, so a registry error can't close every web issue", () => {
    for (const output of [null, [], "text", { error: "weird" }, { acme: [{ title: "no url or id" }] }, { acme: ["text"] }]) {
      assert.throws(() => parseBunAudit(output, "bun.lock"), /not bun audit advisories/u, JSON.stringify(output));
    }
  });

  it("says a fix exists after the last affected version when the range has an inclusive upper bound", () => {
    const findings = parseBunAudit({ acme: [
      { id: 1, url: "https://github.com/advisories/GHSA-aaaa-bbbb-cccc", title: "t", severity: "high", vulnerable_versions: ">=1.0.0 <=1.4.4" },
      { id: 2, url: "https://github.com/advisories/GHSA-aaaa-bbbb-cccc", title: "t", severity: "high", vulnerable_versions: "<0.9.2" },
      { id: 3, url: "https://github.com/advisories/GHSA-dddd-eeee-ffff", title: "t", severity: "high", vulnerable_versions: ">=0.0.0" },
    ] }, "bun.lock");
    assert.equal(findings[0].fixedVersion, "a release after 1.4.4, 0.9.2");
    assert.equal(findings[1].fixedVersion, "");
  });
});

describe("severity", () => {
  it("computes the CVSS 3.x base score of published vectors", () => {
    const published = [
      ["CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H", 9.8],
      ["CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H", 10.0],
      ["CVSS:3.1/AV:N/AC:H/PR:N/UI:N/S:C/C:H/I:H/A:H", 9.0],
      ["CVSS:3.1/AV:N/AC:L/PR:L/UI:N/S:U/C:H/I:H/A:H", 8.8],
      ["CVSS:3.1/AV:L/AC:L/PR:L/UI:N/S:U/C:H/I:H/A:H", 7.8],
      ["CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H", 7.5],
      ["CVSS:3.1/AV:N/AC:L/PR:L/UI:N/S:U/C:H/I:N/A:N", 6.5],
      ["CVSS:3.1/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N", 6.1],
      ["CVSS:3.1/AV:N/AC:H/PR:N/UI:N/S:U/C:H/I:N/A:N", 5.9],
      ["CVSS:3.1/AV:L/AC:L/PR:L/UI:N/S:U/C:N/I:N/A:H", 5.5],
      ["CVSS:3.1/AV:N/AC:L/PR:L/UI:N/S:U/C:L/I:L/A:N", 5.4],
      ["CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:L", 5.3],
      ["CVSS:3.1/AV:N/AC:L/PR:N/UI:R/S:U/C:N/I:L/A:N", 4.3],
      ["CVSS:3.1/AV:N/AC:H/PR:N/UI:N/S:U/C:L/I:N/A:N", 3.7],
      ["CVSS:3.0/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H", 9.8],
      ["CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:N", 0],
    ];
    for (const [vector, score] of published) assert.equal(cvssBaseScore(vector), score, vector);
  });

  it("matches every score bun audit published with a vector", () => {
    for (const advisories of Object.values(JSON.parse(fixture("bun-audit.json")))) {
      for (const { cvss } of advisories) {
        if (cvss?.vectorString) assert.equal(cvssBaseScore(cvss.vectorString), cvss.score, cvss.vectorString);
      }
    }
  });

  it("has no score for a missing, CVSS 4.0 or incomplete vector", () => {
    for (const vector of [null, undefined, "", "CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:H/VI:H/VA:H/SC:N/SI:N/SA:N",
      "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H", "CVSS:3.1/AV:X/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H", "AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"]) {
      assert.equal(cvssBaseScore(vector), null, String(vector));
    }
  });

  it("labels severity from the score, and unknown when there is none", () => {
    assert.deepEqual([9.8, 9.0, 8.9, 7.0, 6.9, 4.0, 3.9, 0.1, 0, null, undefined].map((score) => severityLabel(score)),
      ["critical", "critical", "high", "high", "medium", "medium", "low", "low", "unknown", "unknown", "unknown"]);
  });
});

describe("merging findings", () => {
  it("makes one finding for an advisory found in both lockfiles, listing each", () => {
    const [e2eRustls] = parseCargoDeny(fixture("cargo-deny-e2e.jsonl"), "e2e/Cargo.lock", IGNORES).findings;
    const rootRustls = { ...e2eRustls, installed: [{ lockfile: "Cargo.lock", versions: ["0.23.40"] }] };
    const merged = mergeFindings([e2eRustls, rootRustls]);
    assert.equal(merged.length, 1);
    assert.deepEqual(merged[0].installed, [
      { lockfile: "Cargo.lock", versions: ["0.23.40"] },
      { lockfile: "e2e/Cargo.lock", versions: ["0.23.43"] },
    ]);
  });

  it("sorts findings by advisory ID", () => {
    const ids = scan().findings.map(({ id }) => id);
    assert.deepEqual(ids, [...ids].sort());
  });
});

describe("issue text", () => {
  it("names the advisory and package in the title, and keeps the advisory ID in a hidden marker", () => {
    const finding = findingById("RUSTSEC-2026-0285");
    assert.equal(issueTitle(finding),
      "[security] RUSTSEC-2026-0285 rustls: TLS 1.3 handshake messages incorrectly accepted across encryption level boundaries");
    const body = issueBody(finding, SHA);
    assert.equal(markerOf(body), "RUSTSEC-2026-0285 rustls");
    for (const text of ["`rustls`", "Severity: medium", "Fixed in: 0.23.45", "`e2e/Cargo.lock`: 0.23.43",
      "CVE-2026-123613", "https://rustsec.org/advisories/RUSTSEC-2026-0285", SHA]) {
      assert.ok(body.includes(text), `body includes ${text}`);
    }
  });

  it("says so when no fixed version is published", () => {
    const finding = { ...findingById("RUSTSEC-2026-0285"), fixedVersion: "" };
    assert.ok(issueBody(finding, SHA).includes("Fixed in: no fixed version published yet"));
  });

  it("keeps the package in the marker, including scoped npm names", () => {
    const finding = { ...findingById("GHSA-mfr8-8qww-v76h"), packageName: "@acme/web-kit.js" };
    assert.equal(markerOf(issueBody(finding, SHA)), "GHSA-mfr8-8qww-v76h @acme/web-kit.js");
  });

  it("keeps a long title under GitHub's limit", () => {
    const finding = { ...findingById("RUSTSEC-2026-0285"), summary: "x".repeat(300) };
    assert.equal(issueTitle(finding).length, 200);
  });

  it("finds no marker in an issue the scan didn't open", () => {
    assert.equal(markerOf("Please upgrade rustls."), null);
    assert.equal(markerOf(null), null);
  });
});

describe("planning issue changes", () => {
  it("opens one issue per advisory when none exist, and none for ignored advisories", () => {
    const { findings } = scan();
    const changes = plan(findings, [], SHA);
    assert.equal(changes.create.length, findings.length);
    assert.ok(!changes.create.some(({ id }) => IGNORES.has(id)));
    assert.deepEqual(changes.create.find(({ id }) => id === "RUSTSEC-2026-0414").labels, ["security", "severity:high"]);
    assert.deepEqual(changes.update, []);
    assert.deepEqual(changes.close, []);
  });

  it("changes nothing on a second run over the issues the first run opened", () => {
    const { findings } = scan();
    const open = findings.map((finding, index) => issueFor(finding, index + 1));
    assert.deepEqual(plan(findings, open, SHA), { create: [], update: [], close: [] });
  });

  it("finds an existing issue by its marker even after someone renamed it, and updates what changed", () => {
    const rustls = findingById("RUSTSEC-2026-0285");
    const cmark = findingById("RUSTSEC-2026-0414");
    const open = [issueFor(rustls, 7, { title: "renamed by a person", labels: ["security", "severity:low", "triaged"] }),
      issueFor(cmark, 8)];
    const changes = plan([rustls, cmark], open, SHA);
    assert.deepEqual(changes.create, []);
    assert.equal(changes.update.length, 1);
    assert.equal(changes.update[0].number, 7);
    assert.equal(changes.update[0].title, issueTitle(rustls));
    assert.deepEqual(changes.update[0].labels, ["security", "severity:medium", "triaged"]);
  });

  it("closes the scan's issues whose advisory is gone, and never touches a person's security issue", () => {
    const rustls = findingById("RUSTSEC-2026-0285");
    const cmark = findingById("RUSTSEC-2026-0414");
    const person = { number: 9, state: "open", title: "Upgrade dependencies", body: "A person's issue", labels: ["security"] };
    const changes = plan([rustls], [issueFor(rustls, 7), issueFor(cmark, 8), person], SHA);
    assert.deepEqual(changes.close.map(({ number, id }) => [number, id]), [[8, "RUSTSEC-2026-0414"]]);
    assert.deepEqual(changes.create, []);
    assert.deepEqual(changes.update, []);
  });

  it("keeps one issue per package when one advisory covers two packages, over repeated runs", () => {
    const base = findingById("GHSA-mfr8-8qww-v76h");
    const pair = [base, { ...base, packageName: "next-kit" }];
    const first = plan(pair, [], SHA);
    assert.equal(first.create.length, 2);
    const open = first.create.map(({ title, body, labels }, index) => ({
      number: index + 1, state: "open", title, body, labels, user: { login: "github-actions[bot]", type: "Bot" },
    }));
    assert.deepEqual(plan(pair, open, SHA), { create: [], update: [], close: [] });
    assert.deepEqual(plan([base], open, SHA).close.map(({ number }) => number), [2]);
  });

  it("doesn't edit an issue whose labels only come back in another order", () => {
    const finding = findingById("RUSTSEC-2026-0414");
    const issue = issueFor(finding, 3, { labels: ["bug", { name: "severity:high" }, "security"] });
    assert.deepEqual(plan([finding], [issue], SHA), { create: [], update: [], close: [] });
  });

  it("never closes or edits an issue a person opened, even with a copied marker", () => {
    const finding = findingById("RUSTSEC-2026-0414");
    const copied = issueFor(finding, 4, { title: "copied", user: { login: "alice", type: "User" } });
    const changes = plan([], [copied], SHA);
    assert.deepEqual(changes, { create: [], update: [], close: [] });
    assert.equal(plan([finding], [copied], SHA).create.length, 1);
  });

  it("closes the issue of an advisory that deny.toml starts ignoring", () => {
    const issue = issueFor({ ...findingById("RUSTSEC-2026-0285"), id: "RUSTSEC-2026-0387", packageName: "crypto-bigint" }, 5);
    assert.deepEqual(plan(scan().findings, [issue], SHA).close.map(({ number }) => number), [5]);
  });

  it("closes every scan issue when the scan is clean", () => {
    const open = scan().findings.map((finding, index) => issueFor(finding, index + 1));
    assert.equal(plan([], open, SHA).close.length, open.length);
  });
});
