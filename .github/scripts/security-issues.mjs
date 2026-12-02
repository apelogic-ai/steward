// Keeps one GitHub issue per vulnerability advisory that the security scan finds, and closes the issues
// whose advisory is gone. Inputs: `cargo deny --format json check advisories` output for each Cargo
// lockfile, `bun audit --json` output for the web app's lockfile, and deny.toml, whose ignore list decides
// which advisories are reported as ignored and get no issue.
// Usage: node security-issues.mjs --deny-config deny.toml --cargo-deny <Cargo.lock>=<deny.jsonl>...
//          --bun-audit <bun.lock>=<audit.json>
// Environment: GITHUB_TOKEN (issues: write), GITHUB_REPOSITORY, GITHUB_SHA; DRY_RUN=true prints the plan only.
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

const SECURITY_LABEL = "security";
const SEVERITIES = ["critical", "high", "medium", "low", "unknown"];
// The marker names the advisory and the package: one advisory can affect several packages.
const MARKER = /<!-- security-advisory: ([A-Za-z0-9-]+ [@A-Za-z0-9._/-]+) -->/u;

const compare = (left, right) => (left < right ? -1 : left > right ? 1 : 0);
const unique = (values) => [...new Set(values)];

/** The advisory IDs in deny.toml's [advisories] ignore list, written as strings or as { id = ... } tables. */
export function denyIgnores(text) {
  const ids = new Set();
  const section = /^\[advisories\]\s*$([\s\S]*?)(?=^\[[^\]]*\]\s*$|(?![\s\S]))/mu.exec(text ?? "")?.[1] ?? "";
  const withoutComments = section.split("\n").map((line) => line.replace(/#.*$/u, "")).join("\n");
  const list = /^\s*ignore\s*=\s*\[([^\]]*)\]/mu.exec(withoutComments)?.[1] ?? "";
  for (const [item] of list.matchAll(/\{[^}]*\}|"[^"]*"|'[^']*'/gu)) {
    const id = item.startsWith("{") ? /\bid\s*=\s*["']([^"']+)["']/u.exec(item)?.[1] : item.slice(1, -1);
    if (id) ids.add(id);
  }
  return ids;
}

const CVSS3_WEIGHTS = {
  AV: { N: 0.85, A: 0.62, L: 0.55, P: 0.2 },
  AC: { L: 0.77, H: 0.44 },
  UI: { N: 0.85, R: 0.62 },
  C: { H: 0.56, L: 0.22, N: 0 },
  I: { H: 0.56, L: 0.22, N: 0 },
  A: { H: 0.56, L: 0.22, N: 0 },
};
const CVSS3_PRIVILEGES = { U: { N: 0.85, L: 0.62, H: 0.27 }, C: { N: 0.85, L: 0.68, H: 0.5 } };

/** CVSS v3.1 "Roundup": the smallest one-decimal number at or above the input. */
function roundUp(value) {
  const integer = Math.round(value * 100000);
  return integer % 10000 === 0 ? integer / 100000 : (Math.floor(integer / 10000) + 1) / 10;
}

/** The CVSS 3.x base score of a vector; null when there is no complete 3.x vector. */
export function cvssBaseScore(vector) {
  if (typeof vector !== "string") return null;
  const body = /^CVSS:3\.[01]\/(.+)$/u.exec(vector)?.[1];
  if (!body) return null;
  const metrics = Object.fromEntries(body.split("/").map((part) => part.split(":")));
  const scope = metrics.S;
  const privileges = CVSS3_PRIVILEGES[scope]?.[metrics.PR];
  const weights = Object.fromEntries(Object.entries(CVSS3_WEIGHTS).map(([name, values]) => [name, values[metrics[name]]]));
  if (privileges === undefined || Object.values(weights).some((weight) => weight === undefined)) return null;
  const baseImpact = 1 - (1 - weights.C) * (1 - weights.I) * (1 - weights.A);
  const impact = scope === "U" ? 6.42 * baseImpact : 7.52 * (baseImpact - 0.029) - 3.25 * (baseImpact - 0.02) ** 15;
  if (impact <= 0) return 0;
  const exploitability = 8.22 * weights.AV * weights.AC * privileges * weights.UI;
  return roundUp(Math.min((scope === "U" ? 1 : 1.08) * (impact + exploitability), 10));
}

/** A CVSS score's severity label; unknown when there is no positive score. */
export function severityLabel(score) {
  if (typeof score !== "number" || !Number.isFinite(score) || score <= 0) return "unknown";
  if (score >= 9) return "critical";
  if (score >= 7) return "high";
  if (score >= 4) return "medium";
  return "low";
}

/** The fixed version from cargo deny's "Solution: Upgrade to ..." note: the version itself for a plain >=. */
function fixedVersionFromNotes(notes) {
  const solution = (notes ?? []).find((note) => note.startsWith("Solution: Upgrade to "));
  if (!solution) return "";
  const requirement = solution.slice("Solution: Upgrade to ".length).replace(/\s*\(try `cargo update[^)]*\)\s*$/u, "").trim();
  return /^>=\s*([^\s,]+)$/u.exec(requirement)?.[1] ?? requirement;
}

/** One finding per advisory cargo deny fails on in one lockfile; advisories deny.toml ignores are listed apart. */
export function parseCargoDeny(text, lockfile, ignores) {
  const records = [];
  for (const line of (text ?? "").split("\n")) {
    if (!line.trim().startsWith("{")) continue;
    try {
      records.push(JSON.parse(line));
    } catch {
      // cargo deny writes its JSON records one per line; anything else is not one of them.
    }
  }
  if (!records.some((record) => record?.type === "summary")) {
    throw new Error(`cargo deny output for ${lockfile} has no summary; the scan didn't finish`);
  }
  const findings = [];
  const ignored = new Map();
  for (const record of records) {
    const fields = record?.type === "diagnostic" ? record.fields : null;
    const advisory = fields?.advisory;
    if (!advisory?.id || advisory.withdrawn) continue;
    if (ignores.has(advisory.id)) {
      ignored.set(advisory.id, { id: advisory.id, packageName: advisory.package ?? "", lockfile });
      continue;
    }
    if (fields.severity !== "error" && fields.severity !== "warning") continue;
    const versions = (fields.graphs ?? []).map((graph) => graph?.Krate)
      .filter((krate) => krate?.name === advisory.package).map((krate) => krate.version);
    findings.push({
      id: advisory.id,
      aliases: unique(advisory.aliases ?? []).sort(compare),
      ecosystem: "crates.io",
      packageName: advisory.package ?? "",
      installed: [{ lockfile, versions: unique(versions).sort(compare) }],
      severity: severityLabel(cvssBaseScore(advisory.cvss)),
      summary: advisory.title ?? "",
      fixedVersion: fixedVersionFromNotes(fields.notes),
      url: `https://rustsec.org/advisories/${advisory.id}`,
    });
  }
  return { findings: mergeFindings(findings), ignored: [...ignored.values()].sort((left, right) => compare(left.id, right.id)) };
}

const NPM_SEVERITIES = { critical: "critical", high: "high", moderate: "medium", low: "low" };

/** One finding per advisory and package in `bun audit --json` output (the npm advisory format). */
export function parseBunAudit(output, lockfile) {
  const isAdvisory = (advisory) => advisory && typeof advisory === "object"
    && (typeof advisory.url === "string" || typeof advisory.id === "number");
  if (!output || typeof output !== "object" || Array.isArray(output)
    || !Object.values(output).every((advisories) => Array.isArray(advisories) && advisories.every(isAdvisory))) {
    throw new Error(`bun audit output for ${lockfile} is not bun audit advisories`);
  }
  const groups = new Map();
  for (const [packageName, advisories] of Object.entries(output)) {
    for (const advisory of advisories ?? []) {
      const id = /GHSA-[a-z0-9]{4}-[a-z0-9]{4}-[a-z0-9]{4}$/iu.exec(advisory?.url ?? "")?.[0] ?? `npm-${advisory?.id}`;
      const key = `${id} ${packageName}`;
      const group = groups.get(key) ?? { id, packageName, advisories: [] };
      group.advisories.push(advisory);
      groups.set(key, group);
    }
  }
  const findings = [...groups.values()].map(({ id, packageName, advisories }) => {
    const [first] = advisories;
    const ranges = unique(advisories.map((advisory) => advisory.vulnerable_versions).filter(Boolean));
    // "<X" means X is fixed; "<=X" means a release after X is, without naming it.
    const fixed = unique(ranges.map((range) => {
      const [, inclusive, version] = /(?:^|\s)<(=?)\s*(\S+)\s*$/u.exec(range) ?? [];
      if (!version) return null;
      return inclusive ? `a release after ${version}` : version;
    }).filter(Boolean));
    // The score is computed from the CVSS 3.x vector, like the Rust advisories; without one, the advisory's own rating.
    const scored = severityLabel(Math.max(0, ...advisories.map((advisory) => cvssBaseScore(advisory.cvss?.vectorString) ?? 0)));
    return {
      id,
      aliases: [],
      ecosystem: "npm",
      packageName,
      installed: [{ lockfile, versions: ranges }],
      severity: scored !== "unknown" ? scored : NPM_SEVERITIES[first.severity] ?? "unknown",
      summary: first.title ?? "",
      fixedVersion: fixed.join(", "),
      url: first.url ?? "",
    };
  });
  return mergeFindings(findings);
}

/** One finding per advisory and package, listing every lockfile it was found in. */
export function mergeFindings(findings) {
  const merged = new Map();
  for (const finding of findings) {
    const key = `${finding.id} ${finding.packageName}`;
    const current = merged.get(key);
    if (!current) {
      merged.set(key, { ...finding, installed: finding.installed.map((entry) => ({ ...entry, versions: [...entry.versions] })) });
      continue;
    }
    for (const entry of finding.installed) {
      const existing = current.installed.find((candidate) => candidate.lockfile === entry.lockfile);
      if (existing) existing.versions = unique([...existing.versions, ...entry.versions]);
      else current.installed.push({ ...entry, versions: [...entry.versions] });
    }
    current.aliases = unique([...current.aliases, ...finding.aliases]).sort(compare);
  }
  return [...merged.values()]
    .map((finding) => ({ ...finding, installed: finding.installed.sort((left, right) => compare(left.lockfile, right.lockfile)) }))
    .sort((left, right) => compare(left.id, right.id) || compare(left.packageName, right.packageName));
}

export function issueTitle(finding) {
  const title = `[security] ${finding.id} ${finding.packageName}: ${finding.summary || "vulnerable dependency"}`;
  return title.length > 200 ? `${title.slice(0, 197)}...` : title;
}

export function issueBody(finding, sha) {
  const versionLabel = finding.ecosystem === "npm" ? "Affected versions in" : "Version in";
  return [
    `<!-- security-advisory: ${finding.id} ${finding.packageName} -->`,
    `The security scan found **${finding.id}** in \`${finding.packageName}\` (${finding.ecosystem}).`,
    "",
    `- Severity: ${finding.severity}`,
    `- Fixed in: ${finding.fixedVersion || "no fixed version published yet"}`,
    ...finding.installed.map(({ lockfile, versions }) => `- ${versionLabel} \`${lockfile}\`: ${versions.join(", ") || "not reported"}`),
    `- Also known as: ${finding.aliases.length ? finding.aliases.join(", ") : "none"}`,
    `- Advisory: ${finding.url}`,
    `- Found by the scan of ${sha}`,
    "",
    finding.summary,
    "",
    "This issue was opened by the repository's security scan, and is closed when a scan no longer finds the advisory.",
  ].join("\n");
}

export function markerOf(body) {
  return MARKER.exec(body ?? "")?.[1] ?? null;
}

const labelNames = (labels) => (labels ?? []).map((label) => (typeof label === "string" ? label : label.name));
const sameLabels = (left, right) => JSON.stringify([...left].sort(compare)) === JSON.stringify([...right].sort(compare));
// Only issues the scan itself opened (through the workflow's token, a bot account) are ever edited or closed.
const openedByScan = (issue) => issue?.user?.type === "Bot";
const findingKey = (finding) => `${finding.id} ${finding.packageName}`;

/** The issue changes that make the open security issues match the scan's findings. */
export function plan(findings, openIssues, sha) {
  const byAdvisory = new Map();
  for (const issue of openIssues) {
    const key = openedByScan(issue) ? markerOf(issue.body) : null;
    if (key && !byAdvisory.has(key)) byAdvisory.set(key, issue);
  }
  const changes = { create: [], update: [], close: [] };
  const found = new Set();
  for (const finding of findings) {
    found.add(findingKey(finding));
    const title = issueTitle(finding);
    const body = issueBody(finding, sha);
    const severityLabelName = `severity:${finding.severity}`;
    const issue = byAdvisory.get(findingKey(finding));
    if (!issue) {
      changes.create.push({ id: finding.id, title, body, labels: [SECURITY_LABEL, severityLabelName] });
      continue;
    }
    const current = labelNames(issue.labels);
    const others = current.filter((name) => name !== SECURITY_LABEL && !name.startsWith("severity:"));
    const labels = [SECURITY_LABEL, severityLabelName, ...others];
    // The scan commit changes every run; only the advisory facts decide whether to edit the issue.
    const facts = (text) => (text ?? "").split("\n").filter((line) => !line.startsWith("- Found by the scan of")).join("\n");
    if (issue.title !== title || facts(issue.body) !== facts(body)
      || !sameLabels(current, labels)) {
      changes.update.push({ number: issue.number, id: finding.id, title, body, labels });
    }
  }
  for (const [key, issue] of byAdvisory) {
    if (!found.has(key)) changes.close.push({ number: issue.number, id: key.split(" ")[0] });
  }
  return changes;
}

async function github(method, path, body) {
  const response = await fetch(`https://api.github.com/repos/${process.env.GITHUB_REPOSITORY}${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${process.env.GITHUB_TOKEN}`,
      Accept: "application/vnd.github+json",
      "X-GitHub-Api-Version": "2022-11-28",
      ...(body ? { "Content-Type": "application/json" } : {}),
    },
    ...(body ? { body: JSON.stringify(body) } : {}),
  });
  if (response.status === 404 && method === "GET") return null;
  if (!response.ok) throw new Error(`${method} ${path}: GitHub answered ${response.status}`);
  return response.status === 204 ? null : response.json();
}

async function openSecurityIssues() {
  const issues = [];
  for (let page = 1; ; page += 1) {
    const batch = await github("GET", `/issues?state=open&labels=${SECURITY_LABEL}&per_page=100&page=${page}`);
    if (!batch?.length) return issues;
    issues.push(...batch.filter((issue) => !issue.pull_request));
  }
}

async function ensureLabels() {
  const colors = { security: "b60205", critical: "b60205", high: "d93f0b", medium: "fbca04", low: "0e8a16", unknown: "cccccc" };
  for (const name of [SECURITY_LABEL, ...SEVERITIES.map((severity) => `severity:${severity}`)]) {
    if (await github("GET", `/labels/${encodeURIComponent(name)}`)) continue;
    await github("POST", "/labels", { name, color: colors[name.replace("severity:", "")] });
  }
}

/** Splits a "<lockfile>=<scanner output path>" argument. */
function input(argument) {
  const separator = argument.indexOf("=");
  if (separator <= 0) throw new Error(`expected <lockfile>=<scanner output>, got ${argument}`);
  return { lockfile: argument.slice(0, separator), path: argument.slice(separator + 1) };
}

async function main(argv) {
  const { values } = parseArgs({
    args: argv,
    options: {
      "deny-config": { type: "string" },
      "cargo-deny": { type: "string", multiple: true, default: [] },
      "bun-audit": { type: "string", multiple: true, default: [] },
    },
  });
  if (!values["deny-config"] || values["cargo-deny"].length + values["bun-audit"].length === 0) {
    throw new Error("usage: security-issues.mjs --deny-config deny.toml --cargo-deny <lockfile>=<path>... --bun-audit <lockfile>=<path>...");
  }
  const ignores = denyIgnores(readFileSync(values["deny-config"], "utf8"));
  const findings = [];
  const ignored = [];
  for (const { lockfile, path } of values["cargo-deny"].map(input)) {
    const result = parseCargoDeny(readFileSync(path, "utf8"), lockfile, ignores);
    findings.push(...result.findings);
    ignored.push(...result.ignored);
  }
  for (const { lockfile, path } of values["bun-audit"].map(input)) {
    findings.push(...parseBunAudit(JSON.parse(readFileSync(path, "utf8")), lockfile));
  }
  const current = mergeFindings(findings);
  const sha = process.env.GITHUB_SHA ?? "unknown";
  const dryRun = process.env.DRY_RUN === "true";
  const open = dryRun && !process.env.GITHUB_TOKEN ? [] : await openSecurityIssues();
  const changes = plan(current, open, sha);
  for (const { id, packageName, lockfile } of ignored) console.log(`ignored ${id}  ${packageName} in ${lockfile} (deny.toml)`);
  console.log(`Findings: ${current.length}; ignored: ${ignored.length}; open: ${changes.create.length}, update: ${changes.update.length}, close: ${changes.close.length}`);
  for (const { id, title } of changes.create) console.log(`open   ${id}  ${title}`);
  for (const { id, number } of changes.update) console.log(`update ${id}  #${number}`);
  for (const { id, number } of changes.close) console.log(`close  ${id}  #${number}`);
  if (dryRun) return;
  await ensureLabels();
  for (const { title, body, labels } of changes.create) await github("POST", "/issues", { title, body, labels });
  for (const { number, title, body, labels } of changes.update) await github("PATCH", `/issues/${number}`, { title, body, labels });
  // Close first: a run that fails between the two calls then leaves no repeated comment behind.
  for (const { number } of changes.close) {
    await github("PATCH", `/issues/${number}`, { state: "closed", state_reason: "completed" });
    await github("POST", `/issues/${number}/comments`, { body: `The security scan of ${sha} no longer finds this advisory.` });
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(`::error::${error.message}`);
    process.exit(1);
  });
}
