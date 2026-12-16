use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use steward_adapter_fake::IMPLEMENTED_PORTS as FAKE_PORTS;
use steward_adapter_github_source::IMPLEMENTED_PORTS as GITHUB_SOURCE_PORTS;
use steward_ports::{Maturity, PORTS};
use steward_types::agent_runtime_crd;
use xtask::{
    install_rendered_provider_profile_bundle, local_test_context_is_safe,
    migration_base_candidates, migration_history_violations, neutrality_violations,
    reconcile_rendered_provider_profile_bundle, render_provider_profile_bundle_directory,
    secret_violations, select_migration_base, upgrade_rendered_provider_profile_bundle,
    validate_m1_contract_directory, validate_provider_profile_bundle_directory,
    validate_register_content,
};

mod process;
mod storage;

use process::{checked_command, require_executed_tool_version, require_tool_version};

type TaskResult = Result<(), String>;

const PROVIDER_PROFILE_BUNDLE_CATALOG: [(&str, &str); 6] = [
    ("1.0.0", "config/provider-profile-bundle/v1"),
    ("1.1.0", "config/provider-profile-bundle/v1.1.0"),
    ("1.2.0", "config/provider-profile-bundle/v1.2.0"),
    ("1.2.1", "config/provider-profile-bundle/v1.2.1"),
    ("1.2.2", "config/provider-profile-bundle/v1.2.2"),
    ("1.3.0", "config/provider-profile-bundle/v1.3.0"),
];

fn main() -> ExitCode {
    match dispatch(env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(arguments: Vec<String>) -> TaskResult {
    let Some(command) = arguments.first().map(String::as_str) else {
        return Err(usage());
    };
    let rest = &arguments[1..];

    match command {
        "ci" if rest.is_empty() => ci(),
        "quality" if rest.is_empty() => quality(),
        "workflow-lint" if rest.is_empty() => workflow_lint(),
        "production-deps" if rest == ["--check"] => production_dependencies_check(),
        "storage" if rest == ["check"] => storage::check(&root()),
        "storage" if rest == ["audit"] => storage::audit(&root()),
        "e2e-openshell-adapter" if rest.is_empty() => e2e_openshell_adapter(),
        "e2e-governed-connections" if rest.is_empty() => e2e_governed_connections(),
        "e2e-hosted-litellm-aliases" if rest.is_empty() => e2e_hosted_litellm_aliases(),
        "e2e-postgres-tls" if rest.is_empty() => e2e_postgres_tls(),
        "browser-e2e" if rest.is_empty() => browser_e2e(false),
        "browser-e2e" if rest == ["--browser-ready"] => browser_e2e(true),
        "journeys" => journeys(rest),
        "policy-test" if rest.is_empty() => policy_test(),
        "migrate-check" if rest.is_empty() => migrate_check(),
        "generate-manifests" if rest.is_empty() => generate_manifests(),
        "verify-manifests" if rest.is_empty() => verify_manifests(),
        "check-neutrality" if rest.is_empty() => check_neutrality(),
        "check-secrets" if rest.is_empty() => check_secrets(),
        "m1-contracts" if rest == ["--check"] => m1_contracts_check(),
        "conformance" => conformance(rest),
        "register" => register(rest),
        "ports" if rest == ["--check"] => ports_check(),
        "provider-profile-bundle" => provider_profile_bundle(rest),
        "layering-test" if rest.is_empty() => layering_test(),
        "dev" => dev(rest),
        _ => Err(usage()),
    }
}

fn usage() -> String {
    [
        "usage: cargo xtask <command>",
        "commands:",
        "  ci",
        "  quality",
        "  workflow-lint",
        "  production-deps --check",
        "  storage check|audit",
        "  e2e-openshell-adapter",
        "  e2e-governed-connections",
        "  e2e-hosted-litellm-aliases",
        "  e2e-postgres-tls",
        "  browser-e2e [--browser-ready]",
        "  journeys --tags <expression>",
        "  policy-test",
        "  migrate-check",
        "  generate-manifests",
        "  verify-manifests",
        "  check-neutrality",
        "  check-secrets",
        "  m1-contracts --check",
        "  conformance --pinned|--latest",
        "  register --check",
        "  ports --check",
        "  provider-profile-bundle validate",
        "  provider-profile-bundle render --inputs <file>",
        "  provider-profile-bundle install --inputs <file> --output <directory>",
        "  provider-profile-bundle reconcile --inputs <file> --output <directory>",
        "  provider-profile-bundle upgrade --from-inputs <file> --inputs <file> --output <directory>",
        "  layering-test",
        "  dev doctor",
    ]
    .join("\n")
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn ci() -> TaskResult {
    require_ci_tool_versions()?;
    quality_after_tool_checks()?;
    run("bash", &["scripts/check-litellm-image-pins.sh"])?;
    run("bash", &["scripts/test-check-litellm-image-pins.sh"])?;
    run("bash", &["scripts/test-governed-dependency-charts.sh"])?;
    run("bash", &["scripts/test-core-install-chart.sh"])?;
    run("bash", &["scripts/test-claude-code-launcher.sh"])?;
    run("bash", &["scripts/test-ci-change-class.sh"])?;
    run("bash", &["scripts/test-release-asset-retries.sh"])?;
    run("bash", &["scripts/test-validate-release-artifacts.sh"])?;
    conformance(&["--pinned".to_owned()])
}

fn quality() -> TaskResult {
    require_quality_tool_versions()?;
    quality_after_tool_checks()
}

fn quality_after_tool_checks() -> TaskResult {
    storage::check(&root())?;
    workflow_lint()?;
    run("cargo", &["fmt", "--all", "--", "--check"])?;
    run(
        "cargo",
        &[
            "fmt",
            "--manifest-path",
            "conformance/Cargo.toml",
            "--",
            "--check",
        ],
    )?;
    run(
        "cargo",
        &["fmt", "--manifest-path", "e2e/Cargo.toml", "--", "--check"],
    )?;
    run(
        "cargo",
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
    )?;
    run("cargo", &["test", "--workspace"])?;
    run(
        "cargo",
        &["test", "--manifest-path", "e2e/Cargo.toml", "--no-run"],
    )?;
    production_dependencies_check()?;
    // Vendor SDKs are introduced in later slices, so unused wrapper declarations
    // are expected here. `layering_test` below exercises the wrapper rule itself.
    run("cargo", &["deny", "check", "-A", "unused-wrapper"])?;
    policy_test()?;
    migrate_check()?;
    verify_manifests()?;
    m1_contracts_check()?;
    check_neutrality()?;
    check_secrets()?;
    provider_profile_bundle_validate()?;
    register(&["--check".to_owned()])?;
    ports_check()?;
    layering_test()
}

fn production_dependencies_check() -> TaskResult {
    for package in [
        "steward-apiserver-bin",
        "steward-controller-bin",
        "steward-mint-bin",
        "steward-trigger-receiver",
    ] {
        println!("+ cargo tree --edges normal --package {package}");
        let output = checked_command("cargo")?
            .args(["tree", "--edges", "normal", "--package", package])
            .current_dir(root())
            .output()
            .map_err(|error| {
                format!("failed to inspect production dependencies for {package}: {error}")
            })?;
        if !output.status.success() {
            return Err(format!(
                "cargo tree failed for production package {package}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        validate_production_dependency_tree(package, &String::from_utf8_lossy(&output.stdout))?;
    }
    println!("production-deps --check: shipped binaries exclude test-only cryptography");
    Ok(())
}

fn validate_production_dependency_tree(package: &str, tree: &str) -> TaskResult {
    for forbidden in ["p256 v", "crypto-bigint v0.5."] {
        if tree.lines().any(|line| line.contains(forbidden)) {
            return Err(format!(
                "production package {package} includes forbidden dependency `{forbidden}`"
            ));
        }
    }
    Ok(())
}

fn require_quality_tool_versions() -> TaskResult {
    require_tool_version("cargo", &["--version"], "1.95.0", "https://rustup.rs/")?;
    require_tool_version(
        "cargo",
        &["deny", "--version"],
        "0.20.2",
        "https://github.com/EmbarkStudios/cargo-deny/releases/tag/0.20.2",
    )?;
    require_tool_version(
        "opa",
        &["version"],
        "1.18.2",
        "https://github.com/open-policy-agent/opa/releases/tag/v1.18.2",
    )?;
    require_tool_version("git", &["--version"], "*", "https://git-scm.com/downloads")?;
    require_tool_version(
        "sha256sum",
        &["--version"],
        "*",
        "https://www.gnu.org/software/coreutils/",
    )
}

fn require_ci_tool_versions() -> TaskResult {
    require_quality_tool_versions()?;
    for (program, arguments, expected, installation_url) in [
        (
            "bash",
            &["--version"][..],
            "*",
            "https://www.gnu.org/software/bash/",
        ),
        (
            "helm",
            &["version", "--short"][..],
            "3.17.1",
            "https://github.com/helm/helm/releases/tag/v3.17.1",
        ),
        (
            "grep",
            &["--version"][..],
            "*",
            "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/grep.html",
        ),
        (
            "bun",
            &["--version"][..],
            "1.2.21",
            "https://github.com/oven-sh/bun/releases/tag/bun-v1.2.21",
        ),
    ] {
        require_tool_version(program, arguments, expected, installation_url)?;
    }
    Ok(())
}

fn workflow_lint() -> TaskResult {
    validate_workflow_tool_setup(&root().join(".github/workflows"))?;
    require_tool_version(
        "actionlint",
        &["-version"],
        "1.7.7",
        "https://github.com/rhysd/actionlint/releases/tag/v1.7.7",
    )?;
    require_tool_version(
        "shellcheck",
        &["--version"],
        "0.10.0",
        "https://github.com/koalaman/shellcheck/releases/tag/v0.10.0",
    )?;
    run("actionlint", &[])?;

    let output = git_command_in_repository(&root())?
        .args(["ls-files", "-z", "--", "*.sh"])
        .output()
        .map_err(|error| format!("failed to discover tracked shell scripts: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git could not discover tracked shell scripts: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let scripts = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            String::from_utf8(path.to_vec())
                .map_err(|_| "git returned a non-UTF-8 shell script path".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if scripts.is_empty() {
        return Err("no tracked shell scripts were discovered".to_owned());
    }

    println!("+ shellcheck {}", scripts.join(" "));
    let status = checked_command("shellcheck")?
        .args(&scripts)
        .current_dir(root())
        .status()
        .map_err(|error| format!("failed to run shellcheck: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("shellcheck exited with {status}"))
    }
}

fn validate_workflow_tool_setup(workflows_directory: &Path) -> TaskResult {
    let mut workflow_paths = fs::read_dir(workflows_directory)
        .map_err(|error| {
            format!(
                "failed to inspect workflow directory {}: {error}",
                workflows_directory.display()
            )
        })?
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|error| format!("failed to inspect workflow entry: {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    workflow_paths.retain(|path| {
        matches!(
            path.extension().and_then(OsStr::to_str),
            Some("yml" | "yaml")
        )
    });
    workflow_paths.sort();

    for path in workflow_paths {
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("failed to read workflow {}: {error}", path.display()))?;
        let workflow = serde_saphyr::from_str::<serde_json::Value>(&source)
            .map_err(|error| format!("workflow {} is not valid YAML: {error}", path.display()))?;
        validate_workflow_actions(&path, &workflow)?;
    }
    Ok(())
}

fn validate_workflow_actions(path: &Path, value: &serde_json::Value) -> TaskResult {
    match value {
        serde_json::Value::Object(object) => {
            if let Some(serde_json::Value::String(action)) = object.get("uses") {
                validate_workflow_action(path, action, object.get("with"))?;
            }
            for nested in object.values() {
                validate_workflow_actions(path, nested)?;
            }
        }
        serde_json::Value::Array(values) => {
            for nested in values {
                validate_workflow_actions(path, nested)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_workflow_action(
    path: &Path,
    action: &str,
    inputs: Option<&serde_json::Value>,
) -> TaskResult {
    const SETUP_TOOLS: &str = "./.github/actions/setup-tools";
    const PINNED_TOOLS: [&str; 10] = [
        "actionlint",
        "cargo-deny",
        "cargo-zigbuild",
        "helm",
        "kind",
        "kubectl",
        "opa",
        "oras",
        "shellcheck",
        "zig",
    ];

    if action == SETUP_TOOLS {
        if let Some(serde_json::Value::Object(inputs)) = inputs {
            for tool in PINNED_TOOLS {
                let version_input = format!("{tool}-version");
                if inputs.contains_key(&version_input) {
                    return Err(format!(
                        "workflow {} overrides the central {tool} pin; update {SETUP_TOOLS} instead",
                        path.display()
                    ));
                }
            }
        }
        return Ok(());
    }
    if action.starts_with("./") {
        return Ok(());
    }

    let (action_name, revision) = action.rsplit_once('@').ok_or_else(|| {
        format!(
            "workflow {} action `{action}` must use an exact commit SHA",
            path.display()
        )
    })?;
    if revision.len() != 40 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "workflow {} action `{action}` must use an exact 40-character commit SHA",
            path.display()
        ));
    }

    let normalized = action_name.to_ascii_lowercase();
    let installer = normalized.contains("setup") || normalized.contains("install");
    if installer && PINNED_TOOLS.iter().any(|tool| normalized.contains(tool)) {
        return Err(format!(
            "workflow {} installs a centrally pinned tool through `{action_name}`; use {SETUP_TOOLS}",
            path.display()
        ));
    }
    Ok(())
}

fn m1_contracts_check() -> TaskResult {
    let directory = root().join("docs/contracts/m1/v1");
    let summary = validate_m1_contract_directory(&directory).map_err(|error| {
        format!(
            "M1 contract validation failed for {}: {error}",
            directory.display()
        )
    })?;
    println!(
        "m1-contracts --check: {} definitions; {} positive, {} negative, {} compatibility fixtures",
        summary.definitions,
        summary.positive_fixtures,
        summary.negative_fixtures,
        summary.compatibility_fixtures
    );
    Ok(())
}

fn provider_profile_bundle_validate() -> TaskResult {
    for (version, relative_directory) in PROVIDER_PROFILE_BUNDLE_CATALOG {
        let directory = root().join(relative_directory);
        validate_provider_profile_bundle_directory(&directory).map_err(|error| {
            format!(
                "provider profile bundle {version} validation failed for {}: {error}",
                directory.display()
            )
        })?;
        println!(
            "provider-profile-bundle: {} validated as immutable product-owned bundle {version}",
            directory.display()
        );
    }
    Ok(())
}

fn provider_profile_bundle(arguments: &[String]) -> TaskResult {
    match arguments {
        [command] if command == "validate" => provider_profile_bundle_validate(),
        [command, inputs_flag, input_path] if command == "render" && inputs_flag == "--inputs" => {
            let rendered = render_provider_profile_bundle_from_input(input_path)?;
            let output = serde_json::to_string_pretty(&rendered.state)
                .map_err(|error| format!("failed to serialize rendered provider profiles: {error}"))?;
            println!("{output}");
            Ok(())
        }
        [command, inputs_flag, input_path, output_flag, output_directory]
            if command == "install" && inputs_flag == "--inputs" && output_flag == "--output" =>
        {
            let rendered = render_provider_profile_bundle_from_input(input_path)?;
            install_rendered_provider_profile_bundle(Path::new(output_directory), &rendered)?;
            println!(
                "provider-profile-bundle: installed {} {} into {}",
                rendered
                    .state
                    .pointer("/bundle/id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown"),
                rendered
                    .state
                    .pointer("/bundle/version")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown"),
                output_directory
            );
            Ok(())
        }
        [command, inputs_flag, input_path, output_flag, output_directory]
            if command == "reconcile" && inputs_flag == "--inputs" && output_flag == "--output" =>
        {
            let rendered = render_provider_profile_bundle_from_input(input_path)?;
            reconcile_rendered_provider_profile_bundle(Path::new(output_directory), &rendered)?;
            println!(
                "provider-profile-bundle: verified same-bundle installation in {output_directory}"
            );
            Ok(())
        }
        [
            command,
            from_inputs_flag,
            from_input_path,
            inputs_flag,
            input_path,
            output_flag,
            output_directory,
        ] if command == "upgrade"
            && from_inputs_flag == "--from-inputs"
            && inputs_flag == "--inputs"
            && output_flag == "--output" =>
        {
            let current = render_provider_profile_bundle_from_input(from_input_path)?;
            let replacement = render_provider_profile_bundle_from_input(input_path)?;
            upgrade_rendered_provider_profile_bundle(
                Path::new(output_directory),
                &current,
                &replacement,
            )?;
            let current_identity = current
                .state
                .pointer("/bundle/version")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            let replacement_identity = replacement
                .state
                .pointer("/bundle/version")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            println!(
                "provider-profile-bundle: upgraded exact steward-runtime-providers@{current_identity} installation to {replacement_identity} in {output_directory}"
            );
            Ok(())
        }
        _ => Err(
            "usage: cargo xtask provider-profile-bundle validate|render --inputs <file>|install --inputs <file> --output <directory>|reconcile --inputs <file> --output <directory>|upgrade --from-inputs <file> --inputs <file> --output <directory>"
                .to_owned(),
        ),
    }
}

fn render_provider_profile_bundle_from_input(
    input_path: &str,
) -> Result<xtask::RenderedProviderProfileBundle, String> {
    let input_content = fs::read_to_string(input_path).map_err(|error| {
        format!("provider profile environment input file {input_path} is required: {error}")
    })?;
    let directory = provider_profile_bundle_directory_for_inputs(&input_content)?;
    render_provider_profile_bundle_directory(&directory, &input_content)
}

fn provider_profile_bundle_directory_for_inputs(input_content: &str) -> Result<PathBuf, String> {
    let inputs: serde_json::Value = serde_json::from_str(input_content)
        .map_err(|error| format!("provider profile environment inputs must be JSON: {error}"))?;
    let bundle_id = inputs
        .pointer("/bundle/id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "provider profile environment inputs require bundle.id".to_owned())?;
    let bundle_version = inputs
        .pointer("/bundle/version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "provider profile environment inputs require bundle.version".to_owned())?;
    if bundle_id != "steward-runtime-providers" {
        return Err(format!(
            "provider profile environment inputs select unsupported bundle id {bundle_id}"
        ));
    }
    let relative_directory = PROVIDER_PROFILE_BUNDLE_CATALOG
        .iter()
        .find_map(|(version, directory)| (*version == bundle_version).then_some(*directory))
        .ok_or_else(|| {
            format!(
                "provider profile environment inputs select unsupported steward-runtime-providers version {bundle_version}"
            )
        })?;
    Ok(root().join(relative_directory))
}

fn e2e_openshell_adapter() -> TaskResult {
    run("bash", &["scripts/openshell-adapter-e2e.sh"])
}

fn e2e_governed_connections() -> TaskResult {
    run("bash", &["scripts/governed-connections-e2e.sh"])
}

fn e2e_hosted_litellm_aliases() -> TaskResult {
    run("bash", &["scripts/hosted-litellm-alias-e2e.sh"])
}

fn e2e_postgres_tls() -> TaskResult {
    run("bash", &["scripts/postgres-tls-e2e.sh"])
}

fn browser_e2e(browser_ready: bool) -> TaskResult {
    let browser_e2e_directory = root().join("target/browser-e2e");
    let cache = browser_e2e_directory.join("bun-cache");
    let browsers = browser_e2e_directory.join("browsers");
    fs::create_dir_all(&cache)
        .map_err(|error| format!("failed to create browser E2E Bun cache: {error}"))?;
    fs::create_dir_all(&browsers)
        .map_err(|error| format!("failed to create browser E2E browser directory: {error}"))?;
    let bun_environment = [
        ("BUN_INSTALL_CACHE_DIR", cache.as_os_str()),
        ("PLAYWRIGHT_BROWSERS_PATH", browsers.as_os_str()),
    ];
    if !browser_ready {
        run_with_env("bun", &["install", "--frozen-lockfile"], &bun_environment)?;
        run_with_env(
            "bunx",
            &["playwright", "install", "chromium"],
            &bun_environment,
        )?;
    }
    run("bun", &["run", "web:check"])?;
    run("bun", &["run", "--cwd", "web", "build"])?;
    run_with_env("bun", &["run", "test:browser-e2e"], &bun_environment)
}

fn journey_tags(arguments: &[String]) -> Result<&str, String> {
    match arguments {
        [flag, tags] if flag == "--tags" && !tags.trim().is_empty() => Ok(tags),
        _ => Err("usage: cargo xtask journeys --tags <expression>".to_owned()),
    }
}

fn journeys(arguments: &[String]) -> TaskResult {
    let tags = journey_tags(arguments)?;
    run_with_env(
        "bun",
        &["run", "journeys:run"],
        &[("STEWARD_JOURNEY_TAGS", OsStr::new(tags))],
    )
}

fn policy_test() -> TaskResult {
    run("opa", &["test", "policy"])
}

fn migrate_check() -> TaskResult {
    let directory = root().join("migrations");
    ensure_directory(&directory)?;
    let names = files_with_extension(&directory, "sql")?
        .into_iter()
        .filter_map(|path| path.file_name().and_then(OsStr::to_str).map(str::to_owned))
        .collect::<Vec<_>>();
    let base = resolve_migration_base()?;
    let changes = migration_changes(&root(), &base)?;
    let violations = migration_history_violations(&changes);
    if !violations.is_empty() {
        return Err(format!(
            "existing migrations are immutable; only additions are allowed:\n{}",
            violations.join("\n")
        ));
    }
    println!(
        "migrate-check: {} migration files; append-only history verified against {base}",
        names.len(),
    );
    Ok(())
}

fn git_command_in_repository(repository: &Path) -> Result<Command, String> {
    let mut command = checked_command("git")?;
    command.current_dir(repository);
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_QUARANTINE_PATH",
        "GIT_NAMESPACE",
        "GIT_PREFIX",
    ] {
        command.env_remove(variable);
    }
    Ok(command)
}

fn migration_changes(repository: &Path, base: &str) -> Result<String, String> {
    let range = format!("{base}...HEAD");
    let output = git_command_in_repository(repository)?
        .args([
            "diff",
            "--name-status",
            "--find-renames",
            &range,
            "--",
            ":(glob)migrations/*.sql",
        ])
        .output()
        .map_err(|error| format!("failed to inspect migration history: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git could not compare migration history against {base}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| "git returned non-UTF-8 migration paths".to_owned())
}

fn resolve_migration_base() -> Result<String, String> {
    let configured = env::var("STEWARD_MIGRATION_BASE").ok();
    let candidates = migration_base_candidates(configured.as_deref());
    let mut resolved = Vec::new();

    for candidate in &candidates {
        if let Some(commit) = resolve_git_commit(candidate)? {
            resolved.push((candidate.clone(), commit));
        }
    }

    select_migration_base(&candidates, &resolved)
}

fn resolve_git_commit(reference: &str) -> Result<Option<String>, String> {
    let commitish = format!("{reference}^{{commit}}");
    let output = checked_command("git")?
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &commitish,
        ])
        .current_dir(root())
        .output()
        .map_err(|error| format!("failed to resolve migration base {reference}: {error}"))?;
    if output.status.success() {
        return String::from_utf8(output.stdout)
            .map(|commit| Some(commit.trim().to_owned()))
            .map_err(|_| format!("git returned a non-UTF-8 commit for {reference}"));
    }
    if output.stderr.is_empty() {
        return Ok(None);
    }

    Err(format!(
        "git could not resolve migration base {reference}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn verify_manifests() -> TaskResult {
    let directory = root().join("manifests");
    ensure_directory(&directory)?;
    let expected_path = directory.join("agents.apelogic.ai_agentruntimes.yaml");
    let actual = fs::read_to_string(&expected_path)
        .map_err(|error| format!("failed to read {}: {error}", expected_path.display()))?;
    let expected = render_agent_runtime_crd()?;
    if actual != expected {
        return Err(format!(
            "{} is stale; run `cargo xtask generate-manifests`",
            expected_path.display()
        ));
    }
    let generated = files_with_extension(&directory, "yaml")?;
    if generated != [expected_path] {
        return Err("manifests contains an unrecognized generated YAML file".to_owned());
    }
    println!("verify-manifests: AgentRuntime CRD matches steward-types");
    Ok(())
}

fn generate_manifests() -> TaskResult {
    let directory = root().join("manifests");
    ensure_directory(&directory)?;
    let path = directory.join("agents.apelogic.ai_agentruntimes.yaml");
    write_file(&path, &render_agent_runtime_crd()?)?;
    println!("generate-manifests: wrote {}", path.display());
    Ok(())
}

fn render_agent_runtime_crd() -> Result<String, String> {
    let yaml = serde_saphyr::to_string(&agent_runtime_crd())
        .map_err(|error| format!("failed to serialize AgentRuntime CRD: {error}"))?;
    Ok(format!(
        "# Generated by `cargo xtask generate-manifests`; do not edit.\n{yaml}"
    ))
}

fn check_neutrality() -> TaskResult {
    let repository = root();
    let files = collect_files(&repository)?;
    let mut failures = Vec::new();

    for path in files.into_iter().filter(|path| is_test_path(path)) {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let violations = neutrality_violations(&content);
        if !violations.is_empty() {
            failures.push(format!(
                "{}: {} non-reserved identifiers",
                display_relative(&path, &repository),
                violations.len()
            ));
        }
    }

    if failures.is_empty() {
        println!("check-neutrality: all test identifiers use reserved ranges");
        Ok(())
    } else {
        Err(format!(
            "neutrality violations found:\n{}",
            failures.join("\n")
        ))
    }
}

fn check_secrets() -> TaskResult {
    let repository = root();
    let mut failures = Vec::new();

    for path in collect_files(&repository)? {
        let content = fs::read(&path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        let lines = secret_violations(&path, &content);
        if !lines.is_empty() {
            failures.push(format!(
                "{}: suspicious material at line(s) {}",
                display_relative(&path, &repository),
                lines
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }

    if failures.is_empty() {
        println!("check-secrets: working tree contains no recognized secret material");
        Ok(())
    } else {
        Err(format!(
            "secret scan rejected the working tree:\n{}",
            failures.join("\n")
        ))
    }
}

fn conformance(arguments: &[String]) -> TaskResult {
    require_executed_tool_version("cargo")?;
    require_executed_tool_version("bun")?;
    if arguments != ["--pinned"] && arguments != ["--latest"] {
        return Err("conformance requires exactly --pinned or --latest".to_owned());
    }
    validate_register()?;
    let target = arguments[0].trim_start_matches("--");
    run_conformance_module(target, "G-1", "g1_egress")?;
    run_conformance_module(target, "G-2", "g2_credential_isolation")?;
    run_conformance_module(target, "G-4", "g4_revocation")?;
    run_conformance_module(target, "G-5", "g5_model_allowlist")?;
    println!(
        "conformance --{target}: G-1, G-2, G-4, and G-5 each executed exactly one negative test"
    );
    Ok(())
}

fn run_conformance_module(target: &str, guarantee: &str, module: &str) -> TaskResult {
    let output = checked_command("cargo")?
        .args([
            "test",
            "--manifest-path",
            "conformance/Cargo.toml",
            "--test",
            module,
            "--",
            "--nocapture",
        ])
        .env("STEWARD_CONFORMANCE_TARGET", target)
        .current_dir(root())
        .output()
        .map_err(|error| format!("failed to run {guarantee} {target} conformance: {error}"))?;
    io::stdout()
        .write_all(&output.stdout)
        .map_err(|error| format!("failed to relay {guarantee} conformance output: {error}"))?;
    io::stderr()
        .write_all(&output.stderr)
        .map_err(|error| format!("failed to relay {guarantee} conformance diagnostics: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{guarantee} {target} conformance exited with {}",
            output.status
        ));
    }
    validate_conformance_test_result_for(&String::from_utf8_lossy(&output.stdout), guarantee)?;
    Ok(())
}

#[cfg(test)]
fn validate_conformance_test_result(output: &str) -> TaskResult {
    validate_conformance_test_result_for(output, "G-2")
}

fn validate_conformance_test_result_for(output: &str, guarantee: &str) -> TaskResult {
    const EXPECTED_RUST: &str =
        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out";
    let expected_upstream = format!("{guarantee} upstream result: 1 passed; 0 failed; 0 skipped");
    let rust_summaries = output
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("test result:"))
        .collect::<Vec<_>>();
    let upstream_summaries = output
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with(&format!("{guarantee} upstream result:")))
        .collect::<Vec<_>>();
    if rust_summaries.len() == 1
        && rust_summaries[0].starts_with(EXPECTED_RUST)
        && upstream_summaries == [expected_upstream]
    {
        Ok(())
    } else {
        Err(format!(
            "{guarantee} evidence must execute exactly one upstream test and one Rust wrapper with none skipped, ignored, or filtered; upstream: {}; Rust: {}",
            upstream_summaries.join(" | "),
            rust_summaries.join(" | ")
        ))
    }
}

fn register(arguments: &[String]) -> TaskResult {
    if arguments != ["--check"] {
        return Err("register accepts exactly `--check`".to_owned());
    }
    validate_register()?;
    println!("register --check: declarative register shape is valid");
    Ok(())
}

fn validate_register() -> TaskResult {
    let path = root().join("conformance/register.toml");
    let content = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    validate_register_content(&content)?;
    for (guarantee, module) in [
        ("G-2", "g2_credential_isolation"),
        ("G-5", "g5_model_allowlist"),
    ] {
        let path = root()
            .join("conformance")
            .join("tests")
            .join(format!("{module}.rs"));
        if !path.is_file() {
            return Err(format!(
                "{guarantee} claim has no conformance module {}",
                path.display()
            ));
        }
    }
    Ok(())
}

fn ports_check() -> TaskResult {
    let fake = FAKE_PORTS.iter().copied().collect::<BTreeSet<_>>();
    let declared = PORTS
        .iter()
        .map(|descriptor| descriptor.name)
        .collect::<BTreeSet<_>>();
    if fake != declared {
        return Err("fake adapter must implement every declared port".to_owned());
    }

    let real_implementations = real_implemented_ports();
    for descriptor in PORTS {
        let expected = if real_implementations.contains(descriptor.name) {
            Maturity::Proven
        } else {
            Maturity::Provisional
        };
        if descriptor.maturity != expected {
            return Err(format!(
                "{} maturity is {:?}, but implementors derive {:?}",
                descriptor.name, descriptor.maturity, expected
            ));
        }
    }
    println!(
        "ports --check: {} ports declared; fake complete; maturity derived",
        PORTS.len()
    );
    Ok(())
}

fn real_implemented_ports() -> BTreeSet<&'static str> {
    [
        GITHUB_SOURCE_PORTS.as_slice(),
        steward_adapter_jira::IMPLEMENTED_PORTS.as_slice(),
        steward_adapter_litellm::IMPLEMENTED_PORTS.as_slice(),
        steward_adapter_mcp_gw::IMPLEMENTED_PORTS.as_slice(),
        steward_adapter_opa::IMPLEMENTED_PORTS.as_slice(),
        steward_adapter_openshell::IMPLEMENTED_PORTS.as_slice(),
        steward_adapter_spire::IMPLEMENTED_PORTS.as_slice(),
    ]
    .into_iter()
    .flatten()
    .copied()
    .collect()
}

fn layering_test() -> TaskResult {
    require_tool_version(
        "cargo",
        &["deny", "--version"],
        "0.20.2",
        "https://github.com/EmbarkStudios/cargo-deny/releases/tag/0.20.2",
    )?;
    let fixture = root()
        .join("target")
        .join("xtask")
        .join(format!("layering-{}", std::process::id()));
    if fixture.exists() {
        return Err(format!(
            "refusing to overwrite existing layering fixture {}",
            fixture.display()
        ));
    }
    let guard = TemporaryTree::create(fixture)?;
    write_layering_fixture(guard.path(), false)?;
    run_in(
        guard.path(),
        "cargo",
        &[
            "deny",
            "--manifest-path",
            "Cargo.toml",
            "--config",
            root().join("deny.toml").to_string_lossy().as_ref(),
            "check",
            "-A",
            "unused-wrapper",
            "bans",
        ],
    )?;

    write_layering_fixture(guard.path(), true)?;
    let output = checked_command("cargo")?
        .args([
            "deny",
            "--manifest-path",
            "Cargo.toml",
            "--config",
            root().join("deny.toml").to_string_lossy().as_ref(),
            "check",
            "-A",
            "unused-wrapper",
            "bans",
        ])
        .current_dir(guard.path())
        .output()
        .map_err(|error| format!("failed to run planted layering violation: {error}"))?;
    if output.status.success() {
        return Err("cargo-deny accepted a planted vendor dependency in core".to_owned());
    }
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    if !diagnostic.contains("banned") || !diagnostic.contains("steward-controller") {
        return Err(
            "cargo-deny rejected the fixture for the wrong reason; expected the planted core dependency"
                .to_owned(),
        );
    }
    println!("layering-test: allowed wrapper passed and planted core violation was rejected");
    Ok(())
}

fn write_layering_fixture(directory: &Path, include_violation: bool) -> TaskResult {
    let members = if include_violation {
        "\"vendor\", \"adapter\", \"core\""
    } else {
        "\"vendor\", \"adapter\""
    };
    write_file(
        &directory.join("Cargo.toml"),
        &format!("[workspace]\nresolver = \"2\"\nmembers = [{members}]\n"),
    )?;
    write_crate(directory, "vendor", "openshell-sdk", "")?;
    write_crate(
        directory,
        "adapter",
        "steward-adapter-openshell",
        "openshell-sdk = { path = \"../vendor\", version = \"=0.0.0\" }",
    )?;
    if include_violation {
        write_crate(
            directory,
            "core",
            "steward-controller",
            "openshell-sdk = { path = \"../vendor\", version = \"=0.0.0\" }",
        )?;
    }
    Ok(())
}

fn write_crate(directory: &Path, folder: &str, name: &str, dependencies: &str) -> TaskResult {
    let crate_directory = directory.join(folder);
    fs::create_dir_all(crate_directory.join("src"))
        .map_err(|error| format!("failed to create fixture crate {folder}: {error}"))?;
    write_file(
        &crate_directory.join("Cargo.toml"),
        &format!(
            "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\nlicense = \"Apache-2.0\"\n\n[dependencies]\n{dependencies}\n"
        ),
    )?;
    write_file(&crate_directory.join("src/lib.rs"), "")?;
    Ok(())
}

fn write_file(path: &Path, content: &str) -> TaskResult {
    fs::write(path, content).map_err(|error| format!("failed to write {}: {error}", path.display()))
}

fn dev(arguments: &[String]) -> TaskResult {
    let Some(operation) = arguments.first().map(String::as_str) else {
        return Err("dev requires doctor".to_owned());
    };
    if arguments.len() != 1 {
        return Err("dev accepts exactly one operation".to_owned());
    }
    match operation {
        "doctor" => dev_doctor(),
        _ => Err("dev requires doctor".to_owned()),
    }
}

fn dev_doctor() -> TaskResult {
    if let Ok(context) = env::var("STEWARD_TEST_KUBE_CONTEXT") {
        validate_local_test_context(&context)?;
    }
    let run_directory = root().join(".steward-run");
    if run_directory.exists() {
        let mut entries = fs::read_dir(&run_directory)
            .map_err(|error| format!("failed to inspect {}: {error}", run_directory.display()))?;
        if entries.next().is_some() {
            return Err(format!(
                "{} contains run artifacts; clean them by their recorded run ID",
                run_directory.display()
            ));
        }
    }
    println!("dev doctor: no Steward run artifacts found; ambient kube context was not used");
    Ok(())
}

fn validate_local_test_context(context: &str) -> TaskResult {
    if local_test_context_is_safe(context) {
        Ok(())
    } else {
        Err(format!(
            "refusing kube context `{context}`; expected kind-steward-* or k3d-steward-*"
        ))
    }
}

fn run(program: &str, arguments: &[&str]) -> TaskResult {
    run_in(&root(), program, arguments)
}

fn run_with_env(program: &str, arguments: &[&str], environment: &[(&str, &OsStr)]) -> TaskResult {
    println!("+ {program} {}", arguments.join(" "));
    let status = checked_command(program)?
        .args(arguments)
        .envs(environment.iter().copied())
        .current_dir(root())
        .status()
        .map_err(|error| format!("failed to run {program}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited with {status}"))
    }
}

fn run_in(directory: &Path, program: &str, arguments: &[&str]) -> TaskResult {
    println!("+ {program} {}", arguments.join(" "));
    let status = checked_command(program)?
        .args(arguments)
        .current_dir(directory)
        .status()
        .map_err(|error| format!("failed to run {program}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited with {status}"))
    }
}

fn ensure_directory(path: &Path) -> TaskResult {
    if path.is_dir() {
        Ok(())
    } else {
        Err(format!("required directory is missing: {}", path.display()))
    }
}

fn files_with_extension(directory: &Path, extension: &str) -> Result<Vec<PathBuf>, String> {
    let mut paths = fs::read_dir(directory)
        .map_err(|error| format!("failed to read {}: {error}", directory.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension() == Some(OsStr::new(extension)))
        .collect::<Vec<_>>();
    paths.sort();
    Ok(paths)
}

fn collect_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    collect_files_inner(root, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_files_inner(directory: &Path, files: &mut Vec<PathBuf>) -> TaskResult {
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("failed to read {}: {error}", directory.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("failed to inspect {}: {error}", directory.display()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("failed to inspect {}: {error}", path.display()))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if should_skip_directory(&path) {
                continue;
            }
            collect_files_inner(&path, files)?;
        } else if file_type.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

fn should_skip_directory(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(OsStr::to_str),
        Some(".git" | ".next" | "target" | "node_modules" | ".steward-run" | ".worktrees")
    )
}

fn is_test_path(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component.as_os_str().to_str(),
            Some("tests" | "testdata" | "fixtures")
        )
    }) || path
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.contains("_test."))
}

fn display_relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

struct TemporaryTree {
    path: PathBuf,
}

impl TemporaryTree {
    fn create(path: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&path)
            .map_err(|error| format!("failed to create {}: {error}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TemporaryTree {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.path) {
            eprintln!(
                "warning: failed to remove owned fixture {}: {error}",
                self.path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        checked_command, git_command_in_repository, journey_tags, migration_changes,
        provider_profile_bundle_directory_for_inputs, root, should_skip_directory,
        validate_conformance_test_result, validate_production_dependency_tree,
        validate_workflow_action, validate_workflow_tool_setup,
    };
    use std::collections::BTreeSet;
    use std::fs;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_REPOSITORY_ID: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn production_dependency_tree_rejects_test_only_cryptography() -> Result<(), String> {
        validate_production_dependency_tree(
            "steward-apiserver-bin",
            "steward-apiserver-bin v0.3.22",
        )?;

        for (forbidden, crate_name) in [
            ("p256 v0.13.2", "p256"),
            ("crypto-bigint v0.5.5", "crypto-bigint"),
        ] {
            let tree = format!("steward-apiserver-bin v0.3.22\n└── {forbidden}");
            let Err(error) = validate_production_dependency_tree("steward-apiserver-bin", &tree)
            else {
                return Err(format!(
                    "production tree accepted forbidden dependency {forbidden}"
                ));
            };
            assert!(error.contains("steward-apiserver-bin"));
            assert!(error.contains(crate_name));
        }
        Ok(())
    }

    #[test]
    fn workflows_install_pinned_tools_only_through_setup_tools() -> Result<(), String> {
        validate_workflow_tool_setup(&root().join(".github/workflows"))
    }

    #[test]
    fn workflow_tool_setup_rejects_bypasses_and_floating_actions() -> Result<(), String> {
        let path = Path::new(".github/workflows/example.yml");
        let sha = "0123456789abcdef0123456789abcdef01234567";

        let Err(bypass) = validate_workflow_action(path, &format!("azure/setup-helm@{sha}"), None)
        else {
            return Err("an external Helm installer was accepted".to_owned());
        };
        assert!(bypass.contains("use ./.github/actions/setup-tools"));

        let Err(floating) = validate_workflow_action(path, "actions/checkout@v6", None) else {
            return Err("a floating external action was accepted".to_owned());
        };
        assert!(floating.contains("exact 40-character commit SHA"));

        let override_inputs = serde_json::json!({"helm-version": "3.17.1"});
        let Err(override_error) = validate_workflow_action(
            path,
            "./.github/actions/setup-tools",
            Some(&override_inputs),
        ) else {
            return Err("a workflow-specific Helm version was accepted".to_owned());
        };
        assert!(override_error.contains("overrides the central helm pin"));

        validate_workflow_action(
            path,
            "./.github/actions/setup-tools",
            Some(&serde_json::json!({"kubernetes-tools": "true"})),
        )?;
        validate_workflow_action(path, &format!("oven-sh/setup-bun@{sha}"), None)
    }

    fn uses_user_envelope_only_contract() -> Result<bool, String> {
        let chart = fs::read_to_string(root().join("charts/steward/Chart.yaml"))
            .map_err(|error| format!("Steward chart metadata is required: {error}"))?;
        let version = chart
            .lines()
            .find_map(|line| line.strip_prefix("version: "))
            .ok_or_else(|| "Steward chart version is required".to_owned())?;
        match version {
            "0.1.23" => Ok(false),
            "0.3.36" => Ok(true),
            other => Err(format!(
                "release enforcement has not reviewed Steward chart version {other}"
            )),
        }
    }

    fn text_files_below(path: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
        for entry in fs::read_dir(path)
            .map_err(|error| format!("failed to inspect {}: {error}", path.display()))?
        {
            let entry = entry.map_err(|error| {
                format!(
                    "failed to inspect an entry below {}: {error}",
                    path.display()
                )
            })?;
            let entry_path = entry.path();
            if entry_path.is_dir() {
                text_files_below(&entry_path, files)?;
                continue;
            }
            let is_text = entry_path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    matches!(
                        extension,
                        "rs" | "ts"
                            | "tsx"
                            | "js"
                            | "mjs"
                            | "json"
                            | "yaml"
                            | "yml"
                            | "toml"
                            | "sh"
                            | "md"
                            | "html"
                            | "css"
                    )
                });
            if is_text {
                files.push(entry_path);
            }
        }
        Ok(())
    }

    #[test]
    fn browser_e2e_ci_uses_the_pinned_nextjs_gate() -> Result<(), String> {
        let repository = root();
        let workflow = fs::read_to_string(repository.join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let package = fs::read_to_string(repository.join("package.json"))
            .map_err(|error| format!("pinned browser test package is required: {error}"))?;
        let bun_version = fs::read_to_string(repository.join(".bun-version"))
            .map_err(|error| format!("pinned Bun version is required: {error}"))?;
        let journey = fs::read_to_string(repository.join("tests/browser/steward-next.spec.mjs"))
            .map_err(|error| format!("Next browser journey is required: {error}"))?;
        let xtask_source = include_str!("main.rs");

        let browser_job = workflow
            .split("  browser-e2e:")
            .nth(1)
            .and_then(|jobs| jobs.split("\n  pinned:").next())
            .ok_or_else(|| "browser E2E CI job is required".to_owned())?;

        assert!(
            browser_job.contains("bun-version-file: .bun-version"),
            "browser E2E CI must use the repository-pinned Bun runtime"
        );
        assert!(
            browser_job.contains("bunx playwright install --with-deps chromium"),
            "browser E2E CI must install Playwright's pinned Chromium image"
        );
        assert!(
            browser_job.contains("PLAYWRIGHT_BROWSERS_PATH"),
            "browser E2E CI must use its ephemeral pinned browser image directory"
        );
        assert!(
            browser_job.contains("cargo xtask browser-e2e --browser-ready"),
            "browser E2E CI must use the cargo xtask gate"
        );
        assert!(
            browser_job.contains("bun run web:check")
                && browser_job.contains("bun run --cwd web build"),
            "browser E2E CI must reject stale generated clients before building the Next application"
        );
        assert!(
            xtask_source.contains("run(\"bun\", &[\"run\", \"web:check\"])")
                && xtask_source.contains("run(\"bun\", &[\"run\", \"--cwd\", \"web\", \"build\"])")
                && xtask_source.contains("run_with_env(\"bun\", &[\"run\", \"test:browser-e2e\"]"),
            "the local browser gate must verify, build, and exercise the Next.js application"
        );
        assert!(
            package.contains("\"@playwright/test\": \"1.62.1\""),
            "the browser runner must be exact-version pinned in the source manifest"
        );
        assert_eq!(bun_version.trim(), "1.2.21");
        for required in [
            "127.0.0.1",
            "Storage.prototype",
            "consoleErrors",
            "Connect GitHub",
            "Disconnect GitHub",
            "viewport",
        ] {
            assert!(
                journey.contains(required),
                "the browser journey must cover {required}"
            );
        }
        for required in [
            "content-security-policy",
            "strict-dynamic",
            "crossOriginRequests",
            "Sign in required",
            "Forbidden",
            "Workspace view",
            "scrollWidth",
        ] {
            assert!(
                journey.contains(required),
                "the Next browser journey must cover {required}"
            );
        }

        Ok(())
    }

    #[test]
    fn journeys_require_a_non_empty_tag_expression() {
        assert_eq!(
            journey_tags(&["--tags".to_owned(), "@smoke".to_owned()]),
            Ok("@smoke")
        );
        for arguments in [
            vec![],
            vec!["--tags".to_owned()],
            vec!["--tags".to_owned(), "  ".to_owned()],
            vec!["@smoke".to_owned()],
        ] {
            assert!(journey_tags(&arguments).is_err());
        }
    }

    /// The steward-web dependencies that must stay exact-version pinned.
    const EXACT_WEB_DEPENDENCIES: [&str; 4] =
        ["next", "react", "tailwindcss", "@hey-api/openapi-ts"];

    /// The oldest Next.js release with the fixes #614 required. Upgrades never fail it; only a new advisory that
    /// needs a newer minimum changes it.
    const NEXT_SECURITY_FLOOR: (u64, u64, u64) = (16, 4, 1);

    /// The release (`MAJOR.MINOR.PATCH`) and whether it carries a pre-release, when `version` names exactly one
    /// release rather than a range, a wildcard, or a tag. The versions themselves belong to web/package.json.
    fn exact_semver(version: &str) -> Option<((u64, u64, u64), bool)> {
        let (release, pre_release) = match version.split_once('-') {
            Some((release, pre_release)) => (release, Some(pre_release)),
            None => (version, None),
        };
        let number = |part: &str| {
            (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| part.parse::<u64>().ok())
                .flatten()
        };
        let mut parts = release.split('.');
        let parsed = (
            number(parts.next()?)?,
            number(parts.next()?)?,
            number(parts.next()?)?,
        );
        if parts.next().is_some() {
            return None;
        }
        let valid_pre_release = pre_release.is_none_or(|tag| {
            !tag.is_empty()
                && tag.split('.').all(|identifier| {
                    !identifier.is_empty()
                        && identifier
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
        });
        valid_pre_release.then_some((parsed, pre_release.is_some()))
    }

    fn exact_web_dependency_pins(web_package: &str) -> Result<(), String> {
        let manifest: serde_json::Value = serde_json::from_str(web_package)
            .map_err(|error| format!("steward-web package manifest must be JSON: {error}"))?;
        for name in EXACT_WEB_DEPENDENCIES {
            let declared: Vec<&serde_json::Value> = ["dependencies", "devDependencies"]
                .iter()
                .filter_map(|section| manifest.get(section)?.get(name))
                .collect();
            if declared.is_empty() {
                return Err(format!("steward-web must depend on {name}"));
            }
            for value in declared {
                let pinned = value.as_str().and_then(exact_semver).ok_or_else(|| {
                    format!(
                        "steward-web dependencies must stay exact-version pinned: {name} is {value}"
                    )
                })?;
                let (release, pre_release) = pinned;
                if name == "next"
                    && (release < NEXT_SECURITY_FLOOR
                        || (release == NEXT_SECURITY_FLOOR && pre_release))
                {
                    return Err(format!(
                        "steward-web must keep next at 16.4.1 or later for the #614 security fixes: next is {value}"
                    ));
                }
            }
        }
        Ok(())
    }

    fn web_manifest_with(name: &str, version: &str) -> String {
        let mut manifest = serde_json::json!({
            "name": "steward-web",
            "dependencies": { "next": "16.4.5", "react": "19.2.9" },
            "devDependencies": { "tailwindcss": "4.3.4", "@hey-api/openapi-ts": "0.99.1" }
        });
        for section in ["dependencies", "devDependencies"] {
            if let Some(dependency) = manifest[section].get_mut(name) {
                *dependency = serde_json::Value::from(version);
            }
        }
        manifest.to_string()
    }

    #[test]
    fn web_dependency_pins_accept_any_exact_version() {
        // A dependency bump keeps the pin exact; the check must not copy the versions web/package.json owns.
        for (name, version) in [
            ("next", "16.4.5"),
            ("next", "17.0.0"),
            ("next", "16.5.0-canary.3"),
            ("react", "19.3.0"),
            ("tailwindcss", "4.4.0"),
            ("@hey-api/openapi-ts", "0.100.0"),
        ] {
            assert_eq!(
                exact_web_dependency_pins(&web_manifest_with(name, version)),
                Ok(()),
                "{name} {version}"
            );
        }
    }

    #[test]
    fn web_dependency_pins_refuse_ranges_tags_and_missing_dependencies() {
        // react lives in dependencies, tailwindcss and openapi-ts in devDependencies: every section is checked.
        for name in EXACT_WEB_DEPENDENCIES {
            for version in [
                "^16.4.5",
                "~16.4.5",
                "*",
                "latest",
                "16.x",
                ">=16.4.5",
                "16.4",
                "16.4.5 || 17",
                "",
            ] {
                let result = exact_web_dependency_pins(&web_manifest_with(name, version));
                assert!(
                    result
                        .as_ref()
                        .is_err_and(|refused| refused.contains(&format!("{name} is"))),
                    "{name} {version:?} must be refused naming {name}: {result:?}"
                );
            }
        }
        let without_next = serde_json::json!({
            "dependencies": { "react": "19.2.9" },
            "devDependencies": { "tailwindcss": "4.3.4", "@hey-api/openapi-ts": "0.99.1" }
        })
        .to_string();
        assert_eq!(
            exact_web_dependency_pins(&without_next),
            Err("steward-web must depend on next".to_owned())
        );
        // An exact pin in one section doesn't hide a range in the other.
        let ranged_twice = serde_json::json!({
            "dependencies": { "next": "16.4.5", "react": "19.2.9" },
            "devDependencies": { "next": "^16", "tailwindcss": "4.3.4", "@hey-api/openapi-ts": "0.99.1" }
        })
        .to_string();
        assert!(exact_web_dependency_pins(&ranged_twice).is_err());
        assert!(
            exact_web_dependency_pins("not json")
                .is_err_and(|error| error.contains("must be JSON"))
        );
    }

    #[test]
    fn web_dependency_pins_keep_next_at_or_above_its_security_floor() {
        for version in ["16.3.6", "15.9.9", "16.4.0", "16.4.1-canary.1"] {
            let result = exact_web_dependency_pins(&web_manifest_with("next", version));
            assert!(
                result
                    .as_ref()
                    .is_err_and(|refused| refused.contains("16.4.1 or later")),
                "next {version} is below the #614 floor: {result:?}"
            );
        }
        assert_eq!(
            exact_web_dependency_pins(&web_manifest_with("next", "16.4.1")),
            Ok(())
        );
    }

    #[test]
    fn next_presentation_foundation_is_bun_pinned_nonce_safe_and_route_complete()
    -> Result<(), String> {
        let repository = root();
        let package = fs::read_to_string(repository.join("package.json"))
            .map_err(|error| format!("Bun workspace manifest is required: {error}"))?;
        let web_package = fs::read_to_string(repository.join("web/package.json"))
            .map_err(|error| format!("steward-web package manifest is required: {error}"))?;
        let bun_lock = fs::read_to_string(repository.join("bun.lock"))
            .map_err(|error| format!("Bun lockfile is required: {error}"))?;
        let proxy = fs::read_to_string(repository.join("web/src/proxy.ts"))
            .map_err(|error| format!("nonce-compatible Next proxy is required: {error}"))?;
        let layout = fs::read_to_string(repository.join("web/src/app/layout.tsx"))
            .map_err(|error| format!("dynamic Next root layout is required: {error}"))?;
        let api_config =
            fs::read_to_string(repository.join("web/openapi-ts.config.ts")).map_err(|error| {
                format!("typed API client generator configuration is required: {error}")
            })?;
        let session_provider = fs::read_to_string(
            repository.join("web/src/session/session-context.tsx"),
        )
        .map_err(|error| format!("generated-client session bootstrap is required: {error}"))?;

        for required in [
            "\"packageManager\": \"bun@1.2.21\"",
            "\"web:build\"",
            "\"web:check\"",
            "\"web:generate-api\"",
        ] {
            assert!(
                package.contains(required),
                "Bun workspace is missing {required}"
            );
        }
        exact_web_dependency_pins(&web_package)?;
        assert!(
            bun_lock.contains("\"sharp\": [\"sharp@0.35.5\""),
            "the web image must resolve sharp 0.35.5 or newer"
        );
        for required in [
            "crypto.randomUUID()",
            "script-src 'self' 'nonce-${nonce}' 'strict-dynamic'",
            "style-src 'self' 'nonce-${nonce}'",
            "connect-src 'self'",
            "frame-ancestors 'none'",
            "requestHeaders.set(\"x-nonce\", nonce)",
            "response.headers.set(\"Content-Security-Policy\"",
        ] {
            assert!(
                proxy.contains(required),
                "strict Next CSP is missing {required}"
            );
        }
        assert!(
            layout.contains("await headers()"),
            "the root layout must opt into request rendering so Next applies the CSP nonce to framework scripts"
        );
        assert!(
            api_config.contains("src/api-client") && api_config.contains("@hey-api/client-fetch"),
            "the generated typed client must target web/src/api-client and use same-origin fetch"
        );
        for required in [
            "@/api-client",
            "credentials: \"same-origin\"",
            "cache: \"no-store\"",
            "status: \"loading\"",
            "status: \"authenticated\"",
            "status: \"unauthorized\"",
            "status: \"unavailable\"",
            "status: \"error\"",
        ] {
            assert!(
                session_provider.contains(required),
                "session bootstrap must preserve the explicit state {required}"
            );
        }
        for forbidden in ["localStorage", "sessionStorage", "NEXT_PUBLIC_"] {
            assert!(
                !session_provider.contains(forbidden),
                "session bootstrap must not use browser or public environment storage: {forbidden}"
            );
        }

        for route in [
            "web/src/app/envelopes/page.tsx",
            "web/src/app/envelopes/new/page.tsx",
            "web/src/app/envelopes/[id]/page.tsx",
            "web/src/app/envelopes/[id]/runs/page.tsx",
            "web/src/app/runs/page.tsx",
            "web/src/app/runs/[id]/page.tsx",
            "web/src/app/connections/page.tsx",
            "web/src/app/settings/page.tsx",
            "web/src/app/admin/envelopes/templates/page.tsx",
            "web/src/app/admin/runs/page.tsx",
            "web/src/app/admin/approvals/page.tsx",
            "web/src/app/admin/settings/page.tsx",
            "web/src/app/health/ready/route.ts",
        ] {
            assert!(
                repository.join(route).is_file(),
                "Next presentation route is required: {route}"
            );
        }

        Ok(())
    }

    #[test]
    fn durable_task_orchestration_migration_declares_the_recovery_boundary() -> Result<(), String> {
        let migration_path = root().join("migrations/0028_durable_task_runtime_orchestration.sql");
        let migration = fs::read_to_string(&migration_path).map_err(|error| {
            format!(
                "the durable Task orchestration migration must exist at {}: {error}",
                migration_path.display()
            )
        })?;

        for required in [
            "CREATE TABLE task_runtime_operations",
            "CREATE TABLE task_execution_attempts",
            "CREATE TABLE external_effect_outbox",
            "CREATE TABLE task_orchestration_journal",
            "generation bigint",
            "runtime_create_pending",
            "runtime_observed",
            "approval_pending",
            "activation_pending",
            "cleanup_pending",
            "outcome_unknown",
            "cancel_requested",
            "runtime_absent_observed_at",
            "projections_absent_observed_at",
            "runtime_create_authorized_at",
            "task_commands_are_monotonic",
            "external_effect_outbox_transition_is_monotonic",
        ] {
            assert!(
                migration.contains(required),
                "the durable Task orchestration migration is missing {required}"
            );
        }

        Ok(())
    }

    #[test]
    fn task_orchestration_rollout_is_staged_before_the_new_owner_starts() -> Result<(), String> {
        let chart = fs::read_to_string(root().join("charts/steward/templates/all.yaml"))
            .map_err(|error| format!("Steward chart is required: {error}"))?;
        let controller = fs::read_to_string(root().join("bins/steward-controller/src/main.rs"))
            .map_err(|error| format!("controller binary is required: {error}"))?;
        let apiserver = fs::read_to_string(root().join("bins/steward-apiserver/src/main.rs"))
            .map_err(|error| format!("apiserver binary is required: {error}"))?;

        assert!(
            chart.matches("STEWARD_TASK_ORCHESTRATION_MODE").count() >= 2
                && controller.contains("task_orchestration_mode")
                && apiserver.contains("task_orchestration_mode"),
            "the initial rollout must put both Task writers behind one explicit staged mode"
        );
        Ok(())
    }

    #[test]
    fn active_task_operations_revalidate_authority_before_runtime_observation() -> Result<(), String>
    {
        let controller = fs::read_to_string(root().join("crates/steward-controller/src/lib.rs"))
            .map_err(|error| format!("controller source is required: {error}"))?;
        assert!(
            controller.contains("revalidate_active_task_authority"),
            "an active Task must revalidate authority even when execution has not been requested"
        );
        Ok(())
    }

    #[test]
    fn retryable_attempt_observation_errors_are_not_terminalized() -> Result<(), String> {
        let controller = fs::read_to_string(root().join("crates/steward-controller/src/lib.rs"))
            .map_err(|error| format!("controller source is required: {error}"))?;
        assert!(
            controller.contains(".map_err(TaskControllerError::Sandbox)?"),
            "a retryable sandbox observation failure must preserve the current attempt state"
        );
        Ok(())
    }

    #[test]
    fn openshell_attempt_markers_prove_running_process_liveness() -> Result<(), String> {
        let adapter = fs::read_to_string(root().join("adapters/openshell/src/lib.rs"))
            .map_err(|error| format!("OpenShell adapter source is required: {error}"))?;
        assert!(
            adapter.contains("pid-start")
                && adapter.contains("kill -0")
                && adapter.contains("heartbeat")
                && adapter.contains("now - heartbeat"),
            "claimed/running attempt markers must carry a cross-exec heartbeat lease and expire without liveness proof"
        );
        Ok(())
    }

    #[test]
    fn absent_cancelled_attempts_expire_into_a_terminal_observation() -> Result<(), String> {
        let controller = fs::read_to_string(root().join("crates/steward-controller/src/lib.rs"))
            .map_err(|error| format!("controller source is required: {error}"))?;
        assert!(
            controller.contains("terminalize_expired_attempt_observation"),
            "cancellation must resolve an absent post-start attempt after its observation deadline"
        );
        Ok(())
    }

    #[test]
    fn cleanup_retires_task_approval_authority_before_finalization() -> Result<(), String> {
        let store = fs::read_to_string(root().join("crates/steward-store/src/lib.rs"))
            .map_err(|error| format!("store source is required: {error}"))?;
        let controller = fs::read_to_string(root().join("crates/steward-controller/src/lib.rs"))
            .map_err(|error| format!("controller source is required: {error}"))?;
        assert!(
            store.contains("retire_task_authority_for_cleanup")
                && !controller.contains("owned_projections_absent: true"),
            "cleanup must revoke grants and retire pending approval delivery before recording projection absence"
        );
        Ok(())
    }

    #[test]
    fn task_codex_provider_profiles_cover_supported_linux_architectures() -> Result<(), String> {
        let arm64_binary = "/usr/lib/node_modules/@openai/codex/node_modules/@openai/codex-linux-arm64/vendor/aarch64-unknown-linux-musl/bin/codex";
        let amd64_binary = "/usr/lib/node_modules/@openai/codex/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex";
        for profile_path in [
            "config/task/tool-provider-profile.yaml",
            "config/task/inference-provider-profile.yaml",
        ] {
            let profile = fs::read_to_string(root().join(profile_path)).map_err(|error| {
                format!("Codex provider profile {profile_path} is required: {error}")
            })?;
            for required_binary in [arm64_binary, amd64_binary] {
                assert!(
                    profile.contains(required_binary),
                    "Codex provider profile {profile_path} must authorize {required_binary}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn codex_reference_runtime_is_a_released_artifact() -> Result<(), String> {
        let container = fs::read_to_string(root().join("build/codex-reference.Dockerfile"))
            .map_err(|error| format!("Codex reference runtime build is required: {error}"))?;
        let vulnerability_exceptions =
            fs::read_to_string(root().join("security/codex-reference-runtime.openvex.json"))
                .map_err(|error| format!("Codex reference runtime VEX is required: {error}"))?;
        let vulnerability_exceptions: serde_json::Value =
            serde_json::from_str(&vulnerability_exceptions)
                .map_err(|error| format!("Codex reference runtime VEX must be JSON: {error}"))?;
        let workflow = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("release workflow is required: {error}"))?;
        let ci_workflow = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("CI workflow is required: {error}"))?;
        let documentation =
            fs::read_to_string(root().join("docs/installation/codex-reference-runtime.md"))
                .map_err(|error| {
                    format!("Codex reference runtime documentation is required: {error}")
                })?;
        let readme = fs::read_to_string(root().join("README.md"))
            .map_err(|error| format!("public README is required: {error}"))?;

        for required in [
            "ghcr.io/nvidia/openshell-community/sandboxes/base@sha256:",
            "@openai/codex@0.140.0",
            "codex-cli 0.140.0",
            "tar@7.5.22",
            "/usr/lib/node_modules/npm/node_modules/tar/package.json",
            "node --print 'require(\"/usr/lib/node_modules/tar/package.json\").version'",
            "node --print 'require(\"/usr/lib/node_modules/npm/node_modules/tar/package.json\").version'",
        ] {
            assert!(
                container.contains(required),
                "Codex reference runtime must pin {required}"
            );
        }
        for forbidden in [
            "LINUX_LIBC_DEV_VERSION",
            "linux-libc-dev_${",
            "/tmp/linux-libc-dev.deb",
        ] {
            assert!(
                !container.contains(forbidden),
                "Codex reference runtime must not download or install kernel headers: {forbidden}"
            );
        }
        assert!(
            container.contains("apt-get purge --yes --auto-remove linux-libc-dev"),
            "Codex reference runtime must remove kernel headers inherited from its base image"
        );
        for required in [
            "--entrypoint /usr/bin/dpkg steward-codex-runtime:release-validation -l linux-libc-dev",
            "grep -Eq '^ii[[:space:]]+linux-libc-dev[[:space:]]'",
            "exit-code: \"1\"",
            "severity: CRITICAL",
        ] {
            assert!(
                ci_workflow.contains(required),
                "Codex reference runtime CI must retain {required}"
            );
        }
        let statements = vulnerability_exceptions["statements"]
            .as_array()
            .ok_or_else(|| "Codex reference runtime VEX statements are required".to_string())?;
        let expected_vulnerabilities = ["CVE-2026-63825", "CVE-2026-64523", "CVE-2026-68426"];
        assert_eq!(
            statements.len(),
            expected_vulnerabilities.len(),
            "Codex reference runtime VEX must cover only the reviewed non-applicable findings"
        );
        for (statement, vulnerability) in statements.iter().zip(expected_vulnerabilities) {
            assert_eq!(statement["vulnerability"]["name"], vulnerability);
            assert_eq!(statement["status"], "not_affected");
            assert_eq!(statement["justification"], "vulnerable_code_not_present");
            assert_eq!(
                statement["products"][0]["@id"],
                "pkg:deb/ubuntu/linux-libc-dev@6.8.0-147.147?arch=amd64&distro=ubuntu-24.04"
            );
            assert_eq!(statement["products"].as_array().map(Vec::len), Some(1));
            assert!(
                statement["impact_statement"]
                    .as_str()
                    .is_some_and(|impact| impact.contains("Review by 2026-11-17")),
                "each exception must carry its explicit review date"
            );
        }
        assert!(
            !vulnerability_exceptions.to_string().contains('*'),
            "Codex reference runtime VEX must not contain wildcard exceptions"
        );
        for required in [
            "publish-codex-reference-runtime:",
            "build/codex-reference.Dockerfile",
            "provenance: mode=max",
            "sbom: true",
            "trivy-config: security/codex-reference-runtime.trivy.yaml",
            "release-codex-reference-runtime",
            "codex-reference-runtime.digest",
            "referenceRuntimes:",
            "agentRef: \"codex@0.140.0\"",
            "platform: \"linux/amd64\"",
        ] {
            assert!(
                workflow.contains(required),
                "release workflow must include {required}"
            );
        }
        for required in [
            "codex@0.140.0",
            "docker buildx imagetools create",
            "build/codex-reference.Dockerfile",
        ] {
            assert!(
                documentation.contains(required),
                "Codex reference runtime documentation must include {required}"
            );
        }
        assert!(
            readme.contains("docs/installation/codex-reference-runtime.md"),
            "public README must link the Codex reference runtime guide"
        );
        Ok(())
    }

    #[test]
    fn codex_reference_runtime_includes_supported_read_tools() -> Result<(), String> {
        let container = fs::read_to_string(root().join("build/codex-reference.Dockerfile"))
            .map_err(|error| format!("Codex reference runtime build is required: {error}"))?;
        let documentation =
            fs::read_to_string(root().join("docs/installation/codex-reference-runtime.md"))
                .map_err(|error| {
                    format!("Codex reference runtime documentation is required: {error}")
                })?;
        let workflow = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("CI workflow is required: {error}"))?;
        let governed_probe = fs::read_to_string(
            root().join("scripts/codex-reference-runtime-e2e.sh"),
        )
        .map_err(|error| format!("Codex reference runtime governed probe is required: {error}"))?;

        for required in [
            "RIPGREP_VERSION=14.1.0-1",
            "RIPGREP_SHA256=c5ae63c7bee915b1cfc9f0bd07c55b4ce7f2bcd1133cba4da56719aac26101a4",
            "JQ_VERSION=1.7.1-3ubuntu0.24.04.3",
            "JQ_SHA256=da7ab71a9a6f83fa43578bc73cb04c215c5d505cdd49e3a50d488d439d7cafbf",
            "LIBJQ_VERSION=1.7.1-3ubuntu0.24.04.3",
            "LIBJQ_SHA256=57b6846719ac84caf7b3949f98d0f9177bba5eb7c13d23d13cdb301efbd4eeff",
            "LIBONIG_VERSION=6.9.9-1build1",
            "LIBONIG_SHA256=605f42287d2bcb6c84f5a02377c7cd777090c5e857259a4030a571989f19dde2",
            "FD_FIND_VERSION=9.0.0-1",
            "FD_FIND_SHA256=2f4f1bf881e3e967f7ef3da0b757638f4b0db5227f21b2ac0aaa89ae76e6672d",
            "TREE_VERSION=2.1.1-2ubuntu3.24.04.2",
            "TREE_SHA256=56edc302c11b1d35975ded0a38d52e98e82280b12a7a1c7a1b03e4772061731e",
            "https://mirrors.edge.kernel.org/ubuntu/pool/universe/r/rust-ripgrep/ripgrep_${RIPGREP_VERSION}_amd64.deb",
            "https://mirrors.edge.kernel.org/ubuntu/pool/main/j/jq/jq_${JQ_VERSION}_amd64.deb",
            "https://mirrors.edge.kernel.org/ubuntu/pool/main/j/jq/libjq1_${LIBJQ_VERSION}_amd64.deb",
            "https://mirrors.edge.kernel.org/ubuntu/pool/main/libo/libonig/libonig5_${LIBONIG_VERSION}_amd64.deb",
            "https://mirrors.edge.kernel.org/ubuntu/pool/universe/r/rust-fd-find/fd-find_${FD_FIND_VERSION}_amd64.deb",
            "https://mirrors.edge.kernel.org/ubuntu/pool/universe/t/tree/tree_${TREE_VERSION}_amd64.deb",
            "sha256sum --check --strict",
            "dpkg --install",
            "ln -s /usr/bin/fdfind /usr/local/bin/fd",
            "rg --version",
            "jq --version",
            "fd --version",
            "tree --version",
        ] {
            assert!(
                container.contains(required),
                "Codex reference runtime must install and verify {required}"
            );
        }
        for required in ["`rg`", "`jq`", "`fd`", "`tree`"] {
            assert!(
                documentation.contains(required),
                "Codex reference runtime documentation must list {required}"
            );
        }
        assert!(
            workflow.contains("bash scripts/codex-reference-runtime-e2e.sh"),
            "Codex reference runtime CI must run the governed sandbox probe"
        );
        for required in ["rg", "jq", "fd", "tree"] {
            assert!(
                governed_probe.contains(&format!("{required} --version")),
                "governed sandbox probe must execute {required} --version"
            );
        }
        let workspace = governed_probe
            .lines()
            .find_map(|line| line.strip_prefix("workspace=\"")?.strip_suffix('"'))
            .ok_or_else(|| "governed sandbox probe must declare its workspace".to_owned())?;
        assert!(
            workspace.len() <= 19,
            "governed sandbox probe workspace must fit OpenShell's 19-character limit"
        );
        Ok(())
    }

    #[test]
    fn reference_runtimes_pin_fixed_uv_release() -> Result<(), String> {
        let runtimes = [
            (
                "Codex",
                "build/codex-reference.Dockerfile",
                "docs/installation/codex-reference-runtime.md",
            ),
            (
                "Claude Code",
                "build/claude-code-reference.Dockerfile",
                "docs/installation/claude-code-reference-runtime.md",
            ),
        ];

        for (name, container_path, documentation_path) in runtimes {
            let container = fs::read_to_string(root().join(container_path))
                .map_err(|error| format!("{name} reference runtime build is required: {error}"))?;
            let documentation =
                fs::read_to_string(root().join(documentation_path)).map_err(|error| {
                    format!("{name} reference runtime documentation is required: {error}")
                })?;

            for required in [
                "UV_VERSION=0.11.15",
                "UV_SHA256=b03e572f010bea94a4a52d42671ba72981e12894f71576181a1d26ff68546da7",
                "https://github.com/astral-sh/uv/releases/download/${UV_VERSION}/uv-x86_64-unknown-linux-gnu.tar.gz",
                "sha256sum --check --strict",
                "/usr/local/bin/uv",
                "/usr/local/bin/uvx",
                "test \"$(uv --version | cut -d ' ' -f 1-2)\" = \"uv ${UV_VERSION}\"",
                "test \"$(uvx --version | cut -d ' ' -f 1-2)\" = \"uvx ${UV_VERSION}\"",
            ] {
                assert!(
                    container.contains(required),
                    "{name} reference runtime must install and verify {required}"
                );
            }
            assert!(
                documentation.contains("| `uv` | 0.11.15 |"),
                "{name} reference runtime documentation must list the pinned uv release"
            );
        }

        Ok(())
    }

    #[test]
    fn claude_code_reference_runtime_is_fail_closed_and_released() -> Result<(), String> {
        let container = fs::read_to_string(root().join("build/claude-code-reference.Dockerfile"))
            .map_err(|error| {
            format!("Claude Code reference runtime build is required: {error}")
        })?;
        let dockerignore = fs::read_to_string(root().join(".dockerignore"))
            .map_err(|error| format!("Docker build context policy is required: {error}"))?;
        let launcher = fs::read_to_string(root().join("build/claude-code-launcher.sh"))
            .map_err(|error| format!("Claude Code fail-closed launcher is required: {error}"))?;
        let image_state_checker =
            fs::read_to_string(root().join("build/claude-code-image-state-check.sh"))
                .map_err(|error| format!("Claude Code image-state checker is required: {error}"))?;
        let refusal_tests = fs::read_to_string(root().join("scripts/test-claude-code-launcher.sh"))
            .map_err(|error| format!("Claude Code refusal tests are required: {error}"))?;
        let governed_probe =
            fs::read_to_string(root().join("scripts/claude-code-reference-runtime-e2e.sh"))
                .map_err(|error| {
                    format!("Claude Code governed runtime probe is required: {error}")
                })?;
        let ci_workflow = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("CI workflow is required: {error}"))?;
        let release_workflow = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("release workflow is required: {error}"))?;
        let classifier = fs::read_to_string(root().join("scripts/ci-change-class.sh"))
            .map_err(|error| format!("CI classifier is required: {error}"))?;
        let trivy =
            fs::read_to_string(root().join("security/claude-code-reference-runtime.trivy.yaml"))
                .map_err(|error| format!("Claude Code runtime scan policy is required: {error}"))?;
        let documentation = fs::read_to_string(
            root().join("docs/installation/claude-code-reference-runtime.md"),
        )
        .map_err(|error| format!("Claude Code runtime documentation is required: {error}"))?;
        let readme = fs::read_to_string(root().join("README.md"))
            .map_err(|error| format!("public README is required: {error}"))?;
        let changelog = fs::read_to_string(root().join("CHANGELOG.md"))
            .map_err(|error| format!("changelog is required: {error}"))?;

        for required in [
            "ghcr.io/nvidia/openshell-community/sandboxes/base@sha256:aeef1c63f00e2913ea002ccb3aaf925f338b5c5d70e63576f0d95c16a138044e",
            "@anthropic-ai/claude-code@2.1.222",
            "2.1.222 (Claude Code)",
            "tar@7.5.22",
            "/usr/lib/node_modules/npm/node_modules/tar/package.json",
            "node --print 'require(\"/usr/lib/node_modules/tar/package.json\").version'",
            "node --print 'require(\"/usr/lib/node_modules/npm/node_modules/tar/package.json\").version'",
            "RIPGREP_SHA256=c5ae63c7bee915b1cfc9f0bd07c55b4ce7f2bcd1133cba4da56719aac26101a4",
            "JQ_SHA256=da7ab71a9a6f83fa43578bc73cb04c215c5d505cdd49e3a50d488d439d7cafbf",
            "FD_FIND_SHA256=2f4f1bf881e3e967f7ef3da0b757638f4b0db5227f21b2ac0aaa89ae76e6672d",
            "TREE_SHA256=56edc302c11b1d35975ded0a38d52e98e82280b12a7a1c7a1b03e4772061731e",
            "sha256sum --check --strict",
            "COPY --chmod=0755 build/claude-code-launcher.sh /usr/local/bin/claude",
            "build/claude-code-image-state-check.sh",
            "USER sandbox",
            "/usr/local/libexec/steward/claude-code-image-state-check \"$HOME\" /etc/claude-code/managed-settings.json",
        ] {
            assert!(
                container.contains(required),
                "Claude Code reference runtime must retain {required}"
            );
        }
        for required in [
            ".claude.json",
            ".claude/.credentials.json",
            ".credentials.json",
            ".config/claude",
            "settings*.json",
            "apiKeyHelper",
            "ANTHROPIC_AUTH_TOKEN",
            "AWS_ACCESS_KEY_ID",
            "sk-ant-",
            "settings_status",
            "credential_status",
        ] {
            assert!(
                image_state_checker.contains(required),
                "Claude Code image-state checker must retain {required}"
            );
        }
        assert!(
            !image_state_checker.lines().any(|line| {
                let line = line.trim_start();
                line.starts_with("! find") || line.starts_with("! grep")
            }),
            "Claude Code image-state checks must not use set-e-immune negated commands"
        );
        for fixture in [
            "clean-skills",
            "api-key-helper",
            "settings-env-credential",
            "credential-shaped-string",
            "credentials-file",
            "managed-settings",
        ] {
            assert!(
                refusal_tests.contains(fixture),
                "Claude Code image-state tests must cover {fixture}"
            );
        }
        for forbidden in [
            "ENV ANTHROPIC_API_KEY",
            "ENV ANTHROPIC_AUTH_TOKEN",
            "COPY .credentials.json",
            "ADD .credentials.json",
            "COPY .claude.json",
            "ADD .claude.json",
        ] {
            assert!(
                !container.contains(forbidden),
                "Claude Code reference image must not persist {forbidden}"
            );
        }
        assert!(
            dockerignore
                .lines()
                .any(|line| line == "!build/claude-code-launcher.sh"),
            "the Docker build context must include the Claude Code launcher"
        );
        assert!(
            dockerignore
                .lines()
                .any(|line| line == "!build/claude-code-image-state-check.sh"),
            "the Docker build context must include the Claude Code image-state checker"
        );

        for required in [
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
            "openshell-token-grant-placeholder",
            "DISABLE_AUTOUPDATER",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "exit 125",
            "exec /usr/bin/claude",
        ] {
            assert!(
                launcher.contains(required),
                "Claude Code launcher must enforce {required}"
            );
        }
        assert!(
            !launcher.contains("${DISABLE_UPDATES-}"),
            "Claude Code launcher must not rely on the unused legacy update flag"
        );

        for required in [
            "check_refusal missing-base-url",
            "check_refusal missing-placeholder",
            "check_refusal wrong-placeholder",
            "check_refusal updates-enabled",
            "check_refusal nonessential-traffic-enabled",
            "check_refusal alternate-auth",
            "test \\\"\\$(id -u)\\\" -ne 0",
            "/usr/local/libexec/steward/claude-code-image-state-check \\\"\\$HOME\\\" /etc/claude-code/managed-settings.json",
            "rg --version",
            "jq --version",
            "fd --version",
            "tree --version",
        ] {
            assert!(
                governed_probe.contains(required),
                "Claude Code governed probe must retain {required}"
            );
        }

        for required in [
            "claude-code-reference-runtime:",
            "release / Claude Code reference runtime",
            "build/claude-code-reference.Dockerfile",
            "bash scripts/claude-code-reference-runtime-e2e.sh",
            "security/claude-code-reference-runtime.trivy.yaml",
            "CLAUDE_CODE_REFERENCE_RUNTIME: ${{ needs.claude-code-reference-runtime.result }}",
            "claude-code-reference-runtime=${CLAUDE_CODE_REFERENCE_RUNTIME}",
        ] {
            assert!(
                ci_workflow.contains(required),
                "Claude Code runtime CI must retain {required}"
            );
        }
        assert!(
            classifier.contains("claude-code-reference-runtime    run   skip  skip"),
            "the fail-safe classifier must require the Claude Code runtime lane for full changes"
        );
        assert!(trivy.contains("vulnerability:"));

        for required in [
            "publish-claude-code-reference-runtime:",
            "ghcr.io/${{ github.repository_owner }}/steward-claude-code-runtime:2.1.222-steward-${{ steps.version.outputs.version }}",
            "provenance: mode=max",
            "sbom: true",
            "claude-code-reference-runtime.digest",
            "release-claude-code-reference-runtime",
            "claudeCode:",
            "agentRef: \"claude-code@2.1.222\"",
            "platform: \"linux/amd64\"",
        ] {
            assert!(
                release_workflow.contains(required),
                "release workflow must retain {required}"
            );
        }

        for required in [
            "claude-code@2.1.222",
            "claude-code-v1",
            "openshell-token-grant-placeholder",
            "referenceRuntimes.claudeCode",
            "docker buildx imagetools create",
        ] {
            assert!(
                documentation.contains(required),
                "Claude Code runtime documentation must include {required}"
            );
        }
        assert!(
            readme.contains("docs/installation/claude-code-reference-runtime.md"),
            "public README must link the Claude Code runtime guide"
        );
        assert!(
            changelog.contains("Claude Code reference runtime"),
            "the Unreleased changelog must name the Claude Code reference runtime"
        );
        Ok(())
    }

    #[test]
    fn production_execution_binding_code_contains_no_deployment_agent_values() -> Result<(), String>
    {
        let production_sources = [
            "crates/steward-types/src/lib.rs",
            "crates/steward-apiserver/src/execution_bindings.rs",
            "crates/steward-apiserver/src/tasks.rs",
            "crates/steward-apiserver/src/workflows.rs",
            "adapters/openshell/src/lib.rs",
            "bins/steward-apiserver/src/main.rs",
        ];
        let forbidden = [
            "SUPPORTED_WORKFLOW_AGENT",
            "codex@0.140.0",
            "codex-cli 0.140.0",
            "steward-runtime-providers@1.3.0",
            "steward-mcp-gw-v1-3-0",
            "steward-litellm-v1-3-0",
            "@openai/codex-linux-",
        ];
        for path in production_sources {
            let source = fs::read_to_string(root().join(path))
                .map_err(|error| format!("read production source {path}: {error}"))?;
            for value in forbidden {
                assert!(
                    !source.contains(value),
                    "production source {path} embeds deployment-owned value {value}"
                );
            }
        }

        let core_task_sources = [
            "crates/steward-apiserver/src/execution_bindings.rs",
            "crates/steward-apiserver/src/tasks.rs",
        ];
        let adapter_owned_values = [
            "codex",
            "CODEX_HOME",
            "litellm-litellm",
            "STEWARD_MCP_GW_BEARER_TOKEN",
            "openshell-token-grant-placeholder",
        ];
        for path in core_task_sources {
            let source = fs::read_to_string(root().join(path))
                .map_err(|error| format!("read core Task source {path}: {error}"))?;
            for value in adapter_owned_values {
                assert!(
                    !source.contains(value),
                    "core Task source {path} embeds adapter-owned value {value}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn released_provider_profile_bundle_1_0_0_remains_immutable() -> Result<(), String> {
        for (released_path, expected_sha256) in [
            (
                "config/provider-profile-bundle/v1/README.md",
                "a583d69ae143cc1499dc9d25e6addc29a8a95643cd305c3b7b267520e2213849",
            ),
            (
                "config/provider-profile-bundle/v1/bundle.json",
                "5b1abc27b1ce69da6ad3dc406973ab95c1ea0fe861e00f85af5b3df8ed95401d",
            ),
            (
                "config/provider-profile-bundle/v1/profiles/steward-litellm.json",
                "f9061708ee8b0f9f7bf2e821f7739444e93405a0759293e308198e64198d9b11",
            ),
            (
                "config/provider-profile-bundle/v1/profiles/steward-mcp-gw.json",
                "6b56705eecf7bb06fce0f779bd571334fa9aa0c06d812eecad28f4db4223449f",
            ),
        ] {
            let output = checked_command("sha256sum")?
                .arg(root().join(released_path))
                .output()
                .map_err(|error| {
                    format!("sha256sum is required to verify {released_path}: {error}")
                })?;
            if !output.status.success() {
                return Err(format!(
                    "sha256sum failed for released provider-profile file {released_path}: {}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            let actual_sha256 = String::from_utf8(output.stdout)
                .map_err(|error| format!("sha256sum output for {released_path} is UTF-8: {error}"))?
                .split_whitespace()
                .next()
                .ok_or_else(|| format!("sha256sum returned no digest for {released_path}"))?
                .to_owned();
            assert_eq!(
                actual_sha256, expected_sha256,
                "released steward-runtime-providers@1.0.0 file {released_path} must remain byte-for-byte immutable"
            );
        }
        Ok(())
    }

    #[test]
    fn released_provider_profile_bundle_1_1_0_remains_immutable() -> Result<(), String> {
        for (released_path, expected_sha256) in [
            (
                "config/provider-profile-bundle/v1.1.0/README.md",
                "0fad547a4d77bfaca6e2497dc990dad00e4465da4aef0b8e16b0b4891b2def04",
            ),
            (
                "config/provider-profile-bundle/v1.1.0/bundle.json",
                "ced8f21b81737c7ed411fdc5f985d11e30b5513effd58a5ae7187d0d32268dfb",
            ),
            (
                "config/provider-profile-bundle/v1.1.0/profiles/steward-litellm.json",
                "575c361f126601e1882f3634a1193ca731810f9b512ad0e305990cf7f91d577b",
            ),
            (
                "config/provider-profile-bundle/v1.1.0/profiles/steward-mcp-gw.json",
                "b2f5883be97fa4ede9e32260c487c1eb4cf0ea3ad94d6f9a6b9450da4f6eb6c1",
            ),
        ] {
            let output = checked_command("sha256sum")?
                .arg(root().join(released_path))
                .output()
                .map_err(|error| {
                    format!("sha256sum is required to verify {released_path}: {error}")
                })?;
            if !output.status.success() {
                return Err(format!(
                    "sha256sum failed for released provider-profile file {released_path}: {}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            let actual_sha256 = String::from_utf8(output.stdout)
                .map_err(|error| format!("sha256sum output for {released_path} is UTF-8: {error}"))?
                .split_whitespace()
                .next()
                .ok_or_else(|| format!("sha256sum returned no digest for {released_path}"))?
                .to_owned();
            assert_eq!(
                actual_sha256, expected_sha256,
                "released steward-runtime-providers@1.1.0 file {released_path} must remain byte-for-byte immutable"
            );
        }
        Ok(())
    }

    #[test]
    fn provider_profile_inputs_select_their_exact_immutable_bundle() -> Result<(), String> {
        for (version, expected_suffix) in [
            ("1.0.0", "/v1"),
            ("1.1.0", "/v1.1.0"),
            ("1.2.0", "/v1.2.0"),
            ("1.2.1", "/v1.2.1"),
            ("1.2.2", "/v1.2.2"),
            ("1.3.0", "/v1.3.0"),
        ] {
            let inputs = serde_json::json!({
                "bundle": {"id": "steward-runtime-providers", "version": version}
            });
            let directory = provider_profile_bundle_directory_for_inputs(&inputs.to_string())?;
            assert!(
                directory.to_string_lossy().ends_with(expected_suffix),
                "provider profile inputs for {version} must select {expected_suffix}, got {}",
                directory.display()
            );
        }
        let unsupported = serde_json::json!({
            "bundle": {"id": "steward-runtime-providers", "version": "1.3.1"}
        });
        let result = provider_profile_bundle_directory_for_inputs(&unsupported.to_string());
        assert!(
            matches!(result, Err(ref error) if error.contains("unsupported") && error.contains("1.3.1")),
            "unknown bundle identities must fail closed: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn release_candidates_fail_closed_on_critical_component_images() -> Result<(), String> {
        let workflow = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let codex_candidate = workflow
            .split("  codex-reference-runtime:")
            .nth(1)
            .and_then(|jobs| jobs.split("\n  release-candidate:").next())
            .ok_or_else(|| "isolated Codex reference runtime CI job is required".to_owned())?;
        let release_candidate = workflow
            .split("  release-candidate:")
            .nth(1)
            .and_then(|jobs| jobs.split("\n  pinned:").next())
            .ok_or_else(|| "release-candidate CI job is required".to_owned())?;

        for component in [
            "apiserver",
            "controller",
            "mint",
            "trigger-receiver",
            "bridge",
            "web",
        ] {
            assert!(
                release_candidate.contains(&format!(
                    "image-ref: steward-{component}:release-validation"
                )),
                "release-candidate CI must scan the {component} production image"
            );
        }
        for required in [
            "docker build --platform linux/amd64 --file build/codex-reference.Dockerfile --tag steward-codex-runtime:release-validation .",
            "image-ref: steward-codex-runtime:release-validation",
            "trivy-config: security/codex-reference-runtime.trivy.yaml",
        ] {
            assert!(
                codex_candidate.contains(required),
                "isolated Codex reference runtime CI must validate with {required}"
            );
        }
        assert_eq!(
            release_candidate
                .matches("aquasecurity/trivy-action@a9c7b0f06e461e9d4b4d1711f154ee024b8d7ab8")
                .count(),
            7,
            "release-candidate CI must use the pinned Trivy action for every Steward component image and the chart"
        );
        assert_eq!(
            release_candidate.matches("exit-code: \"1\"").count(),
            7,
            "every release-candidate image and chart scan must fail closed"
        );
        assert_eq!(
            release_candidate.matches("severity: CRITICAL").count(),
            7,
            "every release-candidate image and chart scan must enforce CRITICAL findings"
        );
        assert!(
            workflow.contains("      - codex-reference-runtime"),
            "the pinned aggregate must require the isolated Codex runtime lane"
        );
        assert!(
            workflow
                .contains("CODEX_REFERENCE_RUNTIME: ${{ needs.codex-reference-runtime.result }}"),
            "the pinned aggregate must inspect the isolated Codex runtime result"
        );

        Ok(())
    }

    #[test]
    fn openshell_adapter_does_not_select_a_public_sandbox_image() -> Result<(), String> {
        let source = fs::read_to_string(root().join("adapters/openshell/src/lib.rs"))
            .map_err(|error| format!("OpenShell adapter source is required: {error}"))?;
        let contract =
            fs::read_to_string(root().join("adapters/openshell/examples/workspace_contract.rs"))
                .map_err(|error| {
                    format!("OpenShell adapter contract example is required: {error}")
                })?;

        for adapter in [source, contract] {
            assert!(
                !adapter.contains("ghcr.io/nvidia/openshell-community/sandboxes/"),
                "the Steward adapter must leave sandbox image selection to the configured OpenShell gateway"
            );
        }

        Ok(())
    }

    #[test]
    fn openshell_chart_requires_verified_authenticated_gateway_transport() -> Result<(), String> {
        let chart = root().join("charts/steward");
        let values = fs::read_to_string(chart.join("values.yaml"))
            .map_err(|error| format!("published Steward chart values are required: {error}"))?;
        let schema = fs::read_to_string(chart.join("values.schema.json"))
            .map_err(|error| format!("published Steward values schema is required: {error}"))?;
        let templates = fs::read_to_string(chart.join("templates/all.yaml")).map_err(|error| {
            format!("published Steward Kubernetes templates are required: {error}")
        })?;

        for required in [
            "openshellEndpoint",
            "openshellServerName",
            "openshellRuntimeClassName",
            "openshellTaskLogMode",
            "workloadExchangeEndpoint",
            "workloadExchangeServerName",
            "workloadExchangeTrust",
            "openshellClient",
            "caCertificate",
            "clientCertificate",
            "clientPrivateKey",
        ] {
            assert!(
                values.contains(required),
                "chart values must expose the required OpenShell setting or Secret reference {required}"
            );
            assert!(
                schema.contains(required),
                "the values schema must require the OpenShell setting or Secret reference {required}"
            );
        }
        for forbidden in ["bearerToken", "clientBearerToken"] {
            assert!(
                !values.contains(forbidden) && !schema.contains(forbidden),
                "the OpenShell client Secret contract must not contain workload token setting {forbidden}"
            );
        }
        assert!(
            !schema.contains("\"const\": \"sandbox-vm\"")
                && schema.contains("openshellRuntimeClassName"),
            "the chart schema must accept valid Kubernetes RuntimeClass names without encoding a Kata-only contract"
        );
        for environment_variable in [
            "STEWARD_OPENSHELL_CA_CERTIFICATE_FILE",
            "STEWARD_OPENSHELL_CLIENT_CERTIFICATE_FILE",
            "STEWARD_OPENSHELL_CLIENT_PRIVATE_KEY_FILE",
            "STEWARD_WORKLOAD_EXCHANGE_ENDPOINT",
            "STEWARD_WORKLOAD_EXCHANGE_SERVER_NAME",
            "STEWARD_WORKLOAD_EXCHANGE_CA_CERTIFICATE_FILE",
            "STEWARD_WORKLOAD_SOURCE_CREDENTIAL_FILE",
            "STEWARD_OPENSHELL_SERVER_NAME",
            "STEWARD_OPENSHELL_RUNTIME_CLASS_NAME",
            "STEWARD_OPENSHELL_TASK_LOG_MODE",
        ] {
            assert!(
                templates.contains(environment_variable),
                "the controller deployment must receive {environment_variable}"
            );
        }
        assert!(
            !values.contains("openshellEndpoint: http://"),
            "the published chart must not default OpenShell transport to plaintext gRPC"
        );
        assert!(
            values.contains("openshell: 8080"),
            "the default NetworkPolicy must permit the OpenShell v0.0.98 gateway TLS service port"
        );
        for projected_token_contract in [
            "serviceAccountToken:",
            "audience: apelogic-workload-exchange",
            "expirationSeconds: 600",
            "mountPath: /var/run/secrets/steward/workload",
            "value: /var/run/secrets/steward/workload/source-token",
        ] {
            assert!(
                templates.contains(projected_token_contract),
                "the controller must consume the rotating OpenShell workload token contract {projected_token_contract}"
            );
        }
        assert_eq!(
            templates.matches("path: source-token").count(),
            1,
            "only the controller workload projection may provide a source-token credential"
        );
        for governed_connection_contract in [
            "STEWARD_CONNECTIONS_BRIDGE_ARTIFACT_TRUST_MODE",
            "STEWARD_CONNECTIONS_BRIDGE_IMAGE",
            "STEWARD_CONNECTIONS_MCP_GW_ORIGIN",
            "STEWARD_CONNECTIONS_MCP_GW_PROVIDER_ORIGINS",
            "STEWARD_CONNECTIONS_MCP_GW_VERSION",
            "STEWARD_CONNECTIONS_RUNTIME_NAMESPACE",
            "connections-bridge-attestation",
        ] {
            assert!(
                templates.contains(governed_connection_contract),
                "the governed Connections path must render {governed_connection_contract}"
            );
        }
        assert!(
            !templates.contains("STEWARD_OPENSHELL_BEARER_TOKEN_FILE")
                && !templates.contains("audience: openshell-api"),
            "the chart must never send a raw Kubernetes service-account token to OpenShell"
        );
        assert!(
            !values.contains("workloadExchangeRoles")
                && !values.contains("workloadExchangeAlgorithm"),
            "the caller must not select exchange roles or a signing algorithm"
        );

        Ok(())
    }

    #[test]
    fn openshell_task_process_logging_contract_is_explicit() -> Result<(), String> {
        let controller = fs::read_to_string(root().join("bins/steward-controller/src/main.rs"))
            .map_err(|error| format!("Steward controller source is required: {error}"))?;
        let adapter = fs::read_to_string(root().join("adapters/openshell/src/lib.rs"))
            .map_err(|error| format!("OpenShell adapter source is required: {error}"))?;
        let values = fs::read_to_string(root().join("charts/steward/values.yaml"))
            .map_err(|error| format!("Steward chart values are required: {error}"))?;
        let schema = fs::read_to_string(root().join("charts/steward/values.schema.json"))
            .map_err(|error| format!("Steward values schema is required: {error}"))?;
        let templates = fs::read_to_string(root().join("charts/steward/templates/all.yaml"))
            .map_err(|error| format!("Steward chart templates are required: {error}"))?;
        let chart_readme = fs::read_to_string(root().join("charts/steward/README.md"))
            .map_err(|error| format!("Steward chart README is required: {error}"))?;

        assert!(
            controller.contains("STEWARD_OPENSHELL_TASK_LOG_MODE"),
            "the controller must parse STEWARD_OPENSHELL_TASK_LOG_MODE at startup"
        );
        assert!(
            adapter.contains("exec_sandbox"),
            "the OpenShell task path must consume the live sandbox execution stream"
        );
        for required_field in ["runtime_uid", "workspace", "sandbox", "stream", "message"] {
            assert!(
                adapter.contains(required_field),
                "each task-process log record must carry {required_field}"
            );
        }
        assert!(
            adapter.contains("escaped_task_log_value(message)") && !adapter.contains("bytes={}"),
            "full task logging must copy escaped stdout and stderr into controller logs"
        );
        assert!(
            values.contains("openshellTaskLogMode: \"off\""),
            "the chart must default OpenShell task-process logging to off"
        );
        assert!(
            schema.contains("openshellTaskLogMode")
                && schema.contains("\"enum\": [\"off\", \"full\"]"),
            "the values schema must restrict openshellTaskLogMode to off or full"
        );
        assert!(
            templates.contains("STEWARD_OPENSHELL_TASK_LOG_MODE"),
            "the controller Deployment must receive STEWARD_OPENSHELL_TASK_LOG_MODE"
        );
        assert!(
            chart_readme.contains("**Warning:** `full` logging copies task-controlled output")
                && chart_readme.contains("without redaction")
                && chart_readme.contains("credentials, or other")
                && chart_readme.contains("sensitive information"),
            "the chart README must warn that full task logging may expose sensitive output"
        );

        Ok(())
    }

    #[test]
    fn task_copy_smoke_contract_is_authority_bounded_and_idempotently_bootstrapped()
    -> Result<(), String> {
        if uses_user_envelope_only_contract()? {
            for removed in [
                "config/task/workflows.example.json",
                "config/task/steward-run-service-envelope.example.json",
                "scripts/bootstrap-task-copy-smoke.sh",
            ] {
                assert!(
                    !root().join(removed).exists(),
                    "v0.2 must remove legacy Task bootstrap artifact {removed}"
                );
            }
            let contract = fs::read_to_string(root().join("config/task/README.md"))
                .map_err(|error| format!("Task production configuration is required: {error}"))?;
            for required in [
                "exactly one active, provisioned User Envelope",
                "steward.capability-catalog/v2",
                "grants no Task authority",
            ] {
                assert!(
                    contract.contains(required),
                    "v0.2 Task contract must state `{required}`"
                );
            }
            return Ok(());
        }

        let workflows_path = root().join("config/task/workflows.example.json");
        let workflows = serde_json::from_str::<serde_json::Value>(
            &fs::read_to_string(&workflows_path)
                .map_err(|error| format!("Task workflow catalog is required: {error}"))?,
        )
        .map_err(|error| format!("Task workflow catalog must be valid JSON: {error}"))?;
        let copy_smoke = workflows
            .as_array()
            .and_then(|workflows| {
                workflows.iter().find(|workflow| {
                    workflow.get("name").and_then(serde_json::Value::as_str) == Some("copy-smoke")
                })
            })
            .ok_or_else(|| "production Task catalog must include copy-smoke".to_owned())?;
        for authority in ["llms", "tools"] {
            assert!(
                copy_smoke
                    .get(authority)
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty),
                "copy-smoke must not request {authority} authority"
            );
        }
        assert_eq!(
            copy_smoke
                .pointer("/budget/monthlyLimit")
                .and_then(serde_json::Value::as_str),
            Some("0.00"),
            "copy-smoke must not reserve inference spend"
        );
        let command = copy_smoke
            .get("command")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "copy-smoke command must be an argv array".to_owned())?
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>();
        assert_eq!(
            command,
            vec![
                "/bin/sh",
                "-c",
                "set -eu; mkdir -p \"$STEWARD_OUTPUT_DIR/out\"; cp in/payload.bin \"$STEWARD_OUTPUT_DIR/out/payload.bin\"",
            ],
            "copy-smoke must only copy the declared input to the declared output root"
        );

        let envelope_path = root().join("config/task/steward-run-service-envelope.example.json");
        let envelope = serde_json::from_str::<serde_json::Value>(
            &fs::read_to_string(&envelope_path)
                .map_err(|error| format!("copy-smoke service envelope is required: {error}"))?,
        )
        .map_err(|error| format!("copy-smoke service envelope must be valid JSON: {error}"))?;
        for authority in ["llms", "tools"] {
            assert!(
                envelope
                    .pointer(&format!("/spec/{authority}"))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty),
                "copy-smoke service envelope must grant no {authority} authority"
            );
        }
        assert_eq!(
            envelope
                .pointer("/spec/budget/monthlyLimit")
                .and_then(serde_json::Value::as_str),
            Some("0.00"),
            "copy-smoke service envelope must grant no inference budget"
        );

        let bootstrap = fs::read_to_string(root().join("scripts/bootstrap-task-copy-smoke.sh"))
            .map_err(|error| format!("copy-smoke bootstrap procedure is required: {error}"))?;
        for required in [
            "STEWARD_APISERVER_URL",
            "STEWARD_APISERVER_CA_CERTIFICATE_FILE",
            "STEWARD_SERVICE_ENVELOPE_BOOTSTRAP_TOKEN_FILE",
            "steward-run-service-envelope.example.json",
            "/admin/service-envelopes/steward-run",
            "--cacert",
            "--config",
        ] {
            assert!(
                bootstrap.contains(required),
                "copy-smoke bootstrap procedure must use {required}"
            );
        }
        assert!(
            bootstrap.contains("200|201"),
            "copy-smoke bootstrap must treat a matching existing envelope as success"
        );
        assert!(
            bootstrap.contains("STEWARD_APISERVER_URL must use HTTPS"),
            "copy-smoke bootstrap must reject plaintext transport"
        );
        assert!(
            !bootstrap.contains("--header \"Authorization:"),
            "copy-smoke bootstrap must not expose its bearer token in process arguments"
        );

        Ok(())
    }

    #[test]
    fn task_bootstrap_publishes_its_route_scoped_identity_contract() -> Result<(), String> {
        let contract = fs::read_to_string(root().join("config/task/README.md"))
            .map_err(|error| format!("Task production configuration is required: {error}"))?;
        if uses_user_envelope_only_contract()? {
            for removed in [
                "agents.apelogic.ai/service-envelope-bootstrap:steward-run",
                "STEWARD_RUN_SERVICE_ENVELOPE_BOOTSTRAP_GROUP",
                "/admin/service-envelopes",
            ] {
                assert!(
                    !contract.contains(removed),
                    "v0.2 Task contract must not retain `{removed}`"
                );
            }
            return Ok(());
        }
        for required in [
            "agents.apelogic.ai/service-envelope-bootstrap:steward-run",
            "steward-task-api",
            "STEWARD_KUBERNETES_TOKEN_REVIEW_AUDIENCE",
            "https://kubernetes.default.svc",
            "DEV EKS OIDC identity-provider",
            "must not be stored in a Kubernetes Secret",
            "route-scoped authorization contract",
            "Infra's short-lived token exchange",
        ] {
            assert!(
                contract.contains(required),
                "Task bootstrap authority contract must state `{required}`"
            );
        }
        Ok(())
    }

    #[test]
    fn v020_live_surfaces_reject_service_envelope_drift() -> Result<(), String> {
        if !uses_user_envelope_only_contract()? {
            return Ok(());
        }

        let repository = root();
        let mut files = vec![repository.join("README.md")];
        for relative in ["bins", "crates", "web", "charts", "config", "scripts"] {
            text_files_below(&repository.join(relative), &mut files)?;
        }
        for relative in [
            "docs/README.md",
            "docs/admin-agent-runs-api-v1.md",
            "docs/contracts/task/v2/README.md",
            "docs/github-actions-generator.md",
            "docs/installation/installation-guide.md",
            "docs/task-runtime-orchestration.md",
            "docs/task-submission-api.md",
        ] {
            files.push(repository.join(relative));
        }

        let forbidden = [
            "/admin/service-envelopes",
            "service-envelope-bootstrap",
            "latest_service_envelope",
            "insert_service_envelope",
        ];
        for file in files {
            let contents = fs::read_to_string(&file)
                .map_err(|error| format!("failed to read {}: {error}", file.display()))?;
            for value in forbidden {
                assert!(
                    !contents.contains(value),
                    "live v0.2 surface {} contains forbidden Service Envelope reference `{value}`",
                    file.strip_prefix(&repository).unwrap_or(&file).display()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn delegated_task_authentication_uses_one_kubernetes_token_review_audience()
    -> Result<(), String> {
        let chart = root().join("charts/steward");
        let values = fs::read_to_string(chart.join("values.yaml"))
            .map_err(|error| format!("published Steward chart values are required: {error}"))?;
        let schema = fs::read_to_string(chart.join("values.schema.json"))
            .map_err(|error| format!("published Steward values schema is required: {error}"))?;
        let templates = fs::read_to_string(chart.join("templates/all.yaml")).map_err(|error| {
            format!("published Steward Kubernetes templates are required: {error}")
        })?;
        let apiserver_source =
            fs::read_to_string(root().join("crates/steward-apiserver/src/lib.rs"))
                .map_err(|error| format!("Steward apiserver source is required: {error}"))?;
        let tasks = fs::read_to_string(root().join("crates/steward-apiserver/src/tasks.rs"))
            .map_err(|error| format!("Steward Task source is required: {error}"))?;
        let values = serde_saphyr::from_str::<serde_json::Value>(&values).map_err(|error| {
            format!("published Steward chart values must be valid YAML: {error}")
        })?;
        let apiserver = values
            .pointer("/config/apiserver")
            .ok_or_else(|| "chart apiserver configuration is required".to_owned())?;
        let token_review_audience = apiserver
            .get("kubernetesTokenReviewAudience")
            .and_then(serde_json::Value::as_str);
        assert_eq!(
            token_review_audience,
            Some("https://kubernetes.default.svc"),
            "all delegated TokenReviews must use the configured Kubernetes API server audience"
        );
        for legacy in ["tokenAudience", "taskTokenAudience"] {
            assert!(
                apiserver.get(legacy).is_none(),
                "ambiguous legacy audience setting {legacy} must not remain in rendered configuration"
            );
            assert!(
                !schema.contains(&format!("\"{legacy}\"")),
                "ambiguous legacy audience setting {legacy} must not remain in the schema"
            );
        }
        assert!(
            schema.contains("kubernetesTokenReviewAudience"),
            "values schema must require the delegated TokenReview audience"
        );
        for required in [
            "STEWARD_KUBERNETES_TOKEN_REVIEW_AUDIENCE",
            ".Values.config.apiserver.kubernetesTokenReviewAudience",
        ] {
            assert!(
                templates.contains(required),
                "rendered apiserver configuration is missing {required}"
            );
        }
        for legacy_environment in ["STEWARD_TOKEN_AUDIENCE", "STEWARD_TASK_TOKEN_AUDIENCE"] {
            assert!(
                !templates.contains(legacy_environment),
                "rendered apiserver configuration must not retain {legacy_environment}"
            );
        }
        for source in [&apiserver_source, &tasks] {
            assert!(
                source.contains("token_review_request("),
                "every delegated authentication path must use the shared TokenReview request builder"
            );
            assert!(
                source.contains("authenticated_token_review_user("),
                "every delegated authentication path must use the shared fail-closed response validator"
            );
        }
        assert!(
            !tasks.contains("TokenReviewSpec"),
            "Task authentication must not grow an independent TokenReview request path"
        );
        Ok(())
    }

    #[test]
    fn nullable_chart_defaults_are_not_unconditionally_required() -> Result<(), String> {
        fn schema_allows_null(schema: &serde_json::Value) -> bool {
            schema
                .get("type")
                .is_some_and(|schema_type| match schema_type {
                    serde_json::Value::String(value) => value == "null",
                    serde_json::Value::Array(values) => values.iter().any(|value| value == "null"),
                    _ => false,
                })
        }

        fn collect_violations(
            values: &serde_json::Value,
            schema: &serde_json::Value,
            path: &str,
            violations: &mut Vec<String>,
        ) {
            let Some(values) = values.as_object() else {
                return;
            };
            let Some(properties) = schema
                .get("properties")
                .and_then(serde_json::Value::as_object)
            else {
                return;
            };
            let required = schema
                .get("required")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .collect::<BTreeSet<_>>();

            for (name, value) in values {
                let Some(property_schema) = properties.get(name) else {
                    continue;
                };
                let property_path = if path.is_empty() {
                    name.to_owned()
                } else {
                    format!("{path}.{name}")
                };
                if value.is_null()
                    && schema_allows_null(property_schema)
                    && required.contains(name.as_str())
                {
                    violations.push(property_path);
                } else if value.is_object() {
                    collect_violations(value, property_schema, &property_path, violations);
                }
            }
        }

        let chart = root().join("charts/steward");
        let values = fs::read_to_string(chart.join("values.yaml"))
            .map_err(|error| format!("published Steward chart values are required: {error}"))?;
        let values = serde_saphyr::from_str::<serde_json::Value>(&values).map_err(|error| {
            format!("published Steward chart values must be valid YAML: {error}")
        })?;
        let schema = fs::read_to_string(chart.join("values.schema.json"))
            .map_err(|error| format!("published Steward values schema is required: {error}"))?;
        let schema = serde_json::from_str::<serde_json::Value>(&schema).map_err(|error| {
            format!("published Steward values schema must be valid JSON: {error}")
        })?;

        let mut violations = Vec::new();
        collect_violations(&values, &schema, "", &mut violations);
        assert!(
            violations.is_empty(),
            "nullable chart defaults cannot also be unconditionally required because Helm drops null values during coalescing: {}",
            violations.join(", ")
        );
        Ok(())
    }

    #[test]
    fn openshell_v0098_adapter_integration_is_a_required_ci_lane() -> Result<(), String> {
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let adapter_manifest = fs::read_to_string(root().join("adapters/openshell/Cargo.toml"))
            .map_err(|error| format!("OpenShell adapter manifest is required: {error}"))?;
        let harness = fs::read_to_string(root().join("scripts/openshell-adapter-e2e.sh")).map_err(
            |error| format!("OpenShell adapter integration harness is required: {error}"),
        )?;
        let e2e_source = fs::read_to_string(root().join("e2e/openshell_adapter_v0098.rs"))
            .map_err(|error| format!("OpenShell adapter integration test is required: {error}"))?;
        let chart_readme = fs::read_to_string(root().join("charts/steward/README.md"))
            .map_err(|error| format!("Steward chart README is required: {error}"))?;

        assert!(
            ci.contains("cargo xtask e2e-openshell-adapter"),
            "CI must execute the real OpenShell adapter integration lane"
        );
        assert!(
            adapter_manifest.contains("832841295992f0112f43f27de5d68213376ff3cb"),
            "the runtime adapter must pin the exact OpenShell v0.0.98 source revision"
        );
        for required in [
            "OPEN_SHELL_RELEASE=\"v0.0.98\"",
            "KIND_NODE_IMAGE=\"kindest/node:v1.32.1@sha256:6afef2b7f69d627ea7bf27ee6696b6868d18e03bf98167c420df486da4662db6\"",
            "--image \"${KIND_NODE_IMAGE}\"",
            "server.oidc.issuer=",
            "--test openshell_adapter_v0098",
        ] {
            assert!(
                harness.contains(required),
                "OpenShell adapter integration harness is missing {required}"
            );
        }
        let explicit_runtime_lane = harness
            .contains("server.defaultRuntimeClassName=openshell-runc")
            && harness.contains("STEWARD_OPENSHELL_RUNTIME_CLASS_NAME=openshell-runc")
            && harness.contains("handler: runc")
            && e2e_source.contains("assert_runtime_class_propagation");
        let default_runtime_lane = harness
            .contains("adapter_round_trip_is_authenticated_with_default_runtime_and_cleanup")
            && !harness.contains("server.defaultRuntimeClassName=")
            && !harness.contains("STEWARD_OPENSHELL_RUNTIME_CLASS_NAME=")
            && !harness.contains("kind: RuntimeClass")
            && e2e_source.contains("assert_default_runtime_class");
        assert!(
            (explicit_runtime_lane || default_runtime_lane) && !e2e_source.contains("kata_bound"),
            "the kind lane must enforce either the existing explicit RuntimeClass contract or the cluster default runtime, never Kata isolation"
        );
        assert!(
            chart_readme.contains("does not prove a VM isolation boundary"),
            "the chart documentation must not overstate runtime-class propagation as VM isolation"
        );

        let adapter_source = fs::read_to_string(root().join("adapters/openshell/src/lib.rs"))
            .map_err(|error| format!("OpenShell adapter source is required: {error}"))?;
        assert!(
            !adapter_source.contains("driver_config"),
            "the adapter must not expose per-create OpenShell driver or scheduler overrides"
        );

        Ok(())
    }

    #[test]
    fn customer_install_guide_verifies_and_installs_the_oci_chart_by_digest() -> Result<(), String>
    {
        let guide = fs::read_to_string(root().join("docs/installation/installation-guide.md"))
            .map_err(|error| format!("customer installation guide is required: {error}"))?;

        for required in [
            "Helm 3.17.0 or newer",
            "STEWARD_CHART_REF=\"oci://${STEWARD_CHART_REPOSITORY}@${STEWARD_CHART_DIGEST}\"",
            "helm pull \"${STEWARD_CHART_REF}\" --destination \"${STEWARD_CHART_DIRECTORY}\"",
            "awk '$1 == \"Digest:\" { print $2 }'",
            "test \"${resolved_chart_digest}\" = \"${STEWARD_CHART_DIGEST}\"",
            "upgrade --install steward \"${STEWARD_CHART_PACKAGE}\"",
        ] {
            assert!(
                guide.contains(required),
                "customer installation guide is missing the copyable OCI chart command: {required}"
            );
        }
        assert!(
            guide.contains("OCI chart digest pull commands were exercised with Helm v3.17.1")
                || guide.contains("| Helm | 3.17+; tested with 3.17.1 |"),
            "customer installation guide must record the tested Helm version"
        );
        assert!(
            guide.contains("STEWARD_CHART_PACKAGE=\"${STEWARD_CHART_DIRECTORY}/steward@sha256-${STEWARD_CHART_DIGEST#sha256:}.tgz\"")
                || guide.contains("STEWARD_CHART_PACKAGE=\"$(find \"${STEWARD_CHART_DIRECTORY}\" -maxdepth 1 -type f -name 'steward*.tgz' -print -quit)\""),
            "customer installation guide must select the pulled chart package"
        );

        Ok(())
    }

    #[test]
    fn customer_install_guide_separates_ordered_administration_from_helm() -> Result<(), String> {
        let guide = fs::read_to_string(root().join("docs/installation/installation-guide.md"))
            .map_err(|error| format!("customer installation guide is required: {error}"))?;

        let administration_start = guide
            .find("## Post-install administration (not Helm installation)")
            .ok_or_else(|| {
                "customer installation guide is missing the administration boundary".to_owned()
            })?;
        let administration_tail = &guide[administration_start..];
        let delivery_start = administration_tail
            .find("## Post-install and delivery tests")
            .ok_or_else(|| {
                "customer installation guide is missing post-install delivery tests".to_owned()
            })?;
        let administration = &administration_tail[..delivery_start];

        for required in [
            "None of these administration records is a Helm installation outcome",
            "Google/browser authentication is conditional",
        ] {
            assert!(
                administration.contains(required),
                "customer installation guide is missing the administration boundary: {required}"
            );
        }

        if uses_user_envelope_only_contract()? {
            for forbidden in [
                "### Operator/service post-install administration",
                "POST /admin/service-envelopes",
                "scripts/bootstrap-task-copy-smoke.sh",
                "service-envelope-bootstrap",
            ] {
                assert!(
                    !administration.contains(forbidden),
                    "v0.2 administration instructions must not retain `{forbidden}`"
                );
            }
            let browser_heading = "### Conditional human browser administration";
            let browser_path = administration
                .split_once(browser_heading)
                .map(|(_, path)| path)
                .ok_or_else(|| {
                    format!("customer installation guide is missing {browser_heading}")
                })?;
            let ordered_steps = [
                "1. **Enable optional human browser administration.**",
                "2. **First login and canonical ID.**",
                "3. **Authorized local RBAC grant.**",
                "4. **Verify capabilities and publish browser governance data.**",
                "5. **User Envelope operation.**",
            ];
            let positions = ordered_steps
                .map(|step| {
                    browser_path
                        .find(step)
                        .ok_or_else(|| format!("customer installation guide is missing {step}"))
                })
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            assert!(
                positions.windows(2).all(|pair| pair[0] < pair[1]),
                "v0.2 browser administration steps must remain in operator order"
            );
            for required in [
                "deployment capability catalog",
                "catalog is availability data",
                "exactly one active provisioned User Envelope",
            ] {
                assert!(
                    browser_path.contains(required),
                    "v0.2 browser administration is missing `{required}`"
                );
            }
            return Ok(());
        }

        let service_heading = "### Operator/service post-install administration";
        let browser_heading = "### Conditional human browser administration";
        let service_start = administration
            .find(service_heading)
            .ok_or_else(|| format!("customer installation guide is missing {service_heading}"))?;
        let browser_start = administration
            .find(browser_heading)
            .ok_or_else(|| format!("customer installation guide is missing {browser_heading}"))?;
        assert!(
            service_start < browser_start,
            "service-only administration must precede conditional human browser administration"
        );

        let service_path = &administration[service_start..browser_start];
        for required in [
            "POST /admin/service-envelopes/{service}",
            "separately authenticated operator/service identity",
            "scripts/bootstrap-task-copy-smoke.sh",
            "short-lived route-scoped identity",
        ] {
            assert!(
                service_path.contains(required),
                "service-only administration is missing {required}"
            );
        }

        let browser_path = &administration[browser_start..];
        for required in [
            "When `browserAuth.enabled=false`, skip this entire subsection",
            "There is no documented non-browser substitute",
            "/usr/local/bin/steward bootstrap-rbac",
            "kubectl -n <namespace> exec deploy/steward-apiserver --",
            "reads and verifies the existing Service Envelope",
            "does not provision or modify it",
        ] {
            assert!(
                browser_path.contains(required),
                "conditional browser administration is missing {required}"
            );
        }

        let ordered_steps = [
            "1. **Enable optional human browser administration.**",
            "2. **First login and canonical ID.**",
            "3. **Authorized local RBAC grant.**",
            "4. **Verify service authority and publish the browser catalog.**",
            "5. **User Envelope operation.**",
        ];
        let positions = ordered_steps
            .map(|step| {
                browser_path
                    .find(step)
                    .ok_or_else(|| format!("customer installation guide is missing {step}"))
            })
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "conditional browser administration steps must remain in operator order"
        );

        for browser_only in [
            "First login and canonical ID",
            "Verify service authority and publish the browser catalog",
            "User Envelope operation",
        ] {
            assert!(
                !service_path.contains(browser_only),
                "browser-only operation escaped its conditional group: {browser_only}"
            );
        }

        for forbidden in [
            "provision the required Service Envelope",
            "POST /admin/service-envelopes",
        ] {
            assert!(
                !browser_path.contains(forbidden),
                "browser administration must not claim Service Envelope authoring: {forbidden}"
            );
        }

        Ok(())
    }

    #[test]
    fn governed_connections_real_stack_is_a_required_pinned_ci_lane() -> Result<(), String> {
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let xtask_source = fs::read_to_string(root().join("xtask/src/main.rs"))
            .map_err(|error| format!("xtask source is required: {error}"))?;
        let outer = fs::read_to_string(root().join("scripts/governed-connections-e2e.sh"))
            .map_err(|error| format!("governed Connections outer harness is required: {error}"))?;
        let inner = fs::read_to_string(root().join("scripts/governed-connections-inside.sh"))
            .map_err(|error| format!("governed Connections inner harness is required: {error}"))?;
        let test = fs::read_to_string(root().join("e2e/governed_connections.rs"))
            .map_err(|error| format!("governed Connections E2E is required: {error}"))?;
        let stack = fs::read_to_string(root().join("config/connections-e2e/stack.yaml"))
            .map_err(|error| format!("governed Connections stack is required: {error}"))?;
        let sandbox = fs::read_to_string(root().join("e2e/Dockerfile.workflow-sandbox"))
            .map_err(|error| format!("pinned workflow sandbox is required: {error}"))?;
        let prebuilt =
            fs::read_to_string(root().join("e2e/Dockerfile.governed-connections-prebuilt"))
                .map_err(|error| {
                    format!("prebuilt governed Connections images are required: {error}")
                })?;
        let package =
            fs::read_to_string(root().join("scripts/package-governed-connections-artifacts.sh"))
                .map_err(|error| {
                    format!("governed Connections artifact packager is required: {error}")
                })?;

        let quality_job = ci
            .split("  quality:")
            .nth(1)
            .and_then(|remainder| remainder.split("  conformance-pinned:").next())
            .ok_or_else(|| "quality CI job is required".to_owned())?;
        let governed_job = ci
            .split("  governed-connections:")
            .nth(1)
            .and_then(|remainder| remainder.split("  postgres-tls:").next())
            .ok_or_else(|| "governed Connections CI job is required".to_owned())?;
        let browser_job = ci
            .split("  browser-e2e:")
            .nth(1)
            .and_then(|remainder| remainder.split("  codex-reference-runtime:").next())
            .ok_or_else(|| "browser E2E CI job is required".to_owned())?;

        for required in [
            "timeout-minutes: 40",
            "    needs:\n      - changes\n      - quality\n",
            "runs-on: ubuntu-24.04",
            "actions/download-artifact@",
            "governed-connections-${{ github.sha }}",
            "STEWARD_CONNECTIONS_PREBUILT_DIR",
            "cargo xtask e2e-governed-connections",
            "supervisor-tools: \"true\"",
        ] {
            assert!(
                governed_job.contains(required),
                "governed Connections CI job is missing {required}"
            );
        }
        for required in [
            "scripts/package-governed-connections-artifacts.sh",
            "actions/upload-artifact@",
            "governed-connections-${{ github.sha }}",
            "runs-on: ubuntu-24.04",
        ] {
            assert!(
                quality_job.contains(required),
                "quality CI job is missing {required}"
            );
        }
        assert!(
            browser_job.contains("Swatinem/rust-cache@")
                && browser_job.contains("shared-key: steward-rust-1.95.0"),
            "browser E2E must restore the shared Rust build cache"
        );
        for required in [
            "- governed-connections",
            "GOVERNED_CONNECTIONS: ${{ needs.governed-connections.result }}",
        ] {
            assert!(ci.contains(required), "pinned CI is missing {required}");
        }
        assert!(
            xtask_source.contains("\"e2e-governed-connections\" if rest.is_empty()")
                && xtask_source.contains("scripts/governed-connections-e2e.sh"),
            "xtask must expose the governed Connections real-stack harness"
        );
        for required in [
            "STEWARD_OPEN_SHELL_RELEASE=v0.0.98",
            "sha256:9f1d76b7418caca120ab1651eb5335269127b1b3bccf4abaad79132d7a64cfe4",
            "e2e/Dockerfile.workflow-sandbox",
            "STEWARD_OPENSHELL_SANDBOX_IMAGE",
            "e2e/Dockerfile.governed-connections-prebuilt",
            "governed-connections timing: setup-and-build-seconds=",
            "scripts/openshell-testbed.sh",
        ] {
            assert!(
                outer.contains(required),
                "outer harness is missing {required}"
            );
        }
        for forbidden in [
            "scripts/build-patched-openshell-supervisor.sh",
            "STEWARD_OPENSHELL_SUPERVISOR_IMAGE",
        ] {
            assert!(
                !outer.contains(forbidden),
                "governed Connections must use the stock published OpenShell supervisor: found {forbidden}"
            );
        }
        let testbed = fs::read_to_string(root().join("scripts/openshell-testbed.sh"))
            .map_err(|error| format!("OpenShell testbed harness is required: {error}"))?;
        for required in [
            "supervisor.topology=sidecar",
            "supervisor.sidecar.processBinaryAwareNetworkPolicy=true",
            "supervisor.sideloadMethod=init-container",
        ] {
            assert!(
                testbed.contains(required),
                "stock OpenShell governed testbed is missing {required}"
            );
        }
        for required in [
            "--test governed_connections",
            "STEWARD_CONNECTIONS_TEST_BRIDGE_DIGEST_IMAGE",
            "STEWARD_TEST_KUBE_CONTEXT",
            "ctr -n k8s.io images list",
            "$1 == image { print $3 }",
            "ctr -n k8s.io images tag \"${bridge_containerd_name}\" \"${bridge_digest_image}\"",
            "STEWARD_CONNECTIONS_TEST_BINARY",
            "governed-connections timing: actual-test-seconds=",
        ] {
            assert!(
                inner.contains(required),
                "inner harness is missing {required}"
            );
        }
        for required in [
            "steward-mint-bin",
            "steward-connections-bridge",
            "governed-connections-webhook",
            "governed_connections",
        ] {
            assert!(
                package.contains(required),
                "artifact packager is missing {required}"
            );
        }
        for required in [
            "steward-mint-bin",
            "steward-connections-bridge",
            "governed-connections-webhook",
        ] {
            assert!(
                prebuilt.contains(required),
                "prebuilt image definition is missing {required}"
            );
        }
        for required in [
            "real MCP-GW 0.4.9 OAuth state must have its pinned 600-second lifetime",
            "connection operations must remain structurally absent from generic run history",
            "harness.wait_runtime_phase(",
            "ALICE_RUNTIME,\n        \"Running\"",
        ] {
            assert!(
                test.contains(required),
                "real-stack test is missing {required}"
            );
        }
        assert!(
            stack.contains("steward-connections-e2e-mint-runtime")
                && stack.contains("steward-connections-e2e-mint-credentials"),
            "Mint runtime reads and namespace-scoped Secret reads must be separate"
        );
        assert!(
            sandbox.contains("ghcr.io/nvidia/openshell-community/sandboxes/base@sha256:")
                && sandbox.contains("@openai/codex@0.140.0")
                && sandbox.contains("codex-cli 0.140.0"),
            "the real-stack lane must install and verify the exact approved Workflow agent"
        );
        Ok(())
    }

    #[test]
    fn quality_gate_compiles_the_e2e_workspace() -> Result<(), String> {
        let xtask_source = fs::read_to_string(root().join("xtask/src/main.rs"))
            .map_err(|error| format!("xtask source is required: {error}"))?;

        assert!(
            xtask_source.contains(
                "run(\n        \"cargo\",\n        &[\"test\", \"--manifest-path\", \"e2e/Cargo.toml\", \"--no-run\"],\n    )?;"
            ),
            "cargo xtask quality must compile every e2e target without running it"
        );

        Ok(())
    }

    #[test]
    fn real_hosted_litellm_alias_e2e_is_part_of_the_pinned_ci_lane() -> Result<(), String> {
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let xtask_source = fs::read_to_string(root().join("xtask/src/main.rs"))
            .map_err(|error| format!("xtask source is required: {error}"))?;
        let harness = fs::read_to_string(root().join("scripts/hosted-litellm-alias-e2e.sh"))
            .map_err(|error| format!("hosted LiteLLM alias harness is required: {error}"))?;

        let shared_ci = xtask_source
            .split_once("fn ci() -> TaskResult {\n")
            .and_then(|(_before, after)| after.split_once("\n}\n\nfn quality()"))
            .map(|(body, _after)| body)
            .ok_or_else(|| "shared CI function could not be isolated".to_owned())?;
        assert!(
            !shared_ci.contains("e2e_hosted_litellm_aliases"),
            "the real hosted LiteLLM integration must not extend the quality or release validation gate"
        );
        let pinned = ci
            .split_once("  conformance-pinned:\n")
            .and_then(|(_before, after)| after.split_once("\n  openshell-adapter:"))
            .map(|(job, _after)| job)
            .ok_or_else(|| "pinned conformance job could not be isolated".to_owned())?;
        assert!(
            pinned.contains("run: cargo xtask e2e-hosted-litellm-aliases"),
            "the pinned LiteLLM CI lane must run the real hosted-alias integration"
        );
        for required in [
            "ghcr.io/berriai/litellm-database:v1.93.0@sha256:72360d8bd5602faa49be5098a8ac3dd069d9fb74503d6bd014242d96dc753e43",
            "steward.test/run-id",
            "disable_spend_logs: false",
            "--test hosted_litellm_aliases",
        ] {
            assert!(
                harness.contains(required),
                "hosted LiteLLM alias harness is missing {required}"
            );
        }
        Ok(())
    }

    #[test]
    fn tls_required_postgres_is_a_ci_and_release_gate() -> Result<(), String> {
        let workspace = fs::read_to_string(root().join("Cargo.toml"))
            .map_err(|error| format!("workspace manifest is required: {error}"))?;
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let release = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("Steward release workflow is required: {error}"))?;
        let harness = fs::read_to_string(root().join("scripts/postgres-tls-e2e.sh"))
            .map_err(|error| format!("PostgreSQL TLS integration harness is required: {error}"))?;

        assert!(
            workspace.contains("\"tls-rustls-ring-native-roots\""),
            "production SQLx must include a Rustls TLS provider"
        );
        for workflow in [&ci, &release] {
            assert!(
                workflow.contains("cargo xtask e2e-postgres-tls"),
                "CI and release validation must execute the TLS-required PostgreSQL lane"
            );
        }
        for required in [
            "sslmode=disable",
            "sslmode=require",
            "--features postgres-e2e",
            "--test postgres_tls",
            "--test write_catalog_process",
            "--test task_orchestration",
            "STEWARD_TEST_DATABASE_URL",
            "STEWARD_TEST_TRIGGER_DATABASE_URL",
            "steward_orchestration",
            "steward_trigger_receiver",
            "steward.test/run-id",
            "docker volume create",
            "docker volume rm",
            "chmod 600 /tls-output/server.key",
            "${TLS_VOLUME}:/tls-input:ro",
        ] {
            assert!(
                harness.contains(required),
                "PostgreSQL TLS integration harness is missing {required}"
            );
        }

        Ok(())
    }

    #[test]
    fn provider_profile_bundle_release_is_archived_attested_and_publicly_verified()
    -> Result<(), String> {
        let workflow = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("published Steward release workflow is required: {error}"))?;
        let packaging = fs::read_to_string(
            root().join("scripts/package-provider-profile-bundle.sh"),
        )
        .map_err(|error| format!("provider-profile bundle packager is required: {error}"))?;
        let packaging_test =
            fs::read_to_string(root().join("scripts/test-package-provider-profile-bundle.sh"))
                .map_err(|error| {
                    format!("provider-profile bundle packaging test is required: {error}")
                })?;

        let publisher = workflow
            .split("  publish-provider-profile-bundle:")
            .nth(1)
            .and_then(|job| job.split("\n  openshell-x86-conformance:").next())
            .ok_or_else(|| "provider-profile bundle release job is required".to_owned())?;
        for required in [
            "needs: validate",
            "attestations: write",
            "scripts/package-provider-profile-bundle.sh",
            "actions/attest-build-provenance@",
            "subject-path: dist/steward-runtime-providers-${{ steps.version.outputs.version }}.tar.gz",
            "release-provider-profile-bundle",
            "provider-profile-bundle.digest",
        ] {
            assert!(
                publisher.contains(required),
                "provider-profile bundle release job must include {required}"
            );
        }
        for required in [
            "publish-provider-profile-bundle",
            "openshell-x86-conformance",
            "release / linux-amd64 OpenShell adapter",
            "Verify authenticated OpenShell adapter on linux/amd64",
            "cargo xtask e2e-openshell-adapter",
            "Provider profile bundle asset:",
            "Provider profile bundle identity: steward-runtime-providers@1.3.0",
            "Provider profile bundle SHA-256:",
            "Provider profile bundle signer identity:",
            "Provider profile bundle source repository:",
            "Provider profile bundle source commit:",
            "Provider profile bundle verification:",
            "Verify published provider-profile bundle availability",
            "gh release download",
            "gh attestation verify \"$destination/$asset\"",
            "--cert-identity \"$signer_identity\"",
            "provider-profile-bundle.digest",
        ] {
            assert!(
                workflow.contains(required),
                "public release handoff must include {required}"
            );
        }
        let create_release = workflow
            .find("gh release create \"$GITHUB_REF_NAME\"")
            .ok_or_else(|| "GitHub release creation must remain explicit".to_owned())?;
        let verify_release = workflow
            .find("Verify published provider-profile bundle availability")
            .ok_or_else(|| {
                "published provider-profile bundle verification is required".to_owned()
            })?;
        assert!(
            verify_release > create_release,
            "bundle availability must be verified after the GitHub Release publishes its asset"
        );
        let release = workflow
            .split("  release:")
            .nth(1)
            .ok_or_else(|| "GitHub Release job is required".to_owned())?;
        for required in [
            "openshell-x86-conformance",
            "needs.openshell-x86-conformance.result == 'success'",
        ] {
            assert!(
                release.contains(required),
                "GitHub Release must fail closed without {required}"
            );
        }
        for required in [
            "--sort=name",
            "--mtime=@0",
            "--owner=0",
            "--group=0",
            "--numeric-owner",
            "--format=ustar",
            "gzip -n",
            "provider-profile-bundle/v1.3.0/bundle.json",
            "provider-profile-bundle/v1.3.0/profiles/steward-litellm.json",
            "provider-profile-bundle/v1.3.0/profiles/steward-mcp-gw.json",
            "sha256sum",
        ] {
            assert!(
                packaging.contains(required),
                "provider-profile bundle packager must retain {required}"
            );
        }
        for required in [
            "deterministic provider-profile bundle archive",
            "archive bytes must be reproducible",
            "unexpected archive entry",
            "digest must bind the archive bytes",
        ] {
            assert!(
                packaging_test.contains(required),
                "provider-profile bundle packaging test must prove {required}"
            );
        }
        let bundle_readme =
            fs::read_to_string(root().join("config/provider-profile-bundle/v1.3.0/README.md"))
                .map_err(|error| format!("provider-profile bundle README is required: {error}"))?;
        for required in [
            "Verify a released bundle before rendering or installation",
            "gh attestation verify",
            "--cert-identity",
            "source repository and",
            "exact source commit",
            "test \"$actual_digest\" = \"$expected_digest\"",
            "source-only validation",
            "eligible for release",
        ] {
            assert!(
                bundle_readme.contains(required),
                "provider-profile bundle consumer verification instructions must include {required}"
            );
        }
        Ok(())
    }

    #[test]
    fn v020_release_handoff_is_machine_readable_attested_and_verified() -> Result<(), String> {
        let workflow = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("published Steward release workflow is required: {error}"))?;
        let release = workflow
            .split("  release:")
            .nth(1)
            .ok_or_else(|| "GitHub Release job is required".to_owned())?;
        for required in [
            "id-token: write",
            "attestations: write",
            "steward.release-handoff/v2",
            "authorityContract: \"user-envelope-only\"",
            "identityPolicyContract: \"github-oidc-exchange.apelogic.io/v5\"",
            "0039_user_envelope_only_task_authority.sql",
            "serviceEnvelopeSupported: false",
            "productCompatibility:",
            "steward.product-compatibility/v1",
            "steward-product-compatibility-${version}.json",
            "subject-path: dist/release-handoff.json",
            "release-handoff-attestation.jsonl",
            "gh attestation verify dist/release-handoff.json",
            "Verify published release handoff",
            "cmp dist/release-handoff.json",
            "Verify published product compatibility manifest",
        ] {
            assert!(
                release.contains(required),
                "v0.3 release handoff is missing `{required}`"
            );
        }
        for component in [
            "apiserver",
            "controller",
            "mint",
            "triggerReceiver",
            "bridge",
            "web",
        ] {
            assert!(
                release.contains(&format!("{component}: {{reference:")),
                "machine-readable handoff must include {component}"
            );
        }
        let manifest = release
            .find("> dist/release-handoff.json")
            .ok_or_else(|| "machine-readable handoff generation is required".to_owned())?;
        let attestation = release
            .find("subject-path: dist/release-handoff.json")
            .ok_or_else(|| "machine-readable handoff attestation is required".to_owned())?;
        let publication = release
            .find("gh release create \"$GITHUB_REF_NAME\"")
            .ok_or_else(|| "GitHub release creation must remain explicit".to_owned())?;
        let public_verification = release
            .find("Verify published release handoff")
            .ok_or_else(|| "published handoff verification is required".to_owned())?;
        assert!(
            manifest < attestation
                && attestation < publication
                && publication < public_verification,
            "release handoff must be generated, attested, published, and then publicly verified"
        );
        Ok(())
    }

    #[test]
    fn registry_mirror_is_released_verified_and_documented() -> Result<(), String> {
        let workflow = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("published Steward release workflow is required: {error}"))?;
        let tool = fs::read_to_string(root().join("scripts/steward-registry-lock.sh"))
            .map_err(|error| format!("registry mirror tool is required: {error}"))?;
        let test = fs::read_to_string(root().join("scripts/test-steward-registry-lock.sh"))
            .map_err(|error| format!("registry mirror test is required: {error}"))?;
        let guide = fs::read_to_string(root().join("docs/installation/registry-mirroring.md"))
            .map_err(|error| format!("registry mirror guide is required: {error}"))?;

        for required in [
            "steward-registry-lock.sh.sha256",
            "steward.deployment-lock/v1",
            "registryMirror:",
            "Verify published registry mirror tool",
            "sha256sum --check steward-registry-lock.sh.sha256",
            "cmp scripts/steward-registry-lock.sh",
        ] {
            assert!(
                workflow.contains(required),
                "release workflow must retain registry mirror contract `{required}`"
            );
        }
        for required in [
            "steward.registry-mappings/v1",
            "steward.registry-plan/v1",
            "oras cp --recursive",
            "targetPlainHttp",
            ".artifacts.chart.flux",
            "executionBindingImages",
        ] {
            assert!(
                tool.contains(required),
                "registry mirror tool must retain `{required}`"
            );
        }
        for required in [
            "cmp \"${temporary_directory}/lock-one.json\"",
            "already-present",
            "artifacts.chart.flux.ociRepository.ref.digest",
            "referenceRuntimes.codex",
            "incomplete explicit mappings unexpectedly passed",
        ] {
            assert!(
                test.contains(required),
                "registry mirror test must prove `{required}`"
            );
        }
        for required in [
            "ORAS registry configuration",
            "no-write plan",
            "steward.registry-mappings/v1",
            "Flux",
            "chartValues",
            "executionBindingImages",
        ] {
            assert!(
                guide.contains(required),
                "registry mirror guide must document `{required}`"
            );
        }
        Ok(())
    }

    #[test]
    fn next_web_release_is_immutable_same_origin_and_least_privileged() -> Result<(), String> {
        let chart = root().join("charts/steward");
        let values = fs::read_to_string(chart.join("values.yaml"))
            .map_err(|error| format!("published Steward chart values are required: {error}"))?;
        let schema = fs::read_to_string(chart.join("values.schema.json"))
            .map_err(|error| format!("published Steward values schema is required: {error}"))?;
        let templates = fs::read_to_string(chart.join("templates/all.yaml")).map_err(|error| {
            format!("published Steward Kubernetes templates are required: {error}")
        })?;
        let workflow = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("published release workflow is required: {error}"))?;
        let container = fs::read_to_string(root().join("build/web.Dockerfile"))
            .map_err(|error| format!("production web container is required: {error}"))?;
        let release_validation = fs::read_to_string(
            root().join("scripts/validate-release-artifacts.sh"),
        )
        .map_err(|error| format!("release artifact validation script is required: {error}"))?;

        for required in ["web:", "ingress:", "host:", "tlsSecretName:"] {
            assert!(
                values.contains(required),
                "web chart values are missing {required}"
            );
            assert!(
                schema.contains(required.trim_end_matches(':')),
                "web values schema is missing {required}"
            );
        }
        for required in [
            "app.kubernetes.io/component: web",
            "automountServiceAccountToken: false",
            "readOnlyRootFilesystem: true",
            "runAsNonRoot: true",
            "path: /health/ready",
            "kind: Ingress",
            "path: /admin/api",
            "path: /admin/auth",
            "path: /admin/connections/github/callback",
            "path: /app/api",
            "name: steward-apiserver",
            "name: steward-web",
            "metadata: { name: steward-web-egress }",
            "egress: []",
        ] {
            assert!(
                templates.contains(required),
                "web deployment contract is missing {required}"
            );
        }
        for forbidden in [
            ".Values.secrets.database",
            ".Values.secrets.mint",
            ".Values.secrets.jira",
            ".Values.secrets.litellm",
            "serviceAccountToken:",
        ] {
            let web_deployment = templates
                .split("metadata: { name: steward-web }")
                .nth(1)
                .and_then(|tail| tail.split("---").next())
                .ok_or_else(|| "web Deployment template is missing".to_owned())?;
            assert!(
                !web_deployment.contains(forbidden),
                "web deployment must not contain {forbidden}"
            );
        }
        for required in [
            "bun install --frozen-lockfile",
            "bun run --cwd web build",
            "NEXT_TELEMETRY_DISABLED=1",
            "/workspace/web/.next/standalone",
            "/workspace/web/.next/static",
            "USER 65532:65532",
        ] {
            assert!(
                container.contains(required),
                "web image is missing {required}"
            );
        }
        assert_eq!(
            container.matches("FROM ").count(),
            3,
            "web image needs pinned Bun, build, and runtime stages"
        );
        assert_eq!(
            container.matches("@sha256:").count(),
            3,
            "web base images must be digest pinned"
        );
        assert!(
            workflow.contains("component: web"),
            "release matrix must publish the web image"
        );
        assert!(
            workflow.contains("dockerfile: build/web.Dockerfile"),
            "release matrix must select the web Dockerfile"
        );
        for required in [
            "docker run --rm --detach",
            "--read-only",
            "docker inspect --format",
            "65532:65532 true",
            "--retry-all-errors",
            "/health/ready",
            "web release image did not become ready",
        ] {
            assert!(
                release_validation.contains(required),
                "release validation must run the built web image and prove {required}"
            );
        }
        Ok(())
    }

    #[test]
    fn repository_scans_do_not_descend_into_generated_or_dependency_trees() {
        assert!(should_skip_directory(Path::new("/workspace/node_modules")));
        assert!(should_skip_directory(Path::new("/workspace/web/.next")));
    }

    #[test]
    fn next_browser_journey_uses_only_neutral_test_identifiers() -> Result<(), String> {
        let content = fs::read_to_string(root().join("tests/browser/steward-next.spec.mjs"))
            .map_err(|error| format!("Next browser journey is required: {error}"))?;
        let violations = xtask::neutrality_violations(&content);
        assert!(violations.is_empty(), "{violations:?}");
        Ok(())
    }

    #[test]
    fn published_chart_requires_the_tested_kubernetes_floor() -> Result<(), String> {
        let chart = fs::read_to_string(root().join("charts/steward/Chart.yaml"))
            .map_err(|error| format!("published Steward chart metadata is required: {error}"))?;
        let release = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("Steward release workflow is required: {error}"))?;
        let core_install = fs::read_to_string(root().join("scripts/customer-core-install-e2e.sh"))
            .map_err(|error| format!("Steward core-install E2E is required: {error}"))?;
        let readme = fs::read_to_string(root().join("README.md"))
            .map_err(|error| format!("Steward README is required: {error}"))?;
        let guide = fs::read_to_string(root().join("docs/installation/installation-guide.md"))
            .map_err(|error| format!("Steward installation guide is required: {error}"))?;

        assert!(
            chart.contains("kubeVersion: \">=1.32.0-0\""),
            "the chart must reject Kubernetes releases below 1.32"
        );
        assert!(
            release.contains("bash scripts/customer-core-install-e2e.sh")
                && core_install.contains("kindest/node:v1.32.1@sha256:"),
            "the release lane must exercise the published Kubernetes 1.32 floor"
        );
        assert!(
            readme.contains("Kubernetes `>=1.32`")
                && guide.contains("Kubernetes 1.32 or newer")
                && guide.contains("Chart accepts 1.32+"),
            "public installation guidance must state the Kubernetes 1.32 floor"
        );
        Ok(())
    }

    #[test]
    fn every_public_apiserver_edge_route_is_rendered_and_documented() -> Result<(), String> {
        let templates = fs::read_to_string(root().join("charts/steward/templates/all.yaml"))
            .map_err(|error| format!("published Steward templates are required: {error}"))?;
        let schema = fs::read_to_string(root().join("charts/steward/values.schema.json"))
            .map_err(|error| format!("published Steward values schema is required: {error}"))?;
        let preflight = fs::read_to_string(root().join("scripts/steward-platform-preflight.py"))
            .map_err(|error| format!("platform preflight generator is required: {error}"))?;
        let readme =
            fs::read_to_string(root().join("charts/steward/README.md")).map_err(|error| {
                format!("published Steward chart documentation is required: {error}")
            })?;

        for (path, ingress_type, gateway_type) in [
            ("/.well-known/oauth-protected-resource", "Exact", "Exact"),
            ("/admin/api", "Prefix", "PathPrefix"),
            ("/admin/auth", "Prefix", "PathPrefix"),
            ("/admin/connections/github/callback", "Exact", "Exact"),
            ("/admin/operator", "Prefix", "PathPrefix"),
            ("/app/api", "Prefix", "PathPrefix"),
            ("/v1", "Prefix", "PathPrefix"),
        ] {
            let ingress = format!("path: {path}, pathType: {ingress_type}");
            let gateway = format!("{{\"type\": \"{gateway_type}\", \"value\": \"{path}\"}}");
            let documented = format!("{{ type: {gateway_type}, value: {path} }}");
            assert!(
                templates.contains(&ingress),
                "legacy Ingress is missing `{path}`"
            );
            assert!(
                preflight.contains(&gateway),
                "platform preflight is missing `{path}`"
            );
            assert!(
                readme.contains(&documented),
                "chart documentation is missing `{path}`"
            );
            let schema_path = format!("\"value\": \"{path}\"");
            assert!(
                schema.contains(&schema_path),
                "chart schema does not require `{path}` in the exact API route list"
            );
        }
        assert!(
            schema.contains("\"apiPaths\": {\n                    \"const\": ["),
            "chart schema must enforce one exact, complete API route list"
        );
        Ok(())
    }

    #[test]
    fn shellcheck_uses_one_discovered_script_set_before_release() -> Result<(), String> {
        let xtask = fs::read_to_string(root().join("xtask/src/main.rs"))
            .map_err(|error| format!("xtask source is required: {error}"))?;
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let release = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("Steward release workflow is required: {error}"))?;

        assert!(
            xtask.contains("workflow_lint()?;"),
            "cargo xtask ci must run the shared workflow lint before release"
        );
        assert!(
            xtask.contains(".args([\"ls-files\", \"-z\", \"--\", \"*.sh\"])")
                && xtask.contains("checked_command(\"shellcheck\")?"),
            "the shared ShellCheck gate must discover every tracked shell script"
        );
        assert!(
            ci.contains("gate-tools: \"true\"\n          workflow-tools: \"true\""),
            "pull-request quality CI must install the pinned workflow lint tools"
        );
        for (name, workflow) in [("pull-request", ci), ("release", release)] {
            assert!(
                workflow.contains("cargo xtask ci"),
                "{name} workflow must invoke the shared CI entrypoint containing workflow lint"
            );
            assert!(
                !workflow.contains("shellcheck \\\n"),
                "{name} workflow must not maintain a ShellCheck file list"
            );
        }
        Ok(())
    }

    #[test]
    fn pull_request_and_release_share_the_exact_validation_gate() -> Result<(), String> {
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let release = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("Steward release workflow is required: {error}"))?;
        let ci_quality = ci
            .split_once("  quality:\n")
            .and_then(|(_before, after)| after.split_once("\n  conformance-pinned:"))
            .map(|(job, _after)| job)
            .ok_or_else(|| "pull-request quality job could not be isolated".to_owned())?;
        let release_validate = release
            .split_once("  validate:\n")
            .and_then(|(_before, after)| after.split_once("\n  publish-images:"))
            .map(|(job, _after)| job)
            .ok_or_else(|| "release validation job could not be isolated".to_owned())?;

        for (lane, job) in [
            ("pull-request quality", ci_quality),
            ("tagged release validation", release_validate),
        ] {
            for required in [
                "runs-on: ubuntu-24.04",
                "gate-tools: \"true\"",
                "workflow-tools: \"true\"",
                "kubernetes-tools: \"true\"",
                "uses: oven-sh/setup-bun@ecf28ddc73e819eb6fa29df6b34ef8921c743461",
                "run: cargo xtask ci",
            ] {
                assert!(job.contains(required), "{lane} omitted `{required}`");
            }
            assert!(
                !job.contains("cargo xtask quality"),
                "{lane} must not bypass the shared release validation entrypoint"
            );
        }
        Ok(())
    }

    #[test]
    fn conformance_jobs_install_the_bun_version_required_by_xtask() -> Result<(), String> {
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        for (job_name, next_job) in [
            ("conformance-pinned", "openshell-adapter"),
            ("latest-nightly", ""),
        ] {
            let after = ci
                .split_once(&format!("  {job_name}:\n"))
                .map(|(_before, after)| after)
                .ok_or_else(|| format!("{job_name} job could not be isolated"))?;
            let job = if next_job.is_empty() {
                after
            } else {
                after
                    .split_once(&format!("\n  {next_job}:"))
                    .map(|(job, _after)| job)
                    .ok_or_else(|| format!("{job_name} job could not be isolated"))?
            };
            assert!(
                job.contains("uses: oven-sh/setup-bun@ecf28ddc73e819eb6fa29df6b34ef8921c743461")
                    && job.contains("bun-version-file: .bun-version"),
                "{job_name} must install the Bun version required by cargo xtask conformance"
            );
        }
        Ok(())
    }

    #[test]
    fn ci_lanes_are_gated_by_the_tested_change_class() -> Result<(), String> {
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        check_ci_change_class_contract(&ci)
    }

    // Each edit below neutralises the classifier, a lane, or the verdict
    // while leaving the workflow valid. The contract must reject every one.
    #[test]
    fn ci_change_class_contract_rejects_neutralising_workflow_edits() -> Result<(), String> {
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let classify_run = "          class=\"$(bash scripts/ci-change-class.sh detect)\"\n";
        let classify_shell = "        id: classify\n        shell: bash\n";
        let verdict_shell =
            "      - name: Require every lane the change class runs\n        shell: bash\n";
        let edits = [
            (
                "class overwritten after detect",
                classify_run,
                "          class=\"$(bash scripts/ci-change-class.sh detect)\"\n          class=docs\n"
                    .to_owned(),
            ),
            (
                "detect result discarded",
                classify_run,
                "          class=\"$(bash scripts/ci-change-class.sh detect || true)\"\n".to_owned(),
            ),
            (
                "shell that ignores the verdict script",
                verdict_shell,
                "      - name: Require every lane the change class runs\n        shell: \"true {0}\"\n"
                    .to_owned(),
            ),
            (
                "verdict without an explicit shell",
                verdict_shell,
                "      - name: Require every lane the change class runs\n".to_owned(),
            ),
            (
                "shell that writes the class itself",
                classify_shell,
                "        id: classify\n        shell: \"bash -c 'echo class=docs >> $GITHUB_OUTPUT' {0}\"\n"
                    .to_owned(),
            ),
            (
                "workflow-level override variable",
                "env:\n  CARGO_TERM_COLOR: always\n",
                "env:\n  CARGO_TERM_COLOR: always\n  CI_TARGET_REF: HEAD\n".to_owned(),
            ),
            (
                "workflow-level git redirection",
                "env:\n  CARGO_TERM_COLOR: always\n",
                "env:\n  CARGO_TERM_COLOR: always\n  GIT_DIR: /tmp/elsewhere\n".to_owned(),
            ),
            (
                "workflow-level default shell",
                "env:\n  CARGO_TERM_COLOR: always\n",
                "defaults:\n  run:\n    shell: \"true {0}\"\n\nenv:\n  CARGO_TERM_COLOR: always\n"
                    .to_owned(),
            ),
            (
                "job-level environment on the classifier",
                "    name: changes\n",
                "    name: changes\n    env:\n      BASH_ENV: scripts/override.sh\n".to_owned(),
            ),
            (
                "job-level environment on the aggregate",
                "    name: pinned\n",
                "    name: pinned\n    env:\n      BASH_ENV: scripts/override.sh\n".to_owned(),
            ),
            (
                "job-level default shell on a lane",
                "    name: e2e / browser user journeys\n",
                "    name: e2e / browser user journeys\n    defaults:\n      run:\n        shell: \"true {0}\"\n"
                    .to_owned(),
            ),
            (
                "extra environment on the classify step",
                "          CI_HEAD_SHA: ${{ github.sha }}\n",
                "          CI_HEAD_SHA: ${{ github.sha }}\n          BASH_ENV: scripts/override.sh\n"
                    .to_owned(),
            ),
            (
                "continue-on-error on a lane",
                "    name: e2e / browser user journeys\n",
                "    name: e2e / browser user journeys\n    continue-on-error: true\n".to_owned(),
            ),
            (
                "continue-on-error on a lane step",
                "      - name: Install release-candidate artifacts in a clean cluster\n",
                "      - name: Install release-candidate artifacts in a clean cluster\n        continue-on-error: true\n"
                    .to_owned(),
            ),
            (
                "lane result taken from another lane",
                "POSTGRES_TLS: ${{ needs.postgres-tls.result }}",
                "POSTGRES_TLS: ${{ needs.conformance-pinned.result }}".to_owned(),
            ),
            (
                "condition that always holds",
                "    if: needs.changes.outputs.class == 'full' || needs.changes.outputs.class == 'web'\n",
                "    if: needs.changes.outputs.class == 'full' || needs.changes.outputs.class == 'web' || always()\n"
                    .to_owned(),
            ),
            (
                "reduced lane command made non-fatal",
                "        run: bash scripts/test-ci-change-class.sh\n",
                "        run: bash scripts/test-ci-change-class.sh || true\n".to_owned(),
            ),
            (
                "reduced lane exits before its last command",
                "          bash scripts/test-validate-release-version.sh\n",
                "          exit 0\n          bash scripts/test-validate-release-version.sh\n".to_owned(),
            ),
            // The release lane's image scope. The first seven narrow or
            // drop a check for a class that needs it; the rest loosen a
            // step the contract pins.
            (
                "web image scope forced for the full class",
                "        run: scripts/validate-release-artifacts.sh --build-images\n",
                "        run: scripts/validate-release-artifacts.sh --build-images --scope web\n"
                    .to_owned(),
            ),
            (
                "full image scope skipped for the full class",
                "      - name: Render the chart and build all component images\n        if: needs.changes.outputs.class != 'web'\n",
                "      - name: Render the chart and build all component images\n        if: needs.changes.outputs.class == 'web'\n"
                    .to_owned(),
            ),
            (
                "web image built for no class the lane runs",
                "      - name: Render the chart and build the web image\n        if: needs.changes.outputs.class == 'web'\n",
                "      - name: Render the chart and build the web image\n        if: needs.changes.outputs.class == 'docs'\n"
                    .to_owned(),
            ),
            (
                "web image scan skipped for the web class",
                "      - name: Enforce critical web image policy\n",
                "      - name: Enforce critical web image policy\n        if: needs.changes.outputs.class != 'web'\n"
                    .to_owned(),
            ),
            (
                "Rust image scan skipped for every class",
                "      - name: Enforce critical mint image policy\n        if: needs.changes.outputs.class != 'web'\n",
                "      - name: Enforce critical mint image policy\n        if: false\n".to_owned(),
            ),
            (
                "clean-cluster install skipped for the full class",
                "      - name: Install release-candidate artifacts in a clean cluster\n        if: needs.changes.outputs.class != 'web'\n",
                "      - name: Install release-candidate artifacts in a clean cluster\n        if: needs.changes.outputs.class == 'docs'\n"
                    .to_owned(),
            ),
            (
                "condition on a release step that runs for both scopes",
                "      - name: Enforce critical chart policy\n",
                "      - name: Enforce critical chart policy\n        if: needs.changes.outputs.class != 'web'\n"
                    .to_owned(),
            ),
            (
                "web image scope made non-fatal",
                "        run: scripts/validate-release-artifacts.sh --build-images --scope web\n",
                "        run: scripts/validate-release-artifacts.sh --build-images --scope web || true\n"
                    .to_owned(),
            ),
            (
                "continue-on-error on the web image scope",
                "      - name: Render the chart and build the web image\n",
                "      - name: Render the chart and build the web image\n        continue-on-error: true\n"
                    .to_owned(),
            ),
            (
                "web image scan pointed at another image",
                "          image-ref: steward-web:release-validation\n",
                "          image-ref: steward-web:latest\n".to_owned(),
            ),
        ];

        for (name, original, replacement) in edits {
            if ci.matches(original).count() != 1 {
                return Err(format!(
                    "the workflow edit '{name}' no longer applies to exactly one place"
                ));
            }
            let edited = ci.replacen(original, &replacement, 1);
            let outcome = std::panic::catch_unwind(|| check_ci_change_class_contract(&edited));
            if matches!(outcome, Ok(Ok(()))) {
                return Err(format!("the contract accepted a workflow with: {name}"));
            }
        }
        Ok(())
    }

    fn check_ci_change_class_contract(ci: &str) -> Result<(), String> {
        use serde_json::Value;

        fn text<'a>(value: &'a Value, key: &str, context: &str) -> Result<&'a str, String> {
            value
                .get(key)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{context} must set `{key}` to a string"))
        }

        // `needs` is a string or a list of strings.
        fn needs(job: &Value, context: &str) -> Result<BTreeSet<String>, String> {
            match job.get("needs") {
                None => Ok(BTreeSet::new()),
                Some(Value::String(one)) => Ok(BTreeSet::from([one.clone()])),
                Some(Value::Array(many)) => many
                    .iter()
                    .map(|entry| {
                        entry
                            .as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| format!("{context} has a non-string `needs` entry"))
                    })
                    .collect(),
                Some(_) => Err(format!("{context} has a malformed `needs`")),
            }
        }

        fn steps<'a>(job: &'a Value, context: &str) -> Result<&'a Vec<Value>, String> {
            job.get("steps")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("{context} must have steps"))
        }

        fn squeeze(expression: &str) -> String {
            expression.split_whitespace().collect::<Vec<_>>().join(" ")
        }

        // A lane that feeds the aggregate must report its real outcome and
        // run every step: no `continue-on-error`, and no conditional step
        // other than the scope conditions the caller models.
        fn require_blocking(
            job: &Value,
            context: &str,
            scope_conditions: &[&str],
        ) -> Result<(), String> {
            if job.get("continue-on-error").is_some() {
                return Err(format!("{context} must not set continue-on-error"));
            }
            for (index, step) in steps(job, context)?.iter().enumerate() {
                if step.get("continue-on-error").is_some() {
                    return Err(format!(
                        "{context} step {index} must not set `continue-on-error`"
                    ));
                }
                match step.get("if") {
                    None => {}
                    Some(Value::String(condition))
                        if scope_conditions.contains(&condition.as_str()) => {}
                    Some(_) => {
                        return Err(format!(
                            "{context} step {index} must not set `if` to anything but a modelled scope condition"
                        ));
                    }
                }
            }
            Ok(())
        }

        let script = fs::read_to_string(root().join("scripts/ci-change-class.sh"))
            .map_err(|error| format!("CI change classifier is required: {error}"))?;
        let xtask_source = include_str!("main.rs");

        // The workflow is parsed, so a comment or a string that merely
        // mentions a condition cannot satisfy this test.
        let workflow: Value = serde_saphyr::from_str(ci)
            .map_err(|error| format!("CI workflow is not valid YAML: {error}"))?;
        let jobs = workflow
            .get("jobs")
            .and_then(Value::as_object)
            .ok_or_else(|| "CI workflow must define jobs".to_owned())?;
        let job = |name: &str| {
            jobs.get(name)
                .ok_or_else(|| format!("CI job {name} is required"))
        };

        // Nothing outside a step may change how the classifier or the
        // verdict runs: no default shell, and no environment the scripts or
        // git would read.
        assert!(
            workflow.get("defaults").is_none(),
            "the CI workflow must not set `defaults`"
        );
        assert_eq!(
            workflow.get("env"),
            Some(&serde_json::json!({ "CARGO_TERM_COLOR": "always" })),
            "the CI workflow environment must stay exactly CARGO_TERM_COLOR"
        );
        for (name, definition) in jobs {
            assert!(
                definition.get("defaults").is_none(),
                "CI job {name} must not set `defaults`"
            );
        }
        let checkout = "actions/checkout@de0fac2e4500dabe0009e67214ff5f5447ce83dd";

        // The lane table in the classifier script is the single definition of
        // what each class runs.
        let table = script
            .split_once("\nLANES='\n")
            .and_then(|(_before, after)| after.split_once("\n'\n"))
            .map(|(table, _after)| table)
            .ok_or_else(|| "the classifier lane table could not be isolated".to_owned())?;
        let classes = ["full", "web", "docs"];
        let mut lanes = Vec::new();
        for row in table.lines() {
            let columns = row.split_whitespace().collect::<Vec<_>>();
            let [lane, expectations @ ..] = columns.as_slice() else {
                return Err(format!("malformed lane table row: {row}"));
            };
            if expectations.len() != classes.len()
                || expectations
                    .iter()
                    .any(|expectation| !matches!(*expectation, "run" | "skip"))
            {
                return Err(format!("malformed lane table row: {row}"));
            }
            let running = classes
                .iter()
                .zip(expectations)
                .filter(|(_class, expectation)| **expectation == "run")
                .map(|(class, _expectation)| *class)
                .collect::<Vec<_>>();
            if running.is_empty() {
                return Err(format!("lane {lane} runs for no class"));
            }
            lanes.push((*lane, running));
        }
        let lane_names = lanes
            .iter()
            .map(|(lane, _running)| (*lane).to_owned())
            .collect::<BTreeSet<_>>();
        assert_eq!(lane_names.len(), lanes.len(), "lane table repeats a lane");

        // Every job is the classifier, the aggregate, the informational
        // nightly lane, or a lane the table describes. A new job cannot be
        // added without deciding which classes run it.
        let mut expected_jobs = lane_names.clone();
        expected_jobs.extend(["changes", "pinned", "latest-nightly"].map(str::to_owned));
        assert_eq!(
            jobs.keys().cloned().collect::<BTreeSet<_>>(),
            expected_jobs,
            "every CI job must appear in the classifier lane table"
        );
        let first_job = ci
            .split_once("\njobs:\n")
            .map(|(_before, after)| after)
            .and_then(|after| {
                after
                    .lines()
                    .find(|line| line.starts_with("  ") && !line.trim_start().starts_with('#'))
            })
            .ok_or_else(|| "CI workflow jobs could not be isolated".to_owned())?;
        assert_eq!(
            first_job, "  changes:",
            "the change classifier must be the first CI job"
        );

        // The classifier runs unconditionally and passes event data to the
        // script only through the environment.
        let changes = job("changes")?;
        for forbidden in [
            "if",
            "needs",
            "continue-on-error",
            "env",
            "container",
            "services",
            "strategy",
        ] {
            assert!(
                changes.get(forbidden).is_none(),
                "the change classifier must not set `{forbidden}`"
            );
        }
        require_blocking(changes, "the change classifier", &[])?;
        assert_eq!(
            changes.pointer("/outputs/class").and_then(Value::as_str),
            Some("${{ steps.classify.outputs.class }}"),
            "the change classifier must publish the class"
        );
        let change_steps = steps(changes, "the change classifier")?;
        assert_eq!(change_steps.len(), 2, "the change classifier has two steps");
        // The full history makes the base commit reachable.
        assert_eq!(
            change_steps[0],
            serde_json::json!({
                "name": "Check out repository",
                "uses": checkout,
                "with": { "fetch-depth": 0, "persist-credentials": false },
            }),
            "the change classifier must check out the full history with the pinned action"
        );
        let classify = &change_steps[1];
        assert_eq!(
            classify
                .as_object()
                .map(|step| step.keys().map(String::as_str).collect::<BTreeSet<_>>()),
            Some(BTreeSet::from(["name", "id", "shell", "env", "run"])),
            "the classify step must set exactly its name, id, shell, environment, and script"
        );
        assert_eq!(text(classify, "id", "the classify step")?, "classify");
        assert_eq!(
            text(classify, "shell", "the classify step")?,
            "bash",
            "the classify step must run under bash"
        );
        let expected_environment = [
            ("CI_EVENT_NAME", "${{ github.event_name }}"),
            (
                "CI_BASE_REF",
                "${{ github.event.pull_request.base.ref || github.event.merge_group.base_ref }}",
            ),
            (
                "CI_BASE_SHA",
                "${{ github.event.pull_request.base.sha || github.event.merge_group.base_sha }}",
            ),
            ("CI_HEAD_SHA", "${{ github.sha }}"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), Value::from(value)))
        .collect::<serde_json::Map<_, _>>();
        assert_eq!(
            classify.get("env"),
            Some(&Value::Object(expected_environment)),
            "the classify step must pass exactly the event name, base, and head"
        );
        assert_eq!(
            text(classify, "run", "the classify step")?,
            "set -euo pipefail\n\
             class=\"$(bash scripts/ci-change-class.sh detect)\"\n\
             echo \"class=${class}\" >> \"${GITHUB_OUTPUT}\"\n\
             echo \"Change class: \\`${class}\\`\" >> \"${GITHUB_STEP_SUMMARY}\"\n",
            "the classify step must take the class from the classifier script and nothing else"
        );

        // Each lane waits for the classifier and carries exactly the
        // condition the table implies.
        let class_condition = |class: &str| format!("needs.changes.outputs.class == '{class}'");
        let table_condition = |running: &[&str]| {
            running
                .iter()
                .map(|class| class_condition(class))
                .collect::<Vec<_>>()
                .join(" || ")
        };
        // The two step conditions the release lane may carry. The full
        // scope is "every class except web", so a class this contract does
        // not know still gets every check.
        let full_scope = "needs.changes.outputs.class != 'web'";
        let web_scope = "needs.changes.outputs.class == 'web'";
        for (lane, running) in &lanes {
            let lane_job = job(lane)?;
            let context = format!("CI job {lane}");
            assert!(
                needs(lane_job, &context)?.contains("changes"),
                "{lane} must wait for the change classifier"
            );
            // Only the release lane has steps that depend on the class.
            let scope_conditions: &[&str] = if *lane == "release-candidate" {
                &[full_scope, web_scope]
            } else {
                &[]
            };
            require_blocking(lane_job, &context, scope_conditions)?;
            let condition = squeeze(text(lane_job, "if", &context)?);
            let expected = if *lane == "release-candidate" {
                // `full` still waits for a green quality gate. `web` skips
                // that gate, so the lane must not inherit the skip.
                assert_eq!(running.as_slice(), ["full", "web"]);
                "${{ !cancelled() && ( (needs.changes.outputs.class == 'full' && \
                 needs.quality.result == 'success') || \
                 needs.changes.outputs.class == 'web' ) }}"
                    .to_owned()
            } else {
                table_condition(running)
            };
            assert_eq!(
                condition, expected,
                "{lane} must run exactly for the classes in the lane table"
            );
        }
        assert_eq!(
            needs(job("governed-connections")?, "governed-connections")?,
            BTreeSet::from(["changes".to_owned(), "quality".to_owned()]),
            "governed connections must wait for the quality gate's artifacts"
        );
        assert_eq!(
            needs(job("release-candidate")?, "release-candidate")?,
            BTreeSet::from(["changes".to_owned(), "quality".to_owned()]),
            "the release-candidate lane must wait for the quality gate"
        );

        // The release lane narrows its image scope for the `web` class and
        // for nothing else. The scopes are the table in the release
        // validation script; every step, command, and condition is pinned
        // here, so a scan or an install cannot be dropped or made
        // conditional without changing this test.
        let release_validation =
            fs::read_to_string(root().join("scripts/validate-release-artifacts.sh"))
                .map_err(|error| format!("release artifact validation is required: {error}"))?;
        let image_table = release_validation
            .split_once("\nIMAGE_STEPS='\n")
            .and_then(|(_before, after)| after.split_once("\n'\n"))
            .map(|(table, _after)| table)
            .ok_or_else(|| "the release image step table could not be isolated".to_owned())?;
        let mut web_scope_steps = Vec::new();
        // Each image the lane builds, and whether the web scope builds it.
        let mut images = Vec::new();
        for row in image_table.lines() {
            let columns = row.split_whitespace().collect::<Vec<_>>();
            let [step, in_full, in_web] = columns.as_slice() else {
                return Err(format!("malformed image step table row: {row}"));
            };
            assert_eq!(
                *in_full, "run",
                "the full scope must run every image step, including {step}"
            );
            let in_web = match *in_web {
                "run" => true,
                "skip" => false,
                _ => return Err(format!("malformed image step table row: {row}")),
            };
            if in_web {
                web_scope_steps.push(*step);
            }
            if let Some(image) = step.strip_prefix("image:") {
                images.push((image, in_web));
            }
        }
        assert_eq!(
            web_scope_steps,
            ["image:web", "smoke:web"],
            "the web scope must build and smoke-test the web image, and only that image"
        );
        let release = job("release-candidate")?;
        for forbidden in ["env", "container", "services", "strategy"] {
            assert!(
                release.get(forbidden).is_none(),
                "the release-candidate lane must not set `{forbidden}`"
            );
        }
        let trivy = "aquasecurity/trivy-action@a9c7b0f06e461e9d4b4d1711f154ee024b8d7ab8";
        let mut expected_release_steps = vec![
            serde_json::json!({
                "name": "Check out repository",
                "uses": checkout,
                "with": { "persist-credentials": false },
            }),
            serde_json::json!({
                "name": "Pull Docker Hub images through mirror.gcr.io",
                "uses": "./.github/actions/docker-hub-mirror",
            }),
            serde_json::json!({
                "name": "Install Helm",
                "uses": "./.github/actions/setup-tools",
                "with": { "kubernetes-tools": "true", "workflow-tools": "true" },
            }),
            serde_json::json!({
                "name": "Lint privileged workflows and release scripts",
                "run": "cargo xtask workflow-lint",
            }),
            serde_json::json!({
                "name": "Lint exact core and complete source-chart profiles",
                "run": "bash scripts/customer-core-install-e2e.sh --lint-source-chart charts/steward",
            }),
            serde_json::json!({
                "name": "Render the chart and build all component images",
                "if": full_scope,
                "run": "scripts/validate-release-artifacts.sh --build-images",
            }),
            serde_json::json!({
                "name": "Render the chart and build the web image",
                "if": web_scope,
                "run": "scripts/validate-release-artifacts.sh --build-images --scope web",
            }),
            serde_json::json!({
                "name": "Prepare chart vulnerability scan",
                "run": "set -euo pipefail\n\
                        version=\"$(awk '$1 == \"version:\" { print $2; exit }' charts/steward/Chart.yaml)\"\n\
                        mkdir -p target/release-candidate/chart\n\
                        helm package charts/steward --destination target/release-candidate \\\n  \
                        --version \"$version\" --app-version \"$version\"\n\
                        tar -xzf \"target/release-candidate/steward-$version.tgz\" \\\n  \
                        -C target/release-candidate/chart\n",
            }),
            // Runs no Steward image and reads no repository file a `web`
            // change set can touch.
            serde_json::json!({
                "name": "Verify Gateway API backend TLS with Envoy Gateway",
                "if": full_scope,
                "run": "scripts/steward-gateway-backend-tls-e2e.sh",
            }),
        ];
        // Every image a scope builds is scanned in that scope, under the
        // same policy, and no scan refers to an image the scope did not
        // build.
        for (image, in_web) in &images {
            let label = match *image {
                "bridge" => "connections bridge",
                "trigger-receiver" => "trigger receiver",
                other => other,
            };
            let mut scan = serde_json::json!({
                "name": format!("Enforce critical {label} image policy"),
                "uses": trivy,
                "with": {
                    "image-ref": format!("steward-{image}:release-validation"),
                    "format": "table",
                    "exit-code": "1",
                    "severity": "CRITICAL",
                },
            });
            if !in_web {
                scan["if"] = Value::from(full_scope);
            }
            expected_release_steps.push(scan);
        }
        expected_release_steps.extend([
            serde_json::json!({
                "name": "Enforce critical chart policy",
                "uses": trivy,
                "with": {
                    "scan-type": "fs",
                    "scan-ref": "target/release-candidate/chart",
                    "format": "table",
                    "exit-code": "1",
                    "severity": "CRITICAL",
                },
            }),
            // Needs every Rust image, and installs the core profile, which
            // does not deploy the web image.
            serde_json::json!({
                "name": "Install release-candidate artifacts in a clean cluster",
                "if": full_scope,
                "run": "bash scripts/release-candidate-acceptance.sh",
            }),
        ]);
        assert_eq!(
            steps(release, "release-candidate")?,
            &expected_release_steps,
            "the release-candidate lane must run exactly these steps under exactly these scopes"
        );

        let nightly = job("latest-nightly")?;
        assert_eq!(
            squeeze(text(nightly, "if", "latest-nightly")?),
            class_condition("full"),
            "the informational nightly lane runs only for the full class"
        );

        // The reduced lane runs every gate that reads documentation or
        // browser-presentation sources, including the classifier tests.
        let reduced = job("quality-reduced")?;
        assert!(
            reduced.get("env").is_none() && reduced.get("container").is_none(),
            "the reduced quality lane must not set a job environment or container"
        );
        let mut reduced_commands = Vec::new();
        for step in steps(reduced, "quality-reduced")? {
            assert!(
                step.get("shell").is_none() && step.get("env").is_none(),
                "the reduced quality lane steps must use the default shell and environment"
            );
            if let Some(command) = step.get("run").and_then(Value::as_str) {
                reduced_commands.push(command);
            }
        }
        assert_eq!(
            reduced_commands,
            [
                "rustup toolchain install 1.95.0 --profile minimal",
                "cargo xtask workflow-lint",
                "cargo xtask check-neutrality",
                "cargo xtask check-secrets",
                "cargo test -p xtask",
                "bash scripts/test-validate-release-version.sh\n\
                 bash scripts/validate-release-version.sh\n",
                "bash scripts/test-ci-change-class.sh",
            ],
            "the reduced quality lane must run exactly these commands"
        );

        // The aggregate always reports, waits for exactly the classifier and
        // the lanes, and hands each lane's own result to the verdict.
        let pinned = job("pinned")?;
        assert_eq!(
            text(pinned, "if", "pinned")?,
            "always()",
            "the pinned aggregate must report for every run"
        );
        require_blocking(pinned, "pinned", &[])?;
        for forbidden in ["env", "container", "services", "strategy"] {
            assert!(
                pinned.get(forbidden).is_none(),
                "the pinned aggregate must not set `{forbidden}`"
            );
        }
        let mut expected_needs = lane_names.clone();
        expected_needs.insert("changes".to_owned());
        assert_eq!(
            needs(pinned, "pinned")?,
            expected_needs,
            "the pinned aggregate must wait for the classifier and every lane, and nothing else"
        );
        let variable = |lane: &str| match lane {
            "conformance-pinned" => "CONFORMANCE".to_owned(),
            other => other.replace('-', "_").to_uppercase(),
        };
        let mut expected_environment = serde_json::Map::new();
        expected_environment.insert(
            "CHANGE_CLASS".to_owned(),
            Value::from("${{ needs.changes.outputs.class }}"),
        );
        expected_environment.insert(
            "CHANGES".to_owned(),
            Value::from("${{ needs.changes.result }}"),
        );
        let mut expected_run = String::from(
            "set -euo pipefail\nbash scripts/ci-change-class.sh verdict \"${CHANGE_CLASS}\" \"${CHANGES}\"",
        );
        for (lane, _running) in &lanes {
            let name = variable(lane);
            expected_environment.insert(
                name.clone(),
                Value::from(format!("${{{{ needs.{lane}.result }}}}")),
            );
            expected_run.push_str(&format!(" \\\n  \"{lane}=${{{name}}}\""));
        }
        expected_run.push('\n');
        let [pinned_checkout, verdict] = steps(pinned, "pinned")?.as_slice() else {
            return Err("the pinned aggregate must be a checkout and one script step".to_owned());
        };
        assert_eq!(
            *pinned_checkout,
            serde_json::json!({
                "name": "Check out repository",
                "uses": checkout,
                "with": { "persist-credentials": false },
            }),
            "the pinned aggregate must check out with the pinned action"
        );
        assert_eq!(
            verdict
                .as_object()
                .map(|step| step.keys().map(String::as_str).collect::<BTreeSet<_>>()),
            Some(BTreeSet::from(["name", "shell", "env", "run"])),
            "the verdict step must set exactly its name, shell, environment, and script"
        );
        assert_eq!(
            text(verdict, "shell", "the pinned verdict step")?,
            "bash",
            "the verdict step must run under bash"
        );
        assert_eq!(
            verdict.get("env"),
            Some(&Value::Object(expected_environment)),
            "the pinned aggregate must read each lane's own result, and nothing else"
        );
        assert_eq!(
            text(verdict, "run", "the pinned verdict step")?,
            expected_run,
            "the pinned aggregate must pass every lane's own result to the verdict"
        );

        assert!(
            xtask_source.contains("run(\"bash\", &[\"scripts/test-ci-change-class.sh\"])?;"),
            "cargo xtask ci must run the change classifier tests"
        );
        assert!(
            xtask_source
                .contains("run(\"bash\", &[\"scripts/test-validate-release-artifacts.sh\"])?;"),
            "cargo xtask ci must run the release validation scope tests"
        );

        Ok(())
    }

    #[test]
    fn every_xtask_process_is_created_after_a_version_check() -> Result<(), String> {
        let sources = [
            "lib.rs",
            "m1_contracts.rs",
            "main.rs",
            "process.rs",
            "storage.rs",
        ]
        .map(|name| {
            fs::read_to_string(root().join("xtask/src").join(name))
                .map_err(|error| format!("xtask source {name} is required: {error}"))
        })
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let xtask = sources.join("\n");
        let constructor = ["Command", "::new("].concat();
        assert_eq!(
            xtask.matches(&constructor).count(),
            2,
            "external processes must be created only by require_tool_version or checked_command"
        );
        assert!(
            xtask.contains("fn checked_command(program: &str) -> Result<Command, String>")
                && xtask.contains("require_executed_tool_version(program)?;"),
            "checked_command must fail closed through require_executed_tool_version"
        );
        Ok(())
    }

    #[test]
    fn production_release_contract_is_complete_and_fail_closed() -> Result<(), String> {
        let chart = root().join("charts/steward");
        let values = fs::read_to_string(chart.join("values.yaml"))
            .map_err(|error| format!("published Steward chart values are required: {error}"))?;
        let schema = fs::read_to_string(chart.join("values.schema.json"))
            .map_err(|error| format!("published Steward values schema is required: {error}"))?;
        serde_json::from_str::<serde_json::Value>(&schema)
            .map_err(|error| format!("published Steward values schema is invalid JSON: {error}"))?;
        let templates = fs::read_to_string(chart.join("templates/all.yaml")).map_err(|error| {
            format!("published Steward Kubernetes templates are required: {error}")
        })?;
        let crd = fs::read_to_string(chart.join("crds/agentruntimes.yaml"))
            .map_err(|error| format!("published Steward CRD is required: {error}"))?;
        let generated_crd =
            fs::read_to_string(root().join("manifests/agents.apelogic.ai_agentruntimes.yaml"))
                .map_err(|error| format!("failed to read generated AgentRuntime CRD: {error}"))?;
        let workflow = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("published Steward release workflow is required: {error}"))?;
        let ci = fs::read_to_string(root().join(".github/workflows/ci.yml"))
            .map_err(|error| format!("Steward CI workflow is required: {error}"))?;
        let release_validation = fs::read_to_string(
            root().join("scripts/validate-release-artifacts.sh"),
        )
        .map_err(|error| format!("release artifact validation script is required: {error}"))?;
        let setup_tools = fs::read_to_string(root().join(".github/actions/setup-tools/action.yml"))
            .map_err(|error| format!("Steward CI tool installer is required: {error}"))?;
        let provider_profiles = [
            "config/s1/provider-profile.yaml",
            "config/s5/tool-provider-profile.yaml",
        ]
        .map(|path| {
            fs::read_to_string(root().join(path))
                .map_err(|error| format!("pinned provider profile {path} is required: {error}"))
        })
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        let container = fs::read_to_string(root().join("build/package.Dockerfile"))
            .map_err(|error| format!("production container build is required: {error}"))?;
        let bridge_container = fs::read_to_string(
            root().join("build/connections-bridge.Dockerfile"),
        )
        .map_err(|error| format!("Connections bridge sandbox image build is required: {error}"))?;
        let controller_binary =
            fs::read_to_string(root().join("bins/steward-controller/src/main.rs"))
                .map_err(|error| format!("Steward controller source is required: {error}"))?;

        for required in [
            "apiserver:",
            "controller:",
            "mint:",
            "browserAuth:",
            "digest:",
            "pullPolicy:",
        ] {
            assert!(
                values.contains(required),
                "chart values are missing {required}"
            );
            assert!(
                schema.contains(required.trim_end_matches(':')),
                "values schema is missing {required}"
            );
        }
        for required in [
            "kind: ServiceAccount",
            "name: {{ include \"steward.apiserverName\" . }}",
            "name: {{ include \"steward.controllerName\" . }}",
            "name: {{ include \"steward.mintName\" . }}",
            "failurePolicy: Fail",
            "kind: Certificate",
            ".Values.spire.csiDriver",
            "kind: NetworkPolicy",
            "kind: ClusterSPIFFEID",
            ".Values.runtimeNamespaces",
            "kind: RoleBinding",
            "STEWARD_GOOGLE_OIDC_CLIENT_ID",
            "STEWARD_GOOGLE_OIDC_CLIENT_SECRET",
            ".Values.browserAuth.enabled",
        ] {
            assert!(
                templates.contains(required),
                "chart templates are missing {required}"
            );
        }
        assert!(
            values.contains("csiDriver: csi.spiffe.io"),
            "the SPIRE CSI driver must be enabled by default"
        );
        assert!(
            crd.contains("kind: CustomResourceDefinition"),
            "the published chart must install the AgentRuntime CRD"
        );
        assert_eq!(
            crd, generated_crd,
            "the chart CRD must be byte-identical to the generated manifest"
        );
        for binary in [
            "bins/steward-apiserver/src/main.rs",
            "bins/steward-controller/src/main.rs",
        ] {
            let source = fs::read_to_string(root().join(binary))
                .map_err(|error| format!("failed to inspect {binary}: {error}"))?;
            assert!(
                source.contains("PemObject"),
                "{binary} must accept cert-manager's PEM certificate and key files"
            );
        }
        assert!(
            templates.contains("{{- if .Values.web.enabled }}")
                && templates.contains("kind: Ingress"),
            "the same-origin Ingress must remain opt-in with the web workload"
        );
        let global_roles = templates
            .split("kind: ClusterRoleBinding")
            .next()
            .ok_or_else(|| "global ClusterRoles are missing".to_owned())?;
        assert!(
            !global_roles.contains("resources: [\"secrets\"]"),
            "globally bound ClusterRoles must never grant Secret access"
        );
        assert!(
            values.contains("runtimeNamespaces: []"),
            "runtime Secret access must default to no authorized namespaces"
        );
        assert!(
            templates.contains("spiffeIDTemplate: spiffe://{{ .Values.config.mint.spiffeTrustDomain }}{{ .Values.spire.identityPath }}"),
            "Mint ClusterSPIFFEID must bind the configured trust domain and identity path"
        );
        for required in [
            "className: {{ .Values.spire.className }}",
            "name: steward-openshell-sandboxes",
            "spiffe://{{ .Values.config.mint.spiffeTrustDomain }}/openshell/sandbox/",
            "openshell.io/sandbox-id",
            "openshell.ai/managed-by: openshell",
        ] {
            assert!(
                templates.contains(required),
                "governed chart is missing the stock OpenShell 0.0.98 SPIFFE registration contract: {required}"
            );
        }
        assert!(
            values.contains("identityPath: /steward/mint"),
            "Mint must use the stable /steward/mint SPIFFE identity by default"
        );
        for provider_value in ["audience: steward-mcp", "allowedScopes: mcp inference"] {
            assert!(
                values.contains(provider_value),
                "chart Mint defaults must match the tested provider contract: missing {provider_value}"
            );
        }
        for provider_profile in provider_profiles {
            for provider_value in ["audience: steward-mcp", "scopes: [mcp]"] {
                assert!(
                    provider_profile.contains(provider_value),
                    "pinned provider profile is missing {provider_value}"
                );
            }
        }
        let apiserver = templates
            .split("kind: Deployment")
            .nth(1)
            .ok_or_else(|| "apiserver Deployment template is missing".to_owned())?;
        let controller = templates
            .split("kind: Deployment")
            .nth(2)
            .ok_or_else(|| "controller Deployment template is missing".to_owned())?;
        let mint = templates
            .split("kind: Deployment")
            .nth(3)
            .ok_or_else(|| "mint Deployment template is missing".to_owned())?;
        assert!(!apiserver.contains(".Values.secrets.mint"));
        assert!(!apiserver.contains(".Values.secrets.litellm"));
        assert!(!controller.contains(".Values.secrets.mint"));
        assert!(
            controller.contains("STEWARD_JIRA_TOKEN")
                && controller.contains("STEWARD_JIRA_BASE_URL")
                && controller.contains("STEWARD_JIRA_PROJECT_KEY")
                && controller.contains("STEWARD_JIRA_ACCOUNT_EMAIL")
                && controller.contains(".Values.secrets.jira"),
            "the Task approval outbox dispatcher must receive only the Jira decision-channel configuration"
        );
        assert!(
            apiserver.contains("STEWARD_TASK_INFERENCE_ENDPOINT"),
            "the Codex execution adapter must receive its deployment-owned inference endpoint"
        );
        assert!(!mint.contains(".Values.secrets.database"));
        assert!(!mint.contains(".Values.secrets.jira"));
        assert!(!mint.contains(".Values.secrets.litellm"));
        for artifact in [
            "apiserver.digest",
            "controller.digest",
            "mint.digest",
            "trigger-receiver.digest",
            "bridge.digest",
            "bridge-attestation-bundle.jsonl",
            "gh attestation download",
            "--predicate-type https://slsa.dev/provenance/v1",
            "Bridge signer identity:",
            "Bridge source repository:",
            "Bridge source commit:",
            "helm-chart.digest",
        ] {
            assert!(
                workflow.contains(artifact),
                "release workflow must record {artifact}"
            );
        }
        assert!(
            workflow.contains(
                "triggerReceiver: {reference: ($image_repository + \":\" + $version + \"-trigger-receiver\"), digest: $trigger_receiver_digest}"
            ),
            "release handoff must map the trigger receiver digest to images.triggerReceiver"
        );
        assert!(
            values.contains("connectionsBridge:")
                && values.contains("artifactTrust:")
                && values.contains("mode: github-attestation")
                && values.contains("mcpGatewayOrigin")
                && values.contains("mcpGatewayVersion")
                && schema.contains("connectionsBridge"),
            "governed Connections chart values must require the controller-owned MCP-GW origin"
        );
        assert!(
            controller.contains("connections-bridge-attestation"),
            "Connections bridge controller must mount the immutable provenance bundle"
        );
        for trust_contract in [
            "github-attestation",
            "operator-pinned",
            "STEWARD_CONNECTIONS_BRIDGE_ARTIFACT_TRUST_MODE",
        ] {
            assert!(
                controller.contains(trust_contract)
                    || schema.contains(trust_contract)
                    || values.contains(trust_contract),
                "Connections bridge artifact-trust contract is missing {trust_contract}"
            );
        }
        assert!(
            controller.contains("STEWARD_CONNECTIONS_MCP_GW_ORIGIN")
                && controller.contains("STEWARD_CONNECTIONS_MCP_GW_VERSION"),
            "Connections bridge controller must receive the server-owned MCP-GW origin and pinned version"
        );
        for isolated_bridge_configuration in [
            "STEWARD_STABLE_BRIDGE_IMAGE",
            "STEWARD_STABLE_BRIDGE_MCP_GW_ORIGIN",
            "STEWARD_CONNECTIONS_BRIDGE_IMAGE",
            "STEWARD_CONNECTIONS_MCP_GW_ORIGIN",
        ] {
            assert!(
                controller_binary.contains(isolated_bridge_configuration),
                "controller must preserve the independent stable and governed Connections bridge configuration: missing {isolated_bridge_configuration}"
            );
        }
        assert!(
            workflow.matches("exit-code: \"1\"").count() >= 2,
            "image and chart vulnerability scans must fail releases on critical findings"
        );
        assert_eq!(
            container.matches("FROM ").count(),
            2,
            "production images must use a build stage and a minimal runtime stage"
        );
        assert_eq!(
            container.matches("@sha256:").count(),
            2,
            "every production image base must be pinned by digest"
        );
        assert!(
            container.contains("USER 65532:65532"),
            "production images must run as a numeric non-root user"
        );
        assert!(
            container.contains("--bin steward-trigger-receiver"),
            "the production package must build the trigger receiver binary"
        );
        for required in [
            "FROM ubuntu:24.04@sha256:",
            "apt-get install --yes --no-install-recommends iproute2",
            "rm -rf /var/lib/apt/lists/*",
            "test -x /bin/cat",
            "test -x /bin/find",
            "test -x /bin/id",
            "test -x /bin/ip",
            "test -x /bin/mkdir",
            "test -x /bin/mktemp",
            "test -x /bin/rm",
            "test -x /bin/sh",
            "test -x /bin/sleep",
            "test -x /bin/tar",
            "test -x /bin/touch",
            "mkdir -p /sandbox",
            "chown 65532:65532 /sandbox",
            "USER 65532:65532",
            "/usr/local/bin/steward-connections-bridge",
        ] {
            assert!(
                bridge_container.contains(required),
                "Connections bridge sandbox image is missing required OpenShell runtime prerequisite: {required}"
            );
        }
        assert!(
            workflow.contains("${{ steps.version.outputs.version }}-${{ matrix.component }}"),
            "component tags must match the published chart contract"
        );
        assert!(
            workflow.contains(
                "          - component: trigger-receiver\n            binary: steward-trigger-receiver\n            dockerfile: build/package.Dockerfile"
            ),
            "release publication must build the exact trigger receiver binary with the shared package image"
        );
        assert!(
            workflow.contains("platforms: linux/amd64"),
            "release images must publish the supported linux/amd64 runtime platform explicitly"
        );
        assert!(
            workflow.contains("push:\n    tags:"),
            "release must run only from a version tag"
        );
        for required in [
            "release-candidate:",
            "scripts/validate-release-artifacts.sh --build-images",
            "cargo xtask workflow-lint",
        ] {
            assert!(
                ci.contains(required),
                "pull-request CI must validate release artifacts: missing {required}"
            );
        }
        for required in [
            "workflow-tools:",
            "actionlint-version:",
            "shellcheck-version:",
            "sha256sum --check",
        ] {
            assert!(
                setup_tools.contains(required),
                "pinned CI workflow tools are missing {required}"
            );
        }
        for required in [
            "helm template steward",
            "docker build",
            "docker run --rm --entrypoint /bin/sh",
            "command -v tar",
            "command -v ip",
            "test -w /sandbox",
            "test \"$(id -u)\" = \"65532\"",
        ] {
            assert!(
                release_validation.contains(required),
                "release validation must exercise artifact construction: missing {required}"
            );
        }
        for required in [
            "steward-mint:release-validation",
            "--network none",
            "KUBECONFIG=/run/steward-release/kubeconfig",
            "Could not automatically determine the process-level CryptoProvider",
            "OpenShell identity discovery failed",
        ] {
            assert!(
                release_validation.contains(required),
                "release validation must smoke-test the combined mint image startup: missing {required}"
            );
        }
        for required in [
            "smoke:trigger-receiver",
            "steward-trigger-receiver:release-validation",
            "steward.test/run-id=release-trigger-receiver-$$",
            "receiver release image must select the Rustls crypto provider before startup",
            "receiver release image did not reach TLS client construction",
        ] {
            assert!(
                release_validation.contains(required),
                "release validation must smoke-test the trigger receiver startup: missing {required}"
            );
        }
        assert!(
            release_validation.contains("image:trigger-receiver"),
            "release validation must expose the trigger receiver image build target"
        );
        Ok(())
    }

    struct TestRepository {
        path: PathBuf,
    }

    impl TestRepository {
        fn create() -> Result<Self, String> {
            for _ in 0..1_024 {
                let nonce = NEXT_REPOSITORY_ID.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("steward-migration-{}-{nonce}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Ok(Self { path }),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        return Err(format!("failed to create {}: {error}", path.display()));
                    }
                }
            }

            Err("failed to allocate a unique migration test repository".to_owned())
        }
    }

    impl Drop for TestRepository {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.path)
                && error.kind() != ErrorKind::NotFound
            {
                eprintln!(
                    "warning: failed to remove test repository {}: {error}",
                    self.path.display()
                );
            }
        }
    }

    fn test_git_command(repository: &Path, arguments: &[&str]) -> Result<Command, String> {
        let mut command = git_command_in_repository(repository)?;
        command
            .args(["-c", "commit.gpgsign=false"])
            .args(arguments)
            .env("GIT_CONFIG_GLOBAL", repository.join(".gitconfig-disabled"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        Ok(command)
    }

    fn git(repository: &Path, arguments: &[&str]) -> Result<(), String> {
        let output = test_git_command(repository, arguments)?
            .output()
            .map_err(|error| format!("failed to run git {}: {error}", arguments.join(" ")))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "git {} failed: {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stderr)
            ))
        }
    }

    #[test]
    fn migration_test_git_isolates_signing_configuration() -> Result<(), String> {
        let repository = TestRepository::create()?;
        let command = test_git_command(&repository.path, &["commit"])?;
        let arguments = command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let expected_global = repository.path.join(".gitconfig-disabled");
        let global_config = command
            .get_envs()
            .find(|(key, _value)| *key == "GIT_CONFIG_GLOBAL")
            .and_then(|(_key, value)| value);
        let no_system_config = command
            .get_envs()
            .find(|(key, _value)| *key == "GIT_CONFIG_NOSYSTEM")
            .and_then(|(_key, value)| value);

        assert_eq!(
            arguments,
            ["-c", "commit.gpgsign=false", "commit"],
            "fixture commits must disable signing explicitly"
        );
        assert_eq!(
            global_config,
            Some(expected_global.as_os_str()),
            "fixture Git commands must not inherit global configuration"
        );
        assert_eq!(
            no_system_config,
            Some(std::ffi::OsStr::new("1")),
            "fixture Git commands must not inherit system configuration"
        );
        for variable in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_QUARANTINE_PATH",
            "GIT_NAMESPACE",
            "GIT_PREFIX",
        ] {
            let value = command
                .get_envs()
                .find(|(key, _value)| *key == variable)
                .map(|(_key, value)| value);
            assert_eq!(
                value,
                Some(None),
                "fixture Git commands must clear inherited {variable}"
            );
        }
        Ok(())
    }

    #[test]
    fn conformance_requires_exactly_one_executed_test() {
        let rust_green =
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out";
        let green = format!("G-2 upstream result: 1 passed; 0 failed; 0 skipped\n{rust_green}");
        assert!(
            validate_conformance_test_result(&green).is_ok(),
            "one executed upstream negative test and one Rust wrapper must be accepted as evidence"
        );
        assert!(
            validate_conformance_test_result(rust_green).is_err(),
            "a passing Rust wrapper without an executed Bun test must not count as evidence"
        );
        assert!(
            validate_conformance_test_result("G-2 upstream result: 1 passed; 0 failed; 0 skipped")
                .is_err(),
            "an upstream sentinel without its Rust wrapper must not count as evidence"
        );
        let duplicate = format!(
            "G-2 upstream result: 1 passed; 0 failed; 0 skipped\nG-2 upstream result: 1 passed; 0 failed; 0 skipped\n{rust_green}"
        );
        assert!(
            validate_conformance_test_result(&duplicate).is_err(),
            "duplicate upstream summaries must not count as exact evidence"
        );

        for invalid in [
            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out",
            "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out",
            "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
        ] {
            let output = format!("G-2 upstream result: 1 passed; 0 failed; 0 skipped\n{invalid}");
            assert!(
                validate_conformance_test_result(&output).is_err(),
                "zero, ignored, filtered, or duplicate tests must not count as evidence: {invalid}"
            );
        }
    }

    #[test]
    fn poc_api_projects_only_its_tls_material() -> Result<(), String> {
        let manifest_path = root().join("config/poc/api-stack.yaml");
        let content = fs::read_to_string(&manifest_path)
            .map_err(|error| format!("failed to read {}: {error}", manifest_path.display()))?;
        let api_deployment = content
            .split("\n---\n")
            .map(serde_saphyr::from_str::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("failed to parse {}: {error}", manifest_path.display()))?
            .into_iter()
            .find(|document| {
                document
                    .pointer("/kind")
                    .and_then(serde_json::Value::as_str)
                    == Some("Deployment")
                    && document
                        .pointer("/metadata/name")
                        .and_then(serde_json::Value::as_str)
                        == Some("steward-poc-api")
            })
            .ok_or_else(|| "PoC API Deployment is missing".to_owned())?;
        let projected_keys = api_deployment
            .pointer("/spec/template/spec/volumes")
            .and_then(serde_json::Value::as_array)
            .and_then(|volumes| {
                volumes.iter().find(|volume| {
                    volume.get("name").and_then(serde_json::Value::as_str) == Some("secrets")
                })
            })
            .and_then(|volume| volume.pointer("/secret/items"))
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        item.get("key")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        assert_eq!(
            projected_keys,
            ["tls-cert.der", "tls-key.der"],
            "the API pod must not receive the mint signing key, LiteLLM master key, or introspection credential"
        );
        Ok(())
    }

    #[test]
    fn g1_github_api_probe_uses_a_non_secret_user_agent() -> Result<(), String> {
        let script_path = root().join("scripts/g1-upstream-conformance-inside.sh");
        let script = fs::read_to_string(&script_path)
            .map_err(|error| format!("failed to read {}: {error}", script_path.display()))?;
        assert!(
            script.contains("-H 'User-Agent: steward-conformance/1.0' https://api.github.com/zen"),
            "the public G-1 GitHub API probe must identify itself without adding a credential"
        );
        Ok(())
    }

    #[test]
    fn g1_requires_the_explicit_default_deny_response() -> Result<(), String> {
        let script_path = root().join("scripts/g1-upstream-conformance-inside.sh");
        let script = fs::read_to_string(&script_path)
            .map_err(|error| format!("failed to read {}: {error}", script_path.display()))?;
        assert!(
            script.contains(
                "curl -sS --max-time 20 -H 'User-Agent: steward-conformance/1.0' https://api.github.com/zen"
            ),
            "the allowed probe must treat an upstream HTTP response as reachable without curl --fail"
        );
        assert!(
            script.contains(
                "curl -sS --max-time 10 --output /dev/null --write-out '%{http_connect}' https://docs.rs"
            ),
            "the forbidden HTTPS probe must retain the proxy CONNECT status for an explicit denial assertion"
        );
        assert!(
            script.contains(
                "if [[ \"${denied_exit}\" -ne 56 || \"${denied_connect_status}\" != \"403\" ]]; then"
            ),
            "G-1 must pass only on curl's failed CONNECT exit paired with OpenShell's explicit 403 denial"
        );
        Ok(())
    }

    #[test]
    fn g1_exercises_exact_governed_routes_and_refuses_escapes() -> Result<(), String> {
        let script_path = root().join("scripts/g1-upstream-conformance-inside.sh");
        let script = fs::read_to_string(&script_path)
            .map_err(|error| format!("failed to read {}: {error}", script_path.display()))?;

        for (method, path, status) in [
            ("POST", "/mcp", 501),
            ("DELETE", "/mcp", 501),
            ("GET", "/connections/github/status", 404),
            ("GET", "/oauth/github/status", 404),
            ("POST", "/oauth/github/start", 501),
            ("POST", "/oauth/github/disconnect", 501),
            ("POST", "/cli/run", 501),
            ("POST", "/shell/run", 501),
        ] {
            assert!(
                script.contains(&format!("method: {method}\n              path: {path}")),
                "G-1 must configure the exact {method} {path} route"
            );
            assert!(
                script.contains(&format!("assert_allowed_route {method} {path} {status}")),
                "G-1 must prove that the exact {method} {path} route reaches the controlled upstream"
            );
        }

        for refused_probe in [
            "assert_denied_route POST /cli/run/extra",
            "assert_denied_route GET /cli/run",
            "assert_denied_route POST /cli/other",
            "assert_denied_route POST /cli/jobs",
            "assert_denied_route POST /shell/jobs",
            "assert_denied_route GET /connections/github/status/extra",
            "assert_denied_route GET /connections/github/other",
            "assert_denied_route POST /connections/github/status",
            "assert_denied_route GET /oauth/github/start",
        ] {
            assert!(
                script.contains(refused_probe),
                "G-1 must retain the route escape probe: {refused_probe}"
            );
        }
        assert!(
            script.contains("assert_upstream_rejects_query POST '/cli/run?escape=1'"),
            "G-1 must prove that the endpoint rejects an unexpected query on an allowed route"
        );
        assert!(
            script.contains("https://docs.rs"),
            "G-1 must retain an alternate-host escape probe"
        );
        Ok(())
    }

    #[test]
    fn migration_diff_accepts_a_divergent_base() -> Result<(), String> {
        let repository = TestRepository::create()?;
        git(&repository.path, &["init", "--initial-branch=main"])?;
        git(
            &repository.path,
            &["config", "user.email", "alice@example.com"],
        )?;
        git(&repository.path, &["config", "user.name", "alice"])?;
        fs::write(repository.path.join("README.md"), "base\n")
            .map_err(|error| format!("failed to write base fixture: {error}"))?;
        git(&repository.path, &["add", "README.md"])?;
        git(&repository.path, &["commit", "-m", "base"])?;

        git(&repository.path, &["switch", "-c", "feature"])?;
        fs::create_dir(repository.path.join("migrations"))
            .map_err(|error| format!("failed to create migration fixture directory: {error}"))?;
        fs::write(
            repository.path.join("migrations/0001_feature.sql"),
            "select 1;\n",
        )
        .map_err(|error| format!("failed to write migration fixture: {error}"))?;
        git(&repository.path, &["add", "migrations/0001_feature.sql"])?;
        git(&repository.path, &["commit", "-m", "feature"])?;

        git(&repository.path, &["switch", "main"])?;
        fs::write(repository.path.join("main.txt"), "advanced\n")
            .map_err(|error| format!("failed to write advanced-main fixture: {error}"))?;
        git(&repository.path, &["add", "main.txt"])?;
        git(&repository.path, &["commit", "-m", "advance main"])?;
        git(&repository.path, &["switch", "feature"])?;

        let changes = migration_changes(&repository.path, "main")?;

        assert!(
            changes.contains("migrations/0001_feature.sql"),
            "three-dot comparison must include the feature migration: {changes}"
        );
        Ok(())
    }

    #[test]
    fn product_compatibility_is_separate_from_the_installation_bom() -> Result<(), String> {
        let path = root().join("config/product-compatibility/v1/compatibility.json");
        let old_path = root().join("config/governed-platform/v1/compatibility.json");
        assert!(
            !old_path.exists(),
            "the source-level cross-product installation lock must remain removed"
        );
        let content = fs::read_to_string(&path)
            .map_err(|error| format!("product compatibility contract is required: {error}"))?;
        let workflow = fs::read_to_string(root().join(".github/workflows/release.yml"))
            .map_err(|error| format!("release workflow is required: {error}"))?;
        let generator =
            fs::read_to_string(root().join("crates/steward-apiserver/src/github_actions.rs"))
                .map_err(|error| format!("GitHub Actions generator is required: {error}"))?;
        let manifest = serde_json::from_str::<serde_json::Value>(&content)
            .map_err(|error| format!("product compatibility contract is invalid JSON: {error}"))?;
        assert_eq!(
            manifest
                .pointer("/schemaVersion")
                .and_then(serde_json::Value::as_str),
            Some("steward.product-compatibility/v1")
        );
        assert_eq!(
            manifest
                .pointer("/stewardVersion")
                .and_then(serde_json::Value::as_str),
            Some("0.3.36")
        );
        assert_eq!(
            manifest
                .pointer("/taskApiContract")
                .and_then(serde_json::Value::as_str),
            Some("steward.task/v2")
        );
        assert_eq!(
            manifest
                .pointer("/clientCapabilities/envelopeDigestSelector/stewardRunMinimumVersion",)
                .and_then(serde_json::Value::as_str),
            Some("0.7.0")
        );
        assert_eq!(
            manifest
                .pointer("/clientCapabilities/packagePathInvocation/stewardRunMinimumVersion",)
                .and_then(serde_json::Value::as_str),
            Some("0.8.0")
        );
        assert_eq!(
            manifest
                .pointer(
                    "/clientCapabilities/vendoredWorkflowInstallation/stewardRunMinimumVersion",
                )
                .and_then(serde_json::Value::as_str),
            Some("0.7.6")
        );
        assert_eq!(
            manifest
                .pointer("/dependencyContracts/identityPolicy")
                .and_then(serde_json::Value::as_str),
            Some("github-oidc-exchange.apelogic.io/v5")
        );
        assert_eq!(
            manifest
                .pointer("/dependencyContracts/githubConnectionAuthority")
                .and_then(serde_json::Value::as_str),
            Some("steward.connections.github/v2")
        );
        assert!(
            !content.contains("@sha256:")
                && !content.contains("\"commit\"")
                && !content.contains("\"chart\""),
            "product compatibility must not become a cross-product artifact lock"
        );
        for required in [
            "steward-product-compatibility-${version}.json",
            "productCompatibility:",
            "Attest product compatibility manifest",
            "Verify published product compatibility manifest",
            "productCompatibility.digest",
        ] {
            assert!(
                workflow.contains(required),
                "release workflow must publish and verify product contract `{required}`"
            );
        }
        for forbidden in [
            "config/governed-platform/v1/compatibility.json",
            "steward.governed-platform-compatibility/v1",
            "governedPlatformCompatibility:",
        ] {
            assert!(
                !workflow.contains(forbidden),
                "release workflow must not retain source-level installation lock `{forbidden}`"
            );
        }
        for forbidden in [
            "REVIEWED_STEWARD_RUN_WORKFLOW_COMMIT",
            "VERSIONED_STEWARD_RUN_WORKFLOW_COMMIT",
            "ghcr.io/apelogic-ai/steward-run@sha256:",
        ] {
            assert!(
                !generator.contains(forbidden),
                "workflow generator must consume BOM-backed coordinates, not `{forbidden}`"
            );
        }
        for required in [
            "workflow_repository",
            "steward_run_release_from_installation_bom",
            "envelope-digest: steward:",
        ] {
            assert!(
                generator.contains(required),
                "workflow generator must retain BOM-backed selector binding `{required}`"
            );
        }
        Ok(())
    }

    #[test]
    fn vendored_sandbox_helper_source_matches_its_pinned_release() -> Result<(), String> {
        use sha2::Digest;
        let directory = root().join("third_party/mcp-gw-sandbox-helper/cff55e2b");
        for (file, expected) in [
            (
                "sandbox-helper.ts",
                "22eca9be6fe9cb87f36a923364f19adda94a84c04c9d350c2e0f1808b4cd0589",
            ),
            (
                "shim.ts",
                "88c08c2822213311567cd2e3f319fb4fbb2ba0ce4d2eca66986689c8e924228e",
            ),
        ] {
            let bytes = fs::read(directory.join(file))
                .map_err(|error| format!("vendored sandbox helper {file} is required: {error}"))?;
            assert_eq!(
                format!("{:x}", sha2::Sha256::digest(&bytes)),
                expected,
                "vendored sandbox helper {file} must stay byte-identical to mcp-gw v0.8.2 (cff55e2b)"
            );
        }
        let readme = fs::read_to_string(directory.join("README.md"))
            .map_err(|error| format!("vendored sandbox helper README is required: {error}"))?;
        assert!(
            readme.contains("cff55e2b271273515722df0f619b9a8532b33b81"),
            "the README must record the pinned mcp-gw commit"
        );
        let license = fs::read(directory.join("LICENSE"))
            .map_err(|error| format!("vendored sandbox helper LICENSE is required: {error}"))?;
        assert_eq!(
            format!("{:x}", sha2::Sha256::digest(&license)),
            "cb1214bf664cc90a56b7584f8a758d83014ed55ff7f65cacf2078d8dea1d39b3",
            "the vendored helper must carry mcp-gw's unmodified license"
        );
        Ok(())
    }

    #[test]
    fn governed_command_helper_is_pinned_packaged_and_tested() -> Result<(), String> {
        let container = fs::read_to_string(root().join("build/codex-reference.Dockerfile"))
            .map_err(|error| format!("Codex reference runtime build is required: {error}"))?;
        let e2e = fs::read_to_string(root().join("scripts/codex-reference-runtime-e2e.sh"))
            .map_err(|error| format!("Codex reference runtime E2E is required: {error}"))?;
        let profile = fs::read_to_string(
            root().join("config/provider-profile-bundle/v1.3.0/profiles/steward-mcp-gw.json"),
        )
        .map_err(|error| format!("governed command provider profile is required: {error}"))?;
        let profile_json: serde_json::Value = serde_json::from_str(&profile)
            .map_err(|error| format!("governed command provider profile must be JSON: {error}"))?;
        let guide = fs::read_to_string(root().join("docs/installation/codex-reference-runtime.md"))
            .map_err(|error| format!("Codex reference runtime guide is required: {error}"))?;

        let curl_downloads = container.matches("curl --fail").count();
        let retried_downloads = container
            .matches(
                "curl --fail --retry 8 --retry-all-errors --retry-delay 5 --retry-max-time 300",
            )
            .count();
        assert!(
            curl_downloads > 0,
            "runtime image must download pinned artifacts"
        );
        assert_eq!(
            retried_downloads, curl_downloads,
            "every runtime artifact download must retry transport failures"
        );

        // The helper is compiled from vendored, pinned mcp-gw source in a pinned
        // Bun stage, so no prebuilt helper binary enters the image.
        assert!(
            !container.contains("apelogic-ai/mcp-gw/releases"),
            "runtime image must build the sandbox helper from source, not download a prebuilt release"
        );
        for required in [
            "ARG TARGETARCH",
            "FROM oven/bun:1.2.21@sha256:5a2011bf09364b9af658ac1e66f60d08092f4291aeefbff448d58b027734fdd0 AS sandbox-helper",
            "WORKDIR /src\nCOPY third_party/mcp-gw-sandbox-helper/cff55e2b/sandbox-helper.ts third_party/mcp-gw-sandbox-helper/cff55e2b/shim.ts ./",
            "bun build --compile --outfile /out/mcp-gw-sandbox-helper /src/sandbox-helper.ts",
            "COPY --from=sandbox-helper /out/mcp-gw-sandbox-helper /usr/local/bin/mcp-gw-sandbox-helper",
            "sha256sum --check --strict",
            "/usr/local/bin/mcp-gw-sandbox-helper",
            "/usr/local/bin/kubectl",
            "/usr/local/bin/remote-shell",
            r#"'exec /usr/local/bin/mcp-gw-sandbox-helper ${HTTPS_PROXY:+--proxy "$HTTPS_PROXY"} ${SSL_CERT_FILE:+--ca-file "$SSL_CERT_FILE"} --run-token openshell-token-grant-placeholder --cli-url "$MCP_GW_CLI_URL" --operation kubectl "$@"'"#,
            r#"'exec /usr/local/bin/mcp-gw-sandbox-helper ${HTTPS_PROXY:+--proxy "$HTTPS_PROXY"} ${SSL_CERT_FILE:+--ca-file "$SSL_CERT_FILE"} --run-token openshell-token-grant-placeholder --shell-url "$MCP_GW_SHELL_URL" --operation remote-shell "$@"'"#,
        ] {
            assert!(
                container.contains(required),
                "runtime image must retain {required}"
            );
        }
        // The sandbox supervisor can start the compiled helper with an empty
        // environment, so the wrappers pass the run token and routes as options.
        assert!(
            !container.contains("/usr/bin/env MCP_GW_RUN_TOKEN="),
            "runtime wrappers must not rely on the helper reading its environment"
        );
        assert_eq!(
            profile_json.pointer("/network/allowedRoutes"),
            Some(&serde_json::json!([
                {"method": "POST", "path": "/mcp"},
                {"method": "DELETE", "path": "/mcp"},
                {"method": "GET", "path": "/connections/github/status"},
                {"method": "GET", "path": "/oauth/github/status"},
                {"method": "POST", "path": "/oauth/github/start"},
                {"method": "POST", "path": "/oauth/github/disconnect"},
                {"method": "POST", "path": "/cli/run"},
                {"method": "POST", "path": "/shell/run"}
            ])),
            "the command profile must preserve only the existing MCP and bridge operations plus exact run routes"
        );
        for required in [
            "openshell-token-grant-placeholder",
            "MCP_GW_CLI_URL",
            "MCP_GW_SHELL_URL",
            r#"test -z \"\${MCP_GW_RUN_TOKEN+x}\""#,
            "exit code 125",
            "kubectl delete pods",
            "codex-refusal.test",
            "docker network create",
            "docker logs",
            "REFUSED kubectl delete: This command is not approved for this run.",
            "REFUSED remote shell: This command is not approved for this run.",
            "remote-shell",
            "governed_egress_relay",
            "tls: skip",
            "RELAYED kubectl get pods auth=placeholder",
            "RELAYED remote shell engineer: uname -a auth=placeholder",
        ] {
            assert!(
                e2e.contains(required),
                "governed sandbox E2E must prove {required}"
            );
        }
        assert!(
            !e2e.contains("MCP_GW_CLI_URL=http://127.0.0.1:18080"),
            "the governed CLI refusal fixture must use its run-owned HTTPS network"
        );
        assert!(
            !e2e.contains("http://codex-refusal.test"),
            "the sandbox helper permits non-loopback command routes only over HTTPS"
        );
        for required in [
            "/connections/github/status",
            "/oauth/github/status",
            "/oauth/github/start",
            "/oauth/github/disconnect",
            "/cli/run",
            "/shell/run",
            "/usr/local/bin/mcp-gw-sandbox-helper",
        ] {
            assert!(
                profile.contains(required),
                "provider profile must bind {required}"
            );
        }
        for refused in ["/cli/jobs", "/shell/jobs"] {
            assert!(
                !profile.contains(refused),
                "provider profile must not expose unusable detached-job start {refused}"
            );
        }
        for required in [
            "MCP-GW 0.8.2",
            "names a fixed reason",
            "`HTTPS_PROXY`",
            "`SSL_CERT_FILE`",
            "`MCP_GW_RUN_TOKEN` is not present in the agent environment",
            "non-secret `openshell-token-grant-placeholder` marker",
            "MCP_GW_CLI_URL",
            "MCP_GW_SHELL_URL",
        ] {
            assert!(
                guide.contains(required),
                "operator guide must document {required}"
            );
        }
        Ok(())
    }

    #[test]
    fn gateway_api_route_requires_verified_backend_tls() -> Result<(), String> {
        let chart = root().join("charts/steward");
        let values = fs::read_to_string(chart.join("values.yaml"))
            .map_err(|error| format!("Steward chart values are required: {error}"))?;
        let schema = fs::read_to_string(chart.join("values.schema.json"))
            .map_err(|error| format!("Steward values schema is required: {error}"))?;
        let templates = fs::read_to_string(chart.join("templates/all.yaml"))
            .map_err(|error| format!("Steward chart templates are required: {error}"))?;
        let preflight_package = fs::read_to_string(
            root().join("scripts/package-platform-preflight.sh"),
        )
        .map_err(|error| format!("platform-preflight packaging script is required: {error}"))?;
        let preflight_check =
            fs::read_to_string(root().join("scripts/steward-gateway-backend-tls-check.sh"))
                .map_err(|error| format!("Gateway backend TLS checker is required: {error}"))?;

        for content in [&values, &schema] {
            assert!(
                content.contains("backendTls") && content.contains("caConfigMap"),
                "the chart must expose explicit Gateway backend TLS trust inputs"
            );
        }
        for required in [
            "kind: BackendTLSPolicy",
            "name: steward-apiserver",
            "sectionName: https",
            "caCertificateRefs",
            "steward-apiserver.%s.svc.%s",
        ] {
            assert!(
                templates.contains(required),
                "Gateway API templates must enforce backend TLS invariant `{required}`"
            );
        }
        assert!(
            preflight_package.contains("steward-gateway-backend-tls-check"),
            "the released preflight bundle must contain the Gateway backend TLS checker"
        );
        for required in [
            "BackendTLSPolicy CRD",
            "GatewayClass supported features",
            "openssl verify",
            "ResolvedRefs=True",
            "502|503",
        ] {
            assert!(
                preflight_check.contains(required),
                "the Gateway backend TLS checker must fail closed for `{required}`"
            );
        }
        Ok(())
    }

    #[test]
    fn connections_chart_uses_a_named_authority_contract() -> Result<(), String> {
        let chart = root().join("charts/steward");
        let values = fs::read_to_string(chart.join("values.yaml"))
            .map_err(|error| format!("Steward chart values are required: {error}"))?;
        let schema = fs::read_to_string(chart.join("values.schema.json"))
            .map_err(|error| format!("Steward values schema is required: {error}"))?;
        let templates = fs::read_to_string(chart.join("templates/all.yaml"))
            .map_err(|error| format!("Steward chart templates are required: {error}"))?;
        let helpers = fs::read_to_string(chart.join("templates/_helpers.tpl"))
            .map_err(|error| format!("Steward chart helpers are required: {error}"))?;
        for content in [&values, &schema] {
            assert!(
                content.contains("mcpGatewayAuthorityContract"),
                "the chart must expose the named MCP-GW authority contract"
            );
        }
        assert!(
            helpers.contains("steward.connections.github/v2"),
            "the chart must document the preferred lifecycle authority contract"
        );
        assert!(
            schema.contains("steward.connections.github/v1")
                && schema.contains("steward.connections.github/v2"),
            "the chart schema must enumerate the supported named authority contracts"
        );
        assert!(
            templates.contains("STEWARD_CONNECTIONS_MCP_GW_VERSION")
                && helpers.contains("steward.connections.github/v2"),
            "the chart must translate named contracts to the frozen internal bridge versions"
        );
        Ok(())
    }
}
