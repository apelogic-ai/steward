use std::{fs, path::PathBuf};

fn flow() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.hypershell/flows/cve-fix.yaml");
    fs::read_to_string(path).unwrap_or_default()
}

fn state<'a>(source: &'a str, name: &str) -> &'a str {
    let marker = format!("  {name}:\n");
    let Some(start) = source.find(&marker) else {
        return "";
    };
    let tail = &source[start..];
    let end = tail
        .match_indices("\n  ")
        .skip(1)
        .find_map(|(index, _)| {
            let line = tail[index + 1..].lines().next()?;
            (line.starts_with("  ") && !line.starts_with("    ") && line.ends_with(':'))
                .then_some(index + 1)
        })
        .unwrap_or(tail.len());
    &tail[..end]
}

fn tools(block: &str) -> Vec<&str> {
    let Some((_, after_tools)) = block.split_once("      tools:\n") else {
        return Vec::new();
    };
    after_tools
        .split("      prompt:\n")
        .next()
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix("        - "))
        .collect()
}

fn has_coverage_boundary(source: &str) -> bool {
    let triage = state(source, "triage");
    let coverage = state(source, "coverage");
    tools(triage) == ["github.list_issues"]
        && triage.contains("      found: coverage")
        && !triage.contains("      found: fix")
        && coverage.contains("      output: subject")
        && tools(coverage) == ["github.issue_read", "github.search_pull_requests"]
        && coverage.contains("      found: fix")
        && coverage.contains("      none: done")
        && !coverage.contains("    next: fix")
}

#[test]
fn coverage_state_has_the_tools_and_routes_needed_to_make_the_decision() {
    let source = flow();
    assert!(has_coverage_boundary(&source));

    let without_pull_request_search =
        source.replacen("        - github.search_pull_requests\n", "", 1);
    assert!(!has_coverage_boundary(&without_pull_request_search));
}

#[test]
fn an_open_pull_request_covering_every_affected_lockfile_ends_with_no_work() {
    let source = flow();
    let triage = state(&source, "triage");
    let coverage = state(&source, "coverage");

    assert!(triage.contains("found: coverage"));
    assert!(!triage.contains("found: fix"));
    assert!(coverage.contains("every affected lockfile"));
    assert!(coverage.contains("none: done"));
}

#[test]
fn partial_pull_request_coverage_sends_the_unchanged_subject_to_fix() {
    let source = flow();
    let coverage = state(&source, "coverage");

    assert!(coverage.contains("If any affected lockfile"));
    assert!(coverage.contains("repeat the current subject object unchanged"));
    assert!(coverage.contains("found: fix"));
}

#[test]
fn an_already_fixed_default_branch_ends_with_no_work() {
    let source = flow();
    let coverage = state(&source, "coverage");

    assert!(coverage.contains("default branch already"));
    assert!(coverage.contains("subject field is null when there is nothing to fix"));
    assert!(coverage.contains("none: done"));
}
