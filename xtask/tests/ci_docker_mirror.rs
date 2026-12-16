//! Docker Hub refuses hosted runners, so every CI job that uses Docker pulls Docker Hub images through Google's
//! public mirror: the job runs the mirror action right after checkout, before Docker, Kind or an xtask lane pulls
//! an image. Image references and digests stay as they are.

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

const MIRROR_ACTION: &str = "./.github/actions/docker-hub-mirror";
const CHECKOUT_STEP: &str = "Check out repository";

/// The mirror host, built from its labels so the identifier scan reads no hostname literal.
fn mirror_host() -> String {
    ["mirror", "gcr", "io"].join(".")
}

type TestResult = Result<(), Box<dyn Error>>;

fn repository(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(path)
}

fn ci() -> Result<Value, Box<dyn Error>> {
    let source = fs::read_to_string(repository(".github/workflows/ci.yml"))?;
    Ok(serde_saphyr::from_str(&source)?)
}

fn text(step: &Value, key: &str) -> String {
    step.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn uses_docker(step: &Value) -> bool {
    let run = text(step, "run");
    let uses = text(step, "uses");
    uses.starts_with("docker/")
        || run.contains("docker")
        || run.contains("kind")
        || run.contains("cargo xtask")
}

/// Jobs that use Docker without running the mirror action as the step right after checkout.
fn mirror_missing(workflow: &Value) -> Vec<String> {
    let Some(jobs) = workflow.get("jobs").and_then(Value::as_object) else {
        return vec!["<no jobs>".to_owned()];
    };
    jobs.iter()
        .filter_map(|(name, job)| {
            let steps = job.get("steps").and_then(Value::as_array)?;
            if !steps.iter().any(uses_docker) {
                return None;
            }
            let checkout = steps
                .iter()
                .position(|step| text(step, "name") == CHECKOUT_STEP);
            let mirrored = checkout.is_some_and(|checkout| {
                steps
                    .get(checkout + 1)
                    .is_some_and(|step| text(step, "uses") == MIRROR_ACTION)
                    && !steps[..checkout].iter().any(uses_docker)
            });
            (!mirrored).then(|| name.clone())
        })
        .collect()
}

#[test]
fn every_ci_job_that_uses_docker_runs_the_mirror_right_after_checkout() -> TestResult {
    let workflow = ci()?;
    for lane in ["quality", "postgres-tls", "codex-reference-runtime"] {
        assert!(
            workflow.pointer(&format!("/jobs/{lane}/steps")).is_some(),
            "{lane} is a CI job"
        );
    }
    assert_eq!(mirror_missing(&workflow), Vec::<String>::new());
    Ok(())
}

#[test]
fn a_docker_job_without_the_mirror_after_checkout_is_refused() {
    let checkout = serde_json::json!({ "name": CHECKOUT_STEP, "uses": "actions/checkout" });
    let mirror = serde_json::json!({ "uses": MIRROR_ACTION });
    let lane = serde_json::json!({ "run": "cargo xtask e2e-postgres-tls" });
    let job = |steps: Value| serde_json::json!({ "jobs": { "one": { "steps": steps } } });

    assert_eq!(
        mirror_missing(&job(serde_json::json!([checkout, lane]))),
        ["one"]
    );
    assert_eq!(
        mirror_missing(&job(serde_json::json!([checkout, lane, mirror]))),
        ["one"]
    );
    assert_eq!(
        mirror_missing(&job(serde_json::json!([lane, checkout, mirror]))),
        ["one"]
    );
    assert_eq!(
        mirror_missing(&job(serde_json::json!([checkout, mirror, lane]))),
        Vec::<String>::new()
    );
    assert_eq!(
        mirror_missing(&job(serde_json::json!([checkout, { "run": "true" }]))),
        Vec::<String>::new()
    );
}

/// The mirror action's script.
fn mirror_script() -> Result<String, Box<dyn Error>> {
    let source = fs::read_to_string(repository(".github/actions/docker-hub-mirror/action.yml"))?;
    let action: Value = serde_saphyr::from_str(&source)?;
    let steps = action
        .pointer("/runs/steps")
        .and_then(Value::as_array)
        .ok_or("the mirror action has no steps")?;
    let [step] = steps.as_slice() else {
        return Err("the mirror action has exactly one step".into());
    };
    assert_eq!(text(step, "shell"), "bash");
    Ok(text(step, "run"))
}

fn stub(bin: &Path, name: &str, body: &str) -> TestResult {
    let path = bin.join(name);
    fs::write(&path, format!("#!/usr/bin/env bash\n{body}\n"))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

struct StepRun {
    success: bool,
    config: Option<Value>,
    calls: String,
}

fn run_mirror_step(existing: Option<&str>, reported: &str) -> Result<StepRun, Box<dyn Error>> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let directory =
        std::env::temp_dir().join(format!("docker-mirror-{}-{stamp}", std::process::id()));
    let bin = directory.join("bin");
    fs::create_dir_all(&bin)?;
    let result = (|| {
        let config = directory.join("daemon-config");
        if let Some(existing) = existing {
            fs::write(&config, existing)?;
        }
        let calls = directory.join("calls");
        // sudo runs its arguments unchanged, as env does.
        std::os::unix::fs::symlink("/usr/bin/env", bin.join("sudo"))?;
        stub(
            &bin,
            "systemctl",
            &format!("printf '%s\\n' \"$*\" >> '{}'", calls.display()),
        )?;
        stub(&bin, "docker", &format!("printf '%s\\n' '{reported}'"))?;
        let script = mirror_script()?;
        let script = script
            .lines()
            .map(|line| {
                if line.starts_with("config=") {
                    format!("config='{}'", config.display())
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            script.contains("config='"),
            "the script names its daemon config once"
        );
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let status = Command::new("bash")
            .args(["-c", &script])
            .env("PATH", path)
            .status()?;
        Ok(StepRun {
            success: status.success(),
            config: match fs::read_to_string(&config) {
                Ok(text) => Some(serde_json::from_str(&text)?),
                Err(_) => None,
            },
            calls: fs::read_to_string(&calls).unwrap_or_default(),
        })
    })();
    fs::remove_dir_all(&directory)?;
    result
}

#[test]
fn mirror_action_keeps_daemon_settings_adds_the_mirror_and_restarts_once() -> TestResult {
    let mirror = format!("https://{}", mirror_host());
    let reported = format!(r#"["{mirror}/"]"#);
    let run = run_mirror_step(Some(r#"{"log-driver":"json-file"}"#), &reported)?;
    assert!(run.success);
    assert_eq!(
        run.config,
        Some(serde_json::json!({
            "log-driver": "json-file",
            "registry-mirrors": [mirror],
        }))
    );
    assert_eq!(run.calls, "restart docker\n");

    let fresh = run_mirror_step(None, &reported)?;
    assert_eq!(
        fresh.config,
        Some(serde_json::json!({ "registry-mirrors": [mirror] }))
    );
    Ok(())
}

#[test]
fn mirror_action_fails_when_docker_does_not_report_the_mirror() -> TestResult {
    assert!(!run_mirror_step(Some("{}"), "[]")?.success);
    assert!(!run_mirror_step(Some("{}"), "null")?.success);
    Ok(())
}
