use std::env;
use std::error::Error;
use std::fs;
use std::future::Future;
use std::hash::Hash;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::to_bytes;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use kube::Client;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::types::{Json, Uuid};
use sqlx::{PgPool, Row};
use steward_adapter_openshell::{
    OpenShellConnectionConfig, OpenShellRuntime, OpenShellTaskLogMode,
};
use steward_admission::{AdmissionDecision, Envelope, EnvelopeSpec, evaluate, validate_envelope};
use steward_apiserver::connections::{
    ConnectionBrokerError, ConnectionPhase, ConnectionSession, ConnectionStartOperation,
    ConnectionSubject, GithubWorkflowRerunBroker, GithubWorkflowRerunRequest,
    ProviderConnectionBroker, StartedConnection,
};
use steward_apiserver::github_automation::{GithubAutomationBroker, GithubAutomationIdentity};
use steward_apiserver::governed_connections::{
    ConnectionExecutionBindings, ConnectionOperationReconciler, GovernedConnectionsBroker,
    GovernedConnectionsConfig,
};
use steward_ports::{
    InferenceCapabilities, InferenceObservation, InferencePlane, InferenceRequest, PortError,
    ProvisionedInference,
};
use steward_store::{AgentRunQuery, PgStore};
use steward_types::{
    AgentRuntimeSpec, Budget, CanonicalUserId, Duration as StewardDuration,
    GOOGLE_ORGANIZATION_ISSUER, ModelRef, OrganizationId, OrganizationIdentityPolicy,
    RunnerRequirements, ToolGrant,
};
use tokio::task::JoinHandle;

const CONNECTIONS_NAMESPACE: &str = "steward-connections";
const ALICE_NAMESPACE: &str = "team-a";
const BOB_NAMESPACE: &str = "team-b";
const ALICE_RUNTIME: &str = "long-running-alice";
const ALICE_AFTER_DISCONNECT_RUNTIME: &str = "new-alice-after-disconnect";
const BOB_RUNTIME: &str = "long-running-bob";
const MCP_GW_ISSUER: &str = "http://steward-mint.steward-system.svc.cluster.local:8080";
const DIRECT_MCP_GW_ORIGIN: &str = "http://mcp-gw.steward-system.svc.cluster.local:8080";
const DIRECT_MCP_URL: &str = "http://mcp-gw.steward-system.svc.cluster.local:8080/mcp";
const AGENTGATEWAY_ORIGIN: &str =
    "http://mcp-gw-agentgateway.steward-system.svc.cluster.local:8080";
const AGENTGATEWAY_MCP_URL: &str =
    "http://mcp-gw-agentgateway.steward-system.svc.cluster.local:8080/mcp";
const AGENTGATEWAY_INITIALIZE_PROBE: &str = r#"
headers="$(mktemp)"
trap 'rm -f "$headers"' EXIT HUP INT TERM
curl -fsS --max-time 20 \
  -D "$headers" \
  -o /dev/null \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'MCP-Protocol-Version: 2025-06-18' \
  --data "$1" \
  "$2"
session="$(
  sed -n \
    's/^[Mm][Cc][Pp]-[Ss][Ee][Ss][Ss][Ii][Oo][Nn]-[Ii][Dd]:[[:space:]]*//p' \
    "$headers" | sed -n '1{s/\r$//;p;}'
)"
test -n "$session"
curl -fsS --max-time 20 \
  -X DELETE \
  -o /dev/null \
  -H 'MCP-Protocol-Version: 2025-06-18' \
  -H "Mcp-Session-Id: $session" \
  "$2" || :
"#;

#[derive(Clone, Copy)]
struct NoInference;

impl InferencePlane for NoInference {
    fn capabilities(&self) -> InferenceCapabilities {
        InferenceCapabilities::default()
    }

    async fn validate_configuration(
        &self,
        models: &[ModelRef],
        _budget: &Budget,
    ) -> Result<(), PortError> {
        if models.is_empty() {
            Ok(())
        } else {
            Err(PortError::Unsupported {
                operation: "governed Connections test inference",
            })
        }
    }

    async fn provision(
        &self,
        _request: &InferenceRequest,
    ) -> Result<ProvisionedInference, PortError> {
        Err(PortError::Unsupported {
            operation: "governed Connections test inference",
        })
    }

    async fn reconcile_configuration(&self, _request: &InferenceRequest) -> Result<(), PortError> {
        Ok(())
    }

    async fn observe(
        &self,
        _request: &InferenceRequest,
    ) -> Result<InferenceObservation, PortError> {
        Ok(InferenceObservation::Absent)
    }

    async fn revoke(&self, _request: &InferenceRequest) -> Result<(), PortError> {
        Ok(())
    }
}

struct Harness {
    bridge_image: String,
    client: Client,
    context: String,
    controller: Option<JoinHandle<()>>,
    database: PgPool,
    failure_reports: Arc<Mutex<Vec<String>>>,
    kubeconfig: PathBuf,
    mcp_forward: String,
    openshell: PathBuf,
    reconciler: Option<JoinHandle<()>>,
    run_dir: PathBuf,
    runtime: OpenShellRuntime,
    store: PgStore,
}

impl Harness {
    async fn runtime_for_mode(
        bridge_image: &str,
        artifact_trust_mode: &str,
        mcp_gateway_origin: &str,
    ) -> Result<OpenShellRuntime, Box<dyn Error>> {
        OpenShellRuntime::connect(OpenShellConnectionConfig {
            endpoint: required("STEWARD_OPENSHELL_ENDPOINT")?,
            ca_certificate_pem: required_file("STEWARD_OPENSHELL_CA_CERTIFICATE_FILE")?,
            client_certificate_pem: required_file("STEWARD_OPENSHELL_CLIENT_CERTIFICATE_FILE")?,
            client_private_key_pem: required_file("STEWARD_OPENSHELL_CLIENT_PRIVATE_KEY_FILE")?,
            workload_exchange_endpoint: required("STEWARD_WORKLOAD_EXCHANGE_ENDPOINT")?,
            workload_exchange_server_name: required("STEWARD_WORKLOAD_EXCHANGE_SERVER_NAME")?,
            workload_exchange_ca_certificate_pem: required_file(
                "STEWARD_WORKLOAD_EXCHANGE_CA_CERTIFICATE_FILE",
            )?,
            workload_source_credential_file: PathBuf::from(required(
                "STEWARD_WORKLOAD_SOURCE_CREDENTIAL_FILE",
            )?),
            server_name: required("STEWARD_OPENSHELL_SERVER_NAME")?,
            runtime_class_name: env::var("STEWARD_OPENSHELL_RUNTIME_CLASS_NAME")
                .unwrap_or_default(),
            task_log_mode: OpenShellTaskLogMode::Full,
            stable_bridge_image: None,
            stable_bridge_gateway_origin: None,
            bridge_image: Some(bridge_image.to_owned()),
            bridge_artifact_trust_mode: Some(artifact_trust_mode.to_owned()),
            bridge_gateway_origin: Some(mcp_gateway_origin.to_owned()),
            bridge_gateway_version: Some("0.4.9".to_owned()),
            bridge_runtime_namespace: Some(CONNECTIONS_NAMESPACE.to_owned()),
            inference_endpoints: Vec::new(),
        })
        .await
        .map_err(|error| io::Error::other(format!("connect OpenShell: {error:?}")).into())
    }

    async fn from_environment() -> Result<Self, Box<dyn Error>> {
        if required("STEWARD_OPEN_SHELL_RELEASE")? != "v0.0.98" {
            return Err(
                io::Error::other("governed Connections E2E requires OpenShell v0.0.98").into(),
            );
        }
        let context = required("STEWARD_TEST_KUBE_CONTEXT")?;
        if !context.starts_with("kind-steward-") {
            return Err(io::Error::other(format!(
                "refusing non-ephemeral kube context: {context}"
            ))
            .into());
        }
        let database_url = required("STEWARD_CONNECTIONS_TEST_DATABASE_URL")?;
        let database = PgPoolOptions::new()
            .max_connections(8)
            .connect(&database_url)
            .await?;
        let store = PgStore::new(database.clone());
        store.migrate().await?;
        let bridge_image = required("STEWARD_CONNECTIONS_TEST_BRIDGE_DIGEST_IMAGE")?;
        let runtime =
            Self::runtime_for_mode(&bridge_image, "github-attestation", DIRECT_MCP_GW_ORIGIN)
                .await?;
        let client = Client::try_default().await?;
        let mut harness = Self {
            bridge_image,
            client,
            context,
            controller: None,
            database,
            failure_reports: Arc::new(Mutex::new(Vec::new())),
            kubeconfig: PathBuf::from(required("STEWARD_TEST_KUBECONFIG")?),
            mcp_forward: required("STEWARD_CONNECTIONS_TEST_MCP_FORWARD")?,
            openshell: PathBuf::from(required("STEWARD_OPENSHELL_CLI")?),
            reconciler: None,
            run_dir: PathBuf::from(required("STEWARD_RUN_DIR")?),
            runtime,
            store,
        };
        harness.start_controller();
        harness.start_reconciler();
        Ok(harness)
    }

    fn start_controller(&mut self) {
        let client = self.client.clone();
        let runtime = self.runtime.clone();
        let store = self.store.clone();
        self.controller = Some(tokio::spawn(async move {
            steward_controller::run_controller_with_planes(
                client,
                runtime,
                NoInference,
                store,
                steward_store::TaskOrchestrationMode::Active,
            )
            .await;
        }));
    }

    fn restart_controller(&mut self) {
        self.stop_controller();
        self.start_controller();
    }

    fn stop_controller(&mut self) {
        if let Some(controller) = self.controller.take() {
            controller.abort();
        }
    }

    async fn switch_artifact_trust_mode(
        &mut self,
        artifact_trust_mode: &str,
    ) -> Result<(), Box<dyn Error>> {
        self.switch_execution_binding(artifact_trust_mode, DIRECT_MCP_GW_ORIGIN)
            .await
    }

    async fn switch_execution_binding(
        &mut self,
        artifact_trust_mode: &str,
        mcp_gateway_origin: &str,
    ) -> Result<(), Box<dyn Error>> {
        if let Some(controller) = self.controller.take() {
            controller.abort();
        }
        self.runtime =
            Self::runtime_for_mode(&self.bridge_image, artifact_trust_mode, mcp_gateway_origin)
                .await?;
        self.start_controller();
        Ok(())
    }

    fn start_reconciler(&mut self) {
        let failure_reports = self.failure_reports.clone();
        let reconciler = ConnectionOperationReconciler::new(self.store.clone())
            .with_failure_reporter(move |line| {
                if let Ok(mut reports) = failure_reports.lock() {
                    reports.push(line);
                }
            });
        self.reconciler = Some(tokio::spawn(reconciler.run()));
    }

    fn restart_reconciler(&mut self) {
        if let Some(reconciler) = self.reconciler.take() {
            reconciler.abort();
        }
        self.start_reconciler();
    }

    async fn stop_reconciler(&mut self) {
        if let Some(reconciler) = self.reconciler.take() {
            reconciler.abort();
            let _ = reconciler.await;
        }
    }

    fn broker_for_mode(
        &self,
        artifact_trust_mode: &str,
    ) -> Result<GovernedConnectionsBroker<()>, Box<dyn Error>> {
        self.broker_for_mode_and_origin(artifact_trust_mode, "https://steward.example.test")
    }

    fn broker_for_mode_and_origin(
        &self,
        artifact_trust_mode: &str,
        server_origin: &str,
    ) -> Result<GovernedConnectionsBroker<()>, Box<dyn Error>> {
        self.broker_for_bindings(artifact_trust_mode, server_origin, DIRECT_MCP_GW_ORIGIN)
    }

    fn broker_for_bindings(
        &self,
        artifact_trust_mode: &str,
        server_origin: &str,
        mcp_gateway_origin: &str,
    ) -> Result<GovernedConnectionsBroker<()>, Box<dyn Error>> {
        let config = GovernedConnectionsConfig::new(
            ConnectionExecutionBindings {
                artifact_trust_mode: artifact_trust_mode.to_owned(),
                bridge_image_digest: self.bridge_image.clone(),
                mcp_gw_origin: mcp_gateway_origin.to_owned(),
                mcp_gw_version: "0.4.9".to_owned(),
                namespace: CONNECTIONS_NAMESPACE.to_owned(),
                runtime_class: env::var("STEWARD_OPENSHELL_RUNTIME_CLASS_NAME").unwrap_or_default(),
            },
            server_origin,
        )
        .map_err(|error| io::Error::other(format!("build governed broker: {error:?}")))?;
        let failure_reports = self.failure_reports.clone();
        Ok(GovernedConnectionsBroker::new(
            self.store.clone(),
            config,
            steward_store::TaskOrchestrationMode::Active,
        )
        .with_failure_reporter(move |line| {
            if let Ok(mut reports) = failure_reports.lock() {
                reports.push(line);
            }
        }))
    }

    fn broker(&self) -> Result<GovernedConnectionsBroker<()>, Box<dyn Error>> {
        self.broker_for_mode("github-attestation")
    }

    fn agentgateway_broker(&self) -> Result<GovernedConnectionsBroker<()>, Box<dyn Error>> {
        self.broker_for_bindings(
            "github-attestation",
            "https://steward.example.test",
            AGENTGATEWAY_ORIGIN,
        )
    }

    async fn register_user(
        &self,
        subject: &str,
        hosted_domain: &str,
        email: &str,
    ) -> Result<CanonicalUserId, Box<dyn Error>> {
        let identity = OrganizationIdentityPolicy::new(
            GOOGLE_ORGANIZATION_ISSUER,
            hosted_domain,
            OrganizationId::parse("org_example")?,
        )?
        .validate(
            GOOGLE_ORGANIZATION_ISSUER,
            subject,
            hosted_domain,
            email,
            true,
        )?;
        Ok(self
            .store
            .register_canonical_identity(&identity, "identity-admin")
            .await?
            .user_id)
    }

    fn session(user_id: CanonicalUserId, email: &str) -> ConnectionSession<()> {
        ConnectionSession {
            subject: ConnectionSubject {
                canonical_user_id: user_id,
                display_email: email.to_owned(),
            },
            binding: (),
        }
    }

    fn kubectl(&self, arguments: &[&str]) -> Result<Output, Box<dyn Error>> {
        Ok(Command::new("kubectl")
            .args(["--kubeconfig"])
            .arg(&self.kubeconfig)
            .args(["--context", &self.context])
            .args(arguments)
            .output()?)
    }

    fn kubectl_ok(&self, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = self.kubectl(arguments)?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "kubectl {} failed: {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ))
            .into());
        }
        Ok(String::from_utf8(output.stdout)?)
    }

    fn write_runtime(
        &self,
        namespace: &str,
        name: &str,
        user_id: &CanonicalUserId,
        email: &str,
        member_role: &str,
        envelope: &Envelope,
    ) -> Result<(), Box<dyn Error>> {
        let manifest_path = self
            .run_dir
            .join(format!("governed-connections-{name}.json"));
        let spec: AgentRuntimeSpec = serde_json::from_value(serde_json::json!({
                "principal": {"kind": "user", "actingUser": email},
                "owner": email,
                "canonicalAuthority": {
                    "schemaVersion": "steward/canonical-authority-binding/v1",
                    "ownerUserId": user_id.as_str(),
                    "actingUserId": user_id.as_str()
                },
                "agentType": {"name": "base"},
                "llms": [],
                "tools": [{
                    "provider": "github",
                    "resource": "get_file_contents",
                    "action": "read"
                }],
                "budget": {"monthlyLimit": "1.00", "currency": "USD"},
                "ttl": "1h"
        }))?;
        let decision = evaluate(&spec, envelope).map_err(|error| {
            io::Error::other(format!("evaluate long-running runtime: {error:?}"))
        })?;
        if decision != AdmissionDecision::Admit {
            return Err(io::Error::other(format!(
                "long-running runtime did not pass Steward admission: {decision:?}"
            ))
            .into());
        }
        let manifest = serde_json::json!({
            "apiVersion": required("STEWARD_AGENTRUNTIME_API_VERSION")?,
            "kind": "AgentRuntime",
            "metadata": {
                "name": name,
                "namespace": namespace,
                "annotations": {"agents.apelogic.ai/member-role": member_role}
            },
            "spec": spec
        });
        fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
        self.kubectl_ok(&["apply", "-f", path_text(&manifest_path)?])?;
        Ok(())
    }

    async fn seed_long_running_envelope(
        &self,
        member_role: &str,
    ) -> Result<Envelope, Box<dyn Error>> {
        let envelope = Envelope {
            revision: 1,
            spec: EnvelopeSpec {
                egress: None,
                llms: Vec::new(),
                tools: vec![ToolGrant {
                    provider: "github".to_owned(),
                    resource: "get_file_contents".to_owned(),
                    action: "read".to_owned(),
                }],
                budget: Budget {
                    monthly_limit: "1.00".to_owned(),
                    single_run_limit: None,
                    currency: "USD".to_owned(),
                },
                runtime_minutes_limit: None,
                workspace: None,
                ttl: StewardDuration("1h".to_owned()),
                runner: RunnerRequirements::default(),
            },
        };
        validate_envelope(&envelope).map_err(|error| {
            io::Error::other(format!("validate long-running envelope: {error:?}"))
        })?;
        sqlx::query(
            "INSERT INTO envelopes (scope_kind, scope_ref, revision, spec, authored_by) \
             VALUES ('member_role', $1, $2, $3, 'e2e-admin')",
        )
        .bind(member_role)
        .bind(envelope.revision)
        .bind(Json(&envelope.spec))
        .execute(&self.database)
        .await?;
        Ok(envelope)
    }

    fn wait_runtime_phase(
        &self,
        namespace: &str,
        name: &str,
        expected: &str,
        timeout: Duration,
    ) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + timeout;
        let mut last = String::new();
        while Instant::now() < deadline {
            let output = self.kubectl(&[
                "-n",
                namespace,
                "get",
                "agentruntime",
                name,
                "-o",
                "jsonpath={.status.phase}",
            ])?;
            if output.status.success() {
                last = String::from_utf8(output.stdout)?;
                if last == expected {
                    return Ok(());
                }
                if last == "Failed" {
                    return Err(io::Error::other(format!(
                        "AgentRuntime {namespace}/{name} failed"
                    ))
                    .into());
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Err(io::Error::other(format!(
            "AgentRuntime {namespace}/{name} did not reach {expected}; last={last:?}"
        ))
        .into())
    }

    fn runtime_ref(
        &self,
        namespace: &str,
        name: &str,
        field: &str,
    ) -> Result<String, Box<dyn Error>> {
        Ok(self
            .kubectl_ok(&[
                "-n",
                namespace,
                "get",
                "agentruntime",
                name,
                "-o",
                &format!("jsonpath={{.status.refs.{field}}}"),
            ])?
            .trim()
            .to_owned())
    }

    fn call_tool(&self, namespace: &str, name: &str) -> Result<String, Box<dyn Error>> {
        self.call_tool_at(namespace, name, DIRECT_MCP_URL)
    }

    fn call_tool_at(
        &self,
        namespace: &str,
        name: &str,
        mcp_url: &str,
    ) -> Result<String, Box<dyn Error>> {
        let workspace = self.runtime_ref(namespace, name, "workspace")?;
        let sandbox = self.runtime_ref(namespace, name, "sandbox")?;
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "get_file_contents",
                "arguments": {"owner": "example-org", "repo": "fixture", "path": "README.md"}
            }
        })
        .to_string();
        let output = Command::new(&self.openshell)
            .args(["--gateway-endpoint"])
            .arg(required("STEWARD_OPENSHELL_ENDPOINT")?)
            .args([
                "--workspace",
                &workspace,
                "sandbox",
                "exec",
                "--name",
                &sandbox,
            ])
            .args([
                "--no-tty",
                "--",
                "curl",
                "-sS",
                "--max-time",
                "20",
                "-H",
                "Content-Type: application/json",
                "-H",
                "Accept: application/json, text/event-stream",
                "-H",
                "MCP-Protocol-Version: 2025-06-18",
                "-d",
                &request,
                mcp_url,
            ])
            .output()?;
        Ok(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }

    fn agentgateway_initialize_once(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<bool, Box<dyn Error>> {
        let workspace = self.runtime_ref(namespace, name, "workspace")?;
        let sandbox = self.runtime_ref(namespace, name, "sandbox")?;
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": "steward-agentgateway-readiness",
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {
                    "name": "steward-agentgateway-readiness",
                    "version": "1.0.0"
                }
            }
        })
        .to_string();
        let output = Command::new(&self.openshell)
            .args(["--gateway-endpoint"])
            .arg(required("STEWARD_OPENSHELL_ENDPOINT")?)
            .args([
                "--workspace",
                &workspace,
                "sandbox",
                "exec",
                "--name",
                &sandbox,
            ])
            .args([
                "--no-tty",
                "--",
                "sh",
                "-ceu",
                AGENTGATEWAY_INITIALIZE_PROBE,
                "steward-agentgateway-readiness",
                &request,
                AGENTGATEWAY_MCP_URL,
            ])
            .output()?;
        Ok(output.status.success())
    }

    fn wait_agentgateway_initialize(
        &self,
        namespace: &str,
        name: &str,
        timeout: Duration,
    ) -> Result<Duration, Box<dyn Error>> {
        let started = Instant::now();
        let mut attempt = 1_u32;
        loop {
            if self.agentgateway_initialize_once(namespace, name)? {
                let elapsed = started.elapsed();
                eprintln!(
                    "agentgateway readiness: authenticated initialize completed after {attempt} attempt(s) in {} ms",
                    elapsed.as_millis()
                );
                return Ok(elapsed);
            }
            if started.elapsed() >= timeout {
                return Err(io::Error::other(format!(
                    "agentgateway did not complete an authenticated initialize within {} seconds",
                    timeout.as_secs()
                ))
                .into());
            }
            eprintln!(
                "agentgateway readiness: authenticated initialize attempt {attempt} did not complete; retrying in 500 ms"
            );
            attempt += 1;
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    fn assert_agentgateway_requires_a_session(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<(), Box<dyn Error>> {
        let response = self.call_tool_at(namespace, name, AGENTGATEWAY_MCP_URL)?;
        if !response.contains("mcp: session header is required for non-initialize requests") {
            return Err(io::Error::other(format!(
                "pinned agentgateway did not enforce MCP sessions; response={response:?}"
            ))
            .into());
        }
        Ok(())
    }

    fn wait_tool_contains(
        &self,
        namespace: &str,
        name: &str,
        expected: &str,
        timeout: Duration,
    ) -> Result<Duration, Box<dyn Error>> {
        let started = Instant::now();
        let mut last = String::new();
        while started.elapsed() < timeout {
            last = self.call_tool(namespace, name)?;
            if last.contains(expected) {
                return Ok(started.elapsed());
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err(io::Error::other(format!(
            "tool result for {namespace}/{name} did not contain {expected:?}; last={last}"
        ))
        .into())
    }

    async fn latest_operation(
        &self,
        user_id: &CanonicalUserId,
        kind: &str,
        after_count: i64,
    ) -> Result<Uuid, Box<dyn Error>> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let rows = sqlx::query(
                "SELECT operation_id FROM connection_operations \
                 WHERE canonical_user_id = $1 AND operation_kind = $2 \
                 ORDER BY created_at DESC",
            )
            .bind(user_id.as_str())
            .bind(kind)
            .fetch_all(&self.database)
            .await?;
            if i64::try_from(rows.len())? > after_count {
                return Ok(rows[0].try_get("operation_id")?);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "no new {kind} connection operation was durably reserved"
                ))
                .into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn operation_count(
        &self,
        user_id: &CanonicalUserId,
        kind: &str,
    ) -> Result<i64, Box<dyn Error>> {
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM connection_operations \
             WHERE canonical_user_id = $1 AND operation_kind = $2",
        )
        .bind(user_id.as_str())
        .bind(kind)
        .fetch_one(&self.database)
        .await?)
    }

    async fn automation_result(
        &self,
        user_id: &CanonicalUserId,
        kind: &str,
        after_count: i64,
        label: &str,
        result: Result<serde_json::Value, ConnectionBrokerError>,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        let error = match result {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let operation_id = self.latest_operation(user_id, kind, after_count).await?;
        let diagnostic: (
            String,
            Option<String>,
            Option<Json<serde_json::Value>>,
            String,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT operations.operation_state, operations.failure_category, \
                    operations.failure_detail, tasks.phase, tasks.failure_reason \
             FROM connection_operations operations \
             JOIN task_submissions tasks ON tasks.task_uid = operations.task_uid \
             WHERE operations.operation_id = $1",
        )
        .bind(operation_id)
        .fetch_one(&self.database)
        .await?;
        Err(io::Error::other(format!(
            "{label}: {error:?}; operation_id={operation_id}, operation_state={}, failure_category={:?}, failure_detail={:?}, task_phase={}, task_failure_reason={:?}",
            diagnostic.0,
            diagnostic.1,
            diagnostic.2.map(|Json(value)| value),
            diagnostic.3,
            diagnostic.4
        ))
        .into())
    }

    async fn wait_operation_finalized(
        &self,
        operation_id: Uuid,
        timeout: Duration,
    ) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + timeout;
        loop {
            let state: Option<(String, bool)> = sqlx::query_as(
                "SELECT operations.finalization_state, tasks.finalized \
                 FROM connection_operations operations \
                 JOIN task_submissions tasks ON tasks.task_uid = operations.task_uid \
                 WHERE operations.operation_id = $1",
            )
            .bind(operation_id)
            .fetch_optional(&self.database)
            .await?;
            if state == Some(("finalized".to_owned(), true)) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "connection operation {operation_id} did not finalize"
                ))
                .into());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn capture_bridge_refs(
        &self,
        operation_id: Uuid,
    ) -> Result<(String, String, String), Box<dyn Error>> {
        let runtime_name: String = sqlx::query_scalar(
            "SELECT tasks.runtime_name FROM task_submissions tasks \
             JOIN connection_operations operations ON operations.task_uid = tasks.task_uid \
             WHERE operations.operation_id = $1",
        )
        .bind(operation_id)
        .fetch_one(&self.database)
        .await?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let output = self.kubectl(&[
                "-n",
                CONNECTIONS_NAMESPACE,
                "get",
                "agentruntime",
                &runtime_name,
                "-o",
                "jsonpath={.status.refs.workspace}{'\\n'}{.status.refs.sandbox}{'\\n'}{.metadata.uid}",
            ])?;
            if output.status.success() {
                let values = String::from_utf8(output.stdout)?;
                let mut lines = values.lines();
                if let (Some(workspace), Some(sandbox), Some(uid)) =
                    (lines.next(), lines.next(), lines.next())
                    && !workspace.is_empty()
                    && !sandbox.is_empty()
                    && !uid.is_empty()
                {
                    return Ok((workspace.to_owned(), sandbox.to_owned(), uid.to_owned()));
                }
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("bridge runtime refs were not observable").into());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn assert_bridge_runtime_absent(
        &self,
        workspace: &str,
        sandbox: &str,
        runtime_uid: &str,
    ) -> Result<(), Box<dyn Error>> {
        let runtime = self.kubectl_ok(&[
            "-n",
            CONNECTIONS_NAMESPACE,
            "get",
            "agentruntime",
            "-o",
            "name",
        ])?;
        if !runtime.trim().is_empty() {
            return Err(io::Error::other(format!(
                "governed bridge AgentRuntime survived finalization: {}",
                runtime.trim()
            ))
            .into());
        }
        let sandboxes = self.kubectl_ok(&[
            "-n",
            "openshell",
            "get",
            "sandboxes.agents.x-k8s.io",
            "--selector",
            &format!(
                "openshell.ai/sandbox-workspace={workspace},openshell.ai/sandbox-name={sandbox}"
            ),
            "-o",
            "name",
        ])?;
        if !sandboxes.trim().is_empty() {
            return Err(io::Error::other(format!(
                "bridge OpenShell sandbox survived finalization: {}",
                sandboxes.trim()
            ))
            .into());
        }
        let secret = self.kubectl(&["-n", CONNECTIONS_NAMESPACE, "get", "secret", runtime_uid])?;
        if secret.status.success() {
            return Err(
                io::Error::other("bridge runtime-scoped Secret survived finalization").into(),
            );
        }
        Ok(())
    }

    fn callback(&self, state: &str) -> Result<(), Box<dyn Error>> {
        let mut stream = TcpStream::connect(&self.mcp_forward)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let request = format!(
            "GET /oauth/github/callback?code=fixture-code&state={state} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes())?;
        let mut response = Vec::new();
        let mut chunk = [0_u8; 4096];
        while !response.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            response.extend_from_slice(&chunk[..read]);
            if response.len() > 32 * 1024 {
                return Err(
                    io::Error::other("pinned MCP-GW callback response is oversized").into(),
                );
            }
        }
        let response = String::from_utf8_lossy(&response);
        if !response.starts_with("HTTP/1.1 302")
            || !response
                .to_ascii_lowercase()
                .contains("location: https://steward.example.test/connections#github-connected")
        {
            return Err(io::Error::other("pinned MCP-GW callback did not complete safely").into());
        }
        Ok(())
    }

    fn delete_runtime(&self, namespace: &str, name: &str) {
        let _ = self.kubectl(&[
            "-n",
            namespace,
            "delete",
            "agentruntime",
            name,
            "--ignore-not-found=true",
            "--wait=true",
            "--timeout=120s",
        ]);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.delete_runtime(ALICE_NAMESPACE, ALICE_AFTER_DISCONNECT_RUNTIME);
        self.delete_runtime(BOB_NAMESPACE, BOB_RUNTIME);
        self.delete_runtime(ALICE_NAMESPACE, ALICE_RUNTIME);
        if let Some(reconciler) = self.reconciler.take() {
            reconciler.abort();
        }
        if let Some(controller) = self.controller.take() {
            controller.abort();
        }
    }
}

fn required(name: &str) -> Result<String, io::Error> {
    env::var(name).map_err(|_| io::Error::other(format!("{name} is required")))
}

fn required_file(name: &str) -> Result<Vec<u8>, io::Error> {
    fs::read(required(name)?).map_err(|error| io::Error::other(format!("read {name}: {error}")))
}

fn path_text(path: &Path) -> Result<&str, io::Error> {
    path.to_str()
        .ok_or_else(|| io::Error::other("test path is not UTF-8"))
}

fn oauth_state(authorization_url: &str) -> Result<&str, io::Error> {
    authorization_url
        .split_once("state=")
        .map(|(_, value)| value.split('&').next().unwrap_or_default())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::other("authorization URL omitted its opaque state"))
}

fn connection_result<T>(result: Result<T, ConnectionBrokerError>) -> Result<T, io::Error> {
    result.map_err(|error| io::Error::other(format!("connection operation failed: {error:?}")))
}

fn should_retry_first_gateway_transport(
    error: &ConnectionBrokerError,
    attempt: usize,
    max_attempts: usize,
) -> bool {
    matches!(error, ConnectionBrokerError::GatewayTransportFailed) && attempt < max_attempts
}

async fn retry_first_gateway_transport_operation<F, Fut>(
    operation: &str,
    max_attempts: usize,
    delay: Duration,
    mut execute: F,
) -> Result<serde_json::Value, ConnectionBrokerError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<serde_json::Value, ConnectionBrokerError>>,
{
    for attempt in 1..=max_attempts {
        match execute().await {
            Err(error) if should_retry_first_gateway_transport(&error, attempt, max_attempts) => {
                eprintln!(
                    "agentgateway first operation retry: operation={operation} attempt={attempt}/{max_attempts} category=bridge-gateway-transport delay_ms={}",
                    delay.as_millis()
                );
                tokio::time::sleep(delay).await;
            }
            other => return other,
        }
    }
    Err(ConnectionBrokerError::GatewayTransportFailed)
}

#[tokio::test]
async fn first_gateway_transport_retry_is_bounded() {
    let attempts = std::cell::Cell::new(0_usize);
    let recovered =
        retry_first_gateway_transport_operation("repository-search", 3, Duration::ZERO, || {
            let attempt = attempts.get() + 1;
            attempts.set(attempt);
            std::future::ready(if attempt < 3 {
                Err(ConnectionBrokerError::GatewayTransportFailed)
            } else {
                Ok(json!({"repositories": []}))
            })
        })
        .await;
    assert_eq!(recovered, Ok(json!({"repositories": []})));
    assert_eq!(attempts.get(), 3);

    let non_transport_attempts = std::cell::Cell::new(0_usize);
    let rejected =
        retry_first_gateway_transport_operation("repository-search", 3, Duration::ZERO, || {
            non_transport_attempts.set(non_transport_attempts.get() + 1);
            std::future::ready(Err(ConnectionBrokerError::GatewaySessionFailed))
        })
        .await;
    assert_eq!(rejected, Err(ConnectionBrokerError::GatewaySessionFailed));
    assert_eq!(non_transport_attempts.get(), 1);

    let exhausted_attempts = std::cell::Cell::new(0_usize);
    let exhausted =
        retry_first_gateway_transport_operation("repository-search", 3, Duration::ZERO, || {
            exhausted_attempts.set(exhausted_attempts.get() + 1);
            std::future::ready(Err(ConnectionBrokerError::GatewayTransportFailed))
        })
        .await;
    assert_eq!(
        exhausted,
        Err(ConnectionBrokerError::GatewayTransportFailed)
    );
    assert_eq!(exhausted_attempts.get(), 3);
}

#[test]
fn agentgateway_initialize_probe_validates_and_closes_the_issued_session() {
    use std::os::unix::fs::PermissionsExt;

    let fixture_directory =
        env::temp_dir().join(format!("steward-agentgateway-readiness-{}", Uuid::new_v4()));
    fs::create_dir_all(&fixture_directory).expect("fixture directory must be created");
    let curl = fixture_directory.join("curl");
    fs::write(
        &curl,
        r#"#!/bin/sh
headers=
method=POST
while [ "$#" -gt 0 ]; do
  case "$1" in
    -D) headers="$2"; shift 2 ;;
    -X) method="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ "$method" = DELETE ]; then
  exit 0
fi
test -n "$headers"
printf 'HTTP/1.1 200 OK\r\nMcp-Session-Id: fixture-session\r\n\r\n' >"$headers"
"#,
    )
    .expect("fixture curl must be written");
    let mut permissions = fs::metadata(&curl)
        .expect("fixture curl metadata must be readable")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&curl, permissions).expect("fixture curl must be executable");
    let inherited_path = env::var("PATH").expect("test PATH must be set");
    let output = Command::new("sh")
        .args([
            "-ceu",
            AGENTGATEWAY_INITIALIZE_PROBE,
            "steward-agentgateway-readiness-test",
            "{}",
            "https://gateway.example.test/mcp",
        ])
        .env(
            "PATH",
            format!("{}:{inherited_path}", fixture_directory.display()),
        )
        .output()
        .expect("readiness fixture must execute");
    fs::remove_dir_all(&fixture_directory).expect("fixture directory must be removed");

    assert!(
        output.status.success(),
        "readiness fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("fixture-session"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture-session"));
}

async fn wait_start_operation<B>(
    broker: &GovernedConnectionsBroker<B>,
    session: &ConnectionSession<B>,
    operation_id: Uuid,
) -> Result<StartedConnection, ConnectionBrokerError>
where
    B: Clone + Eq + Hash + Send + Sync + 'static,
{
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match broker.start_operation(session, operation_id).await? {
            Some(ConnectionStartOperation::Pending) => {}
            Some(ConnectionStartOperation::Succeeded(started)) => return Ok(started),
            Some(ConnectionStartOperation::Disconnected) => {
                return Err(ConnectionBrokerError::Unavailable);
            }
            Some(ConnectionStartOperation::Failed(error)) => return Err(error),
            None => return Err(ConnectionBrokerError::Unavailable),
        }
        if Instant::now() >= deadline {
            return Err(ConnectionBrokerError::Unavailable);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_disconnect_operation<B>(
    broker: &GovernedConnectionsBroker<B>,
    session: &ConnectionSession<B>,
    operation_id: Uuid,
) -> Result<(), ConnectionBrokerError>
where
    B: Clone + Eq + Hash + Send + Sync + 'static,
{
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match broker.start_operation(session, operation_id).await? {
            Some(ConnectionStartOperation::Pending) => {}
            Some(ConnectionStartOperation::Disconnected) => return Ok(()),
            Some(ConnectionStartOperation::Failed(error)) => return Err(error),
            Some(ConnectionStartOperation::Succeeded(_)) | None => {
                return Err(ConnectionBrokerError::Unavailable);
            }
        }
        if Instant::now() >= deadline {
            return Err(ConnectionBrokerError::Unavailable);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn execute_first_agentgateway_repository_search(
    broker: &GovernedConnectionsBroker<()>,
    session: &ConnectionSession<()>,
    request: &serde_json::Value,
) -> Result<serde_json::Value, ConnectionBrokerError> {
    retry_first_gateway_transport_operation(
        "repository-search",
        3,
        Duration::from_millis(500),
        || {
            let identity = GithubAutomationIdentity::fresh("agentgateway-repositories");
            let request = request.clone();
            async move {
                GithubAutomationBroker::execute(
                    broker,
                    session,
                    steward_apiserver::governed_connections::ConnectionOperationKind::Repositories,
                    request,
                    &identity,
                )
                .await
            }
        },
    )
    .await
}

async fn exercise_agentgateway_automation(
    harness: &mut Harness,
    session: &ConnectionSession<()>,
) -> Result<(), Box<dyn Error>> {
    const WORKFLOW_PATH: &str = ".github/workflows/steward-browser-task.yml";
    const PACKAGE_PATH: &str = ".steward/tasks/hello/task-definition.json";
    const WORKFLOW: &str = concat!(
        "on:\n",
        "  workflow_dispatch:\n",
        "    inputs:\n",
        "      message:\n",
        "jobs:\n",
        "  governed:\n",
        "    uses: example-org/steward-run/.github/workflows/steward-task.yml@0123456789012345678901234567890123456789\n"
    );

    harness
        .switch_execution_binding("github-attestation", AGENTGATEWAY_ORIGIN)
        .await?;
    harness.wait_agentgateway_initialize(
        ALICE_NAMESPACE,
        ALICE_RUNTIME,
        Duration::from_secs(30),
    )?;
    let broker = harness.agentgateway_broker()?;

    let user_id = &session.subject.canonical_user_id;
    let repositories_count = harness.operation_count(user_id, "repositories").await?;
    let repositories_request = json!({
        "query": "repo:example-org/example-repo",
        "page": 1,
        "perPage": 10
    });
    let repositories = harness
        .automation_result(
            user_id,
            "repositories",
            repositories_count,
            "agentgateway repository search",
            execute_first_agentgateway_repository_search(&broker, session, &repositories_request)
                .await,
        )
        .await?;
    assert_eq!(repositories["repositories"][0]["owner"], "example-org");
    assert_eq!(repositories["repositories"][0]["name"], "example-repo");

    let publish_request = json!({
        "owner": "example-org",
        "repo": "example-repo",
        "baseBranch": "main",
        "branch": "steward/task-33333333333333333333333333333333",
        "title": "Publish governed task",
        "body": "Exact tested package",
        "files": [
            {"path": WORKFLOW_PATH, "content": WORKFLOW},
            {"path": PACKAGE_PATH, "content": "{}"}
        ]
    });
    let publish_count = harness.operation_count(user_id, "publish").await?;
    let publish = harness
        .automation_result(
            user_id,
            "publish",
            publish_count,
            "agentgateway publication",
            GithubAutomationBroker::execute(
                &broker,
                session,
                steward_apiserver::governed_connections::ConnectionOperationKind::Publish,
                publish_request.clone(),
                &GithubAutomationIdentity::write(
                    "publish",
                    "agentgateway-publication",
                    &publish_request,
                    Some("agentgateway-e2e:example-org/example-repo"),
                ),
            )
            .await,
        )
        .await?;
    assert_eq!(publish["pullRequestNumber"], 17);
    assert!(publish["branch"].as_str().is_some_and(|branch| {
        branch.starts_with("steward/task-33333333333333333333333333333333-")
    }));

    let workflow_count = harness.operation_count(user_id, "workflow").await?;
    let workflow = harness
        .automation_result(
            user_id,
            "workflow",
            workflow_count,
            "agentgateway workflow detection",
            GithubAutomationBroker::execute(
                &broker,
                session,
                steward_apiserver::governed_connections::ConnectionOperationKind::Workflow,
                json!({
                    "owner": "example-org",
                    "repo": "example-repo",
                    "path": WORKFLOW_PATH,
                    "ref": "main",
                    "expectedContent": WORKFLOW
                }),
                &GithubAutomationIdentity::fresh("agentgateway-workflow"),
            )
            .await,
        )
        .await?;
    assert_eq!(workflow["exists"], true);
    assert_eq!(workflow["compatible"], true);

    let dispatch_request = json!({
        "owner": "example-org",
        "repo": "example-repo",
        "workflowId": WORKFLOW_PATH,
        "ref": "main",
        "inputs": {"message": "hello"},
        "expectedContent": WORKFLOW
    });
    let dispatch_count = harness.operation_count(user_id, "dispatch").await?;
    let dispatch = harness
        .automation_result(
            user_id,
            "dispatch",
            dispatch_count,
            "agentgateway dispatch",
            GithubAutomationBroker::execute(
                &broker,
                session,
                steward_apiserver::governed_connections::ConnectionOperationKind::Dispatch,
                dispatch_request.clone(),
                &GithubAutomationIdentity::write(
                    "dispatch",
                    "agentgateway-dispatch",
                    &dispatch_request,
                    Some("agentgateway-e2e:example-org/example-repo"),
                ),
            )
            .await,
        )
        .await?;
    assert_eq!(dispatch["runId"], 101);
    assert_eq!(
        dispatch["url"],
        "https://github.com/example-org/example-repo/actions/runs/101"
    );

    harness
        .switch_execution_binding("github-attestation", DIRECT_MCP_GW_ORIGIN)
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn governed_connections_share_the_runtime_credential_owner_and_cleanup_exactly()
-> Result<(), Box<dyn Error>> {
    tokio_rustls::rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| {
            io::Error::other("the governed Connections E2E crypto provider was already selected")
        })?;
    let mut harness = Harness::from_environment().await?;
    let alice_id = harness
        .register_user("alice-subject", "example.com", "alice@example.com")
        .await?;
    let bob_id = harness
        .register_user("bob-subject", "example.org", "bob@example.org")
        .await?;
    let alice = Harness::session(alice_id.clone(), "alice@example.com");
    let bob = Harness::session(bob_id.clone(), "bob@example.org");
    let broker = harness.broker()?;
    let member_role = "engineer";
    let agent_envelope = harness.seed_long_running_envelope(member_role).await?;

    harness.write_runtime(
        ALICE_NAMESPACE,
        ALICE_RUNTIME,
        &alice_id,
        "alice@example.com",
        member_role,
        &agent_envelope,
    )?;
    harness.write_runtime(
        BOB_NAMESPACE,
        BOB_RUNTIME,
        &bob_id,
        "bob@example.org",
        member_role,
        &agent_envelope,
    )?;
    harness.wait_runtime_phase(
        ALICE_NAMESPACE,
        ALICE_RUNTIME,
        "Running",
        Duration::from_secs(300),
    )?;
    harness.wait_runtime_phase(
        BOB_NAMESPACE,
        BOB_RUNTIME,
        "Running",
        Duration::from_secs(300),
    )?;
    harness.wait_tool_contains(
        ALICE_NAMESPACE,
        ALICE_RUNTIME,
        "\"error\":\"provider_oauth_required\"",
        Duration::from_secs(30),
    )?;

    let status_count = harness.operation_count(&alice_id, "status").await?;
    let status_broker = broker.clone();
    let status_session = alice.clone();
    let status_task =
        tokio::spawn(async move { status_broker.status(&status_session, "github").await });
    let restarted_status = harness
        .latest_operation(&alice_id, "status", status_count)
        .await?;
    harness.restart_controller();
    let status = connection_result(status_task.await?)?;
    assert_eq!(status.phase, ConnectionPhase::Disconnected);
    harness
        .wait_operation_finalized(restarted_status, Duration::from_secs(90))
        .await?;

    tokio::time::sleep(Duration::from_secs(6)).await;
    let status_count = harness.operation_count(&alice_id, "status").await?;
    let status_broker = broker.clone();
    let status_session = alice.clone();
    let status_task =
        tokio::spawn(async move { status_broker.status(&status_session, "github").await });
    let reconciler_restart_status = harness
        .latest_operation(&alice_id, "status", status_count)
        .await?;
    harness.restart_reconciler();
    assert_eq!(
        connection_result(status_task.await?)?.phase,
        ConnectionPhase::Disconnected
    );
    harness
        .wait_operation_finalized(reconciler_restart_status, Duration::from_secs(90))
        .await?;

    tokio::time::sleep(Duration::from_secs(6)).await;
    let status_count = harness.operation_count(&alice_id, "status").await?;
    let cancelled_broker = broker.clone();
    let cancelled_session = alice.clone();
    let cancelled =
        tokio::spawn(async move { cancelled_broker.status(&cancelled_session, "github").await });
    let cancelled_status = harness
        .latest_operation(&alice_id, "status", status_count)
        .await?;
    cancelled.abort();
    harness
        .wait_operation_finalized(cancelled_status, Duration::from_secs(90))
        .await?;

    tokio::time::sleep(Duration::from_secs(6)).await;
    harness.stop_controller();
    let preempted_status_count = harness.operation_count(&alice_id, "status").await?;
    let preempted_status_broker = broker.clone();
    let preempted_status_session = alice.clone();
    let preempted_status_task = tokio::spawn(async move {
        preempted_status_broker
            .status(&preempted_status_session, "github")
            .await
    });
    let preempted_status = harness
        .latest_operation(&alice_id, "status", preempted_status_count)
        .await?;
    let rejected_start_count = harness.operation_count(&alice_id, "start").await?;
    let rejected_broker =
        harness.broker_for_mode_and_origin("github-attestation", "https://blocked.example.test")?;
    let rejected_reserved = connection_result(rejected_broker.start(&alice).await)?;
    assert_eq!(
        preempted_status_task.await?,
        Err(ConnectionBrokerError::Unavailable),
        "a mutating operation must terminalize the queued status operation"
    );
    let preempted_failure: (String, Option<String>) = sqlx::query_as(
        "SELECT operation_state, failure_category FROM connection_operations \
         WHERE operation_id = $1",
    )
    .bind(preempted_status)
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(
        preempted_failure,
        (
            "failed".to_owned(),
            Some("superseded_by_mutation".to_owned())
        )
    );
    let expected_preempted_report = format!(
        "connection operation failed: operation_id={preempted_status} category=superseded_by_mutation"
    );
    assert!(
        harness
            .failure_reports
            .lock()
            .map_err(|_| io::Error::other("connection failure report collector was poisoned"))?
            .iter()
            .any(|report| report == &expected_preempted_report),
        "store-owned preemption must use the connection failure reporter"
    );
    harness.start_controller();
    let rejected_operation = harness
        .latest_operation(&alice_id, "start", rejected_start_count)
        .await?;
    assert_eq!(rejected_reserved.operation_id, rejected_operation);
    let rejected_error = match wait_start_operation(
        &rejected_broker,
        &alice,
        rejected_reserved.operation_id,
    )
    .await
    {
        Err(error) => error,
        Ok(_) => {
            return Err(io::Error::other(
                "real MCP-GW unexpectedly accepted a disallowed OAuth redirect origin",
            )
            .into());
        }
    };
    harness
        .wait_operation_finalized(rejected_operation, Duration::from_secs(90))
        .await?;
    assert_eq!(
        rejected_error,
        ConnectionBrokerError::GatewayHttp {
            status: 400,
            code: Some("oauth_redirect_target_not_allowed".to_owned()),
            reason: Some("OAuth redirect target is not allowed".to_owned()),
        },
        "the real MCP-GW rejection must cross the complete governed bridge path"
    );

    let operation_failure = sqlx::query(
        "SELECT operation_state, failure_category, failure_detail, task_uid \
         FROM connection_operations WHERE operation_id = $1",
    )
    .bind(rejected_operation)
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(
        operation_failure.try_get::<String, _>("operation_state")?,
        "failed"
    );
    assert_eq!(
        operation_failure.try_get::<Option<String>, _>("failure_category")?,
        Some("bridge-gateway-http".to_owned())
    );
    assert_eq!(
        operation_failure.try_get::<Option<Json<serde_json::Value>>, _>("failure_detail")?,
        Some(Json(json!({
            "upstreamStatus": 400,
            "code": "oauth_redirect_target_not_allowed",
            "reason": "OAuth redirect target is not allowed"
        })))
    );
    let rejected_task_uid: Uuid = operation_failure.try_get("task_uid")?;
    let failed_attempt = sqlx::query(
        "SELECT last_error_code, execution_stderr FROM task_execution_attempts \
         WHERE task_uid = $1 AND state = 'failed' ORDER BY created_at DESC LIMIT 1",
    )
    .bind(rejected_task_uid)
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(
        failed_attempt.try_get::<Option<String>, _>("last_error_code")?,
        Some("bridge-gateway-http".to_owned())
    );
    assert_eq!(
        failed_attempt.try_get::<Option<Vec<u8>>, _>("execution_stderr")?,
        Some(
            b"steward-connections-bridge: bridge MCP-GW returned HTTP 400 [code=oauth_redirect_target_not_allowed] (OAuth redirect target is not allowed)\n"
                .to_vec()
        )
    );

    let expected_report = format!(
        "connection operation failed: operation_id={rejected_operation} category=bridge-gateway-http upstream_status=400 code=\"oauth_redirect_target_not_allowed\" detail=\"OAuth redirect target is not allowed\""
    );
    let reports = harness
        .failure_reports
        .lock()
        .map_err(|_| io::Error::other("connection failure report collector was poisoned"))?;
    assert_eq!(
        reports
            .iter()
            .filter(|report| report.as_str() == expected_report)
            .count(),
        1,
        "one sanitized operator log must be emitted for the failed operation"
    );
    drop(reports);

    let response = rejected_error.into_response();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let response_body = to_bytes(response.into_body(), 1024).await?;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&response_body)?,
        json!({
            "apiVersion": "steward.connections/v1",
            "error": "gateway_http_error",
            "code": "oauth_redirect_target_not_allowed",
            "upstreamStatus": 400,
            "detail": "OAuth redirect target is not allowed"
        }),
        "the browser-facing API must preserve only the bounded actionable diagnostic"
    );

    let start_count = harness.operation_count(&alice_id, "start").await?;
    harness.stop_reconciler().await;
    let reserved = connection_result(broker.start(&alice).await)?;
    let start_operation = harness
        .latest_operation(&alice_id, "start", start_count)
        .await?;
    assert_eq!(reserved.operation_id, start_operation);
    assert!(
        matches!(
            connection_result(broker.start_operation(&alice, start_operation).await)?,
            Some(ConnectionStartOperation::Pending)
        ),
        "reservation must return while the deliberately stopped reconciler cannot complete it"
    );
    let (bridge_workspace, bridge_sandbox, bridge_uid) =
        harness.capture_bridge_refs(start_operation).await?;
    harness.start_reconciler();
    let started = connection_result(wait_start_operation(&broker, &alice, start_operation).await)?;
    harness
        .wait_operation_finalized(start_operation, Duration::from_secs(90))
        .await?;
    harness.assert_bridge_runtime_absent(&bridge_workspace, &bridge_sandbox, &bridge_uid)?;

    let elapsed = sqlx::query(
        "UPDATE connection_operations SET response_deadline_at = now() - interval '1 second' \
         WHERE operation_id = $1 AND oauth_phase = 'pending' AND flow_expires_at > now()",
    )
    .bind(start_operation)
    .execute(&harness.database)
    .await?;
    assert_eq!(
        elapsed.rows_affected(),
        1,
        "the retry regression requires an elapsed response deadline inside a live OAuth flow"
    );
    let reused = connection_result(broker.start(&alice).await)?;
    assert_eq!(reused.operation_id, start_operation);
    assert_eq!(
        reused.poll_deadline_at, started.expires_at,
        "a retry after the runtime response deadline must remain pollable until the reused OAuth flow expires"
    );
    let reused =
        connection_result(wait_start_operation(&broker, &alice, reused.operation_id).await)?;
    assert_eq!(
        reused.authorization_url.as_str(),
        started.authorization_url.as_str(),
        "duplicate starts must reuse one unexpired real MCP-GW flow"
    );
    assert_eq!(
        harness.operation_count(&alice_id, "start").await?,
        start_count + 1
    );

    let state = oauth_state(started.authorization_url.as_str())?;
    let oauth_row = sqlx::query(
        "SELECT hop1_issuer, hop1_subject, email, \
                EXTRACT(EPOCH FROM (expires_at - now()))::float8 AS remaining \
         FROM oauth_states WHERE hop1_subject = $1 ORDER BY expires_at DESC LIMIT 1",
    )
    .bind(alice_id.as_str())
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(
        oauth_row.try_get::<String, _>("hop1_issuer")?,
        MCP_GW_ISSUER
    );
    assert_eq!(
        oauth_row.try_get::<String, _>("hop1_subject")?,
        alice_id.as_str()
    );
    assert_eq!(
        oauth_row.try_get::<String, _>("email")?,
        "alice@example.com"
    );
    let remaining: f64 = oauth_row.try_get("remaining")?;
    assert!(
        (585.0..=600.0).contains(&remaining),
        "real MCP-GW 0.4.9 OAuth state must have its pinned 600-second lifetime"
    );
    let steward_lifetime: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM (flow_expires_at - flow_created_at))::float8 \
         FROM connection_operations WHERE operation_id = $1",
    )
    .bind(start_operation)
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(steward_lifetime, 630.0);

    assert!(
        matches!(
            broker.disconnect(&alice).await,
            Err(ConnectionBrokerError::OAuthFlowPending)
        ),
        "disconnect must reject a genuinely pending OAuth flow"
    );
    let pending_url_present: bool = sqlx::query_scalar(
        "SELECT authorization_url IS NOT NULL FROM connection_operations WHERE operation_id = $1",
    )
    .bind(start_operation)
    .fetch_one(&harness.database)
    .await?;
    assert!(pending_url_present);

    harness.callback(state)?;
    assert_eq!(
        connection_result(broker.status(&alice, "github").await)?.phase,
        ConnectionPhase::Connected
    );
    harness.assert_agentgateway_requires_a_session(ALICE_NAMESPACE, ALICE_RUNTIME)?;
    exercise_agentgateway_automation(&mut harness, &alice).await?;
    let owner = sqlx::query(
        "SELECT hop1_issuer, hop1_subject, email FROM oauth_accounts \
         WHERE provider = 'github' AND revoked_at IS NULL",
    )
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(owner.try_get::<String, _>("hop1_issuer")?, MCP_GW_ISSUER);
    assert_eq!(
        owner.try_get::<String, _>("hop1_subject")?,
        alice_id.as_str()
    );
    assert_eq!(owner.try_get::<String, _>("email")?, "alice@example.com");
    let continuation_redacted: bool = sqlx::query_scalar(
        "SELECT authorization_url IS NULL AND oauth_phase = 'completed' \
         FROM connection_operations WHERE operation_id = $1",
    )
    .bind(start_operation)
    .fetch_one(&harness.database)
    .await?;
    assert!(continuation_redacted);

    let reauthorization_count = harness.operation_count(&alice_id, "start").await?;
    let reauthorization = connection_result(broker.start(&alice).await)?;
    let reauthorization_operation = harness
        .latest_operation(&alice_id, "start", reauthorization_count)
        .await?;
    assert_eq!(reauthorization.operation_id, reauthorization_operation);
    let reauthorization =
        connection_result(wait_start_operation(&broker, &alice, reauthorization_operation).await)?;
    assert_ne!(
        reauthorization.authorization_url.as_str(),
        started.authorization_url.as_str(),
        "MCP-GW 0.4.9 must issue a new state-bound flow when start is called while connected"
    );
    harness
        .wait_operation_finalized(reauthorization_operation, Duration::from_secs(90))
        .await?;
    harness.callback(oauth_state(reauthorization.authorization_url.as_str())?)?;
    assert_eq!(
        connection_result(broker.status(&alice, "github").await)?.phase,
        ConnectionPhase::Connected,
        "connected-state start must complete as reauthorization without an intervening disconnect"
    );

    harness.wait_tool_contains(
        ALICE_NAMESPACE,
        ALICE_RUNTIME,
        "governed fixture file contents",
        Duration::from_secs(30),
    )?;
    harness.wait_tool_contains(
        BOB_NAMESPACE,
        BOB_RUNTIME,
        "\"error\":\"provider_oauth_required\"",
        Duration::from_secs(30),
    )?;
    harness.wait_runtime_phase(
        ALICE_NAMESPACE,
        ALICE_RUNTIME,
        "Running",
        Duration::from_secs(5),
    )?;
    harness.wait_runtime_phase(
        BOB_NAMESPACE,
        BOB_RUNTIME,
        "Running",
        Duration::from_secs(5),
    )?;

    let rerun_count = harness.operation_count(&alice_id, "rerun").await?;
    let rerun_request = GithubWorkflowRerunRequest {
        owner: "example-org".to_owned(),
        repository: "example-repo".to_owned(),
        run_id: 12_345,
        idempotency_key: "governed-rerun-example-12345".to_owned(),
    };
    let rerun_result = GithubWorkflowRerunBroker::rerun(&broker, &alice, &rerun_request).await;
    let rerun_operation = harness
        .latest_operation(&alice_id, "rerun", rerun_count)
        .await?;
    if let Err(error) = rerun_result {
        let diagnostic: (String, Option<String>, String, Option<String>) = sqlx::query_as(
            "SELECT operations.operation_state, operations.failure_category, tasks.phase, tasks.failure_reason \
             FROM connection_operations operations \
             JOIN task_submissions tasks ON tasks.task_uid = operations.task_uid \
             WHERE operations.operation_id = $1",
        )
        .bind(rerun_operation)
        .fetch_one(&harness.database)
        .await?;
        return Err(io::Error::other(format!(
            "GitHub rerun broker failed with {error:?}; operation_state={}, failure_category={:?}, task_phase={}, task_failure_reason={:?}",
            diagnostic.0, diagnostic.1, diagnostic.2, diagnostic.3
        ))
        .into());
    }
    harness
        .wait_operation_finalized(rerun_operation, Duration::from_secs(90))
        .await?;
    let rerun_row = sqlx::query(
        "SELECT authority_version, authority_digest, idempotency_identity, result \
         FROM connection_operations WHERE operation_id = $1",
    )
    .bind(rerun_operation)
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(rerun_row.try_get::<i64, _>("authority_version")?, 4);
    assert_eq!(
        rerun_row.try_get::<String, _>("authority_digest")?,
        steward_admission::internal_authorities::steward_connections_v4::AUTHORITY_DIGEST
    );
    let rerun_identity = rerun_row.try_get::<String, _>("idempotency_identity")?;
    assert!(
        rerun_identity.starts_with("github-rerun:client:sha256:")
            && rerun_identity.contains(":payload:sha256:"),
        "the governed rerun identity must bind the client key to its semantic payload"
    );
    assert!(
        !rerun_identity.contains(&rerun_request.idempotency_key),
        "the client key must not be persisted verbatim"
    );
    assert_eq!(
        rerun_row.try_get::<serde_json::Value, _>("result")?,
        json!({"dispatched": true}),
        "Steward must persist only its bounded result, never the provider response"
    );
    connection_result(GithubWorkflowRerunBroker::rerun(&broker, &alice, &rerun_request).await)?;
    assert_eq!(
        harness.operation_count(&alice_id, "rerun").await?,
        rerun_count + 1,
        "the same browser idempotency identity must reuse one governed mutation"
    );

    let disconnect = connection_result(broker.disconnect(&alice).await)?;
    connection_result(wait_disconnect_operation(&broker, &alice, disconnect.operation_id).await)?;
    let enforcement = harness.wait_tool_contains(
        ALICE_NAMESPACE,
        ALICE_RUNTIME,
        "\"error\":\"provider_oauth_required\"",
        Duration::from_secs(10),
    )?;
    assert!(enforcement <= Duration::from_secs(10));
    println!(
        "governed Connections disconnect enforcement bound observed: {} ms",
        enforcement.as_millis()
    );
    harness.write_runtime(
        ALICE_NAMESPACE,
        ALICE_AFTER_DISCONNECT_RUNTIME,
        &alice_id,
        "alice@example.com",
        member_role,
        &agent_envelope,
    )?;
    harness.wait_runtime_phase(
        ALICE_NAMESPACE,
        ALICE_AFTER_DISCONNECT_RUNTIME,
        "Running",
        Duration::from_secs(300),
    )?;
    harness.wait_tool_contains(
        ALICE_NAMESPACE,
        ALICE_AFTER_DISCONNECT_RUNTIME,
        "\"error\":\"provider_oauth_required\"",
        Duration::from_secs(30),
    )?;

    let bob_status_count = harness.operation_count(&bob_id, "status").await?;
    assert_eq!(
        connection_result(broker.status(&bob, "github").await)?.phase,
        ConnectionPhase::Disconnected
    );
    let bob_status = harness
        .latest_operation(&bob_id, "status", bob_status_count)
        .await?;
    harness
        .wait_operation_finalized(bob_status, Duration::from_secs(90))
        .await?;
    let generic_runs = harness
        .store
        .agent_runs(&AgentRunQuery {
            limit: 100,
            cursor: None,
            phase: None,
            workflow: None,
            owner_user_id: None,
            runtime_uid: None,
            user_envelope_instance_id: None,
            task_uid: None,
            package_digest: None,
        })
        .await?;
    assert!(
        generic_runs
            .records
            .iter()
            .all(|run| run.submitter_service != "steward-connections"),
        "connection operations must remain structurally absent from generic run history"
    );
    let nonfinal_bridge_tasks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM connection_operations operations \
         JOIN task_submissions tasks ON tasks.task_uid = operations.task_uid \
         WHERE NOT tasks.finalized OR operations.finalization_state <> 'finalized'",
    )
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(nonfinal_bridge_tasks, 0);
    let durable_audit_count: i64 = sqlx::query_scalar("SELECT count(*) FROM connection_operations")
        .fetch_one(&harness.database)
        .await?;
    assert!(durable_audit_count >= 8);

    harness
        .switch_artifact_trust_mode("operator-pinned")
        .await?;
    let operator_broker = harness.broker_for_mode("operator-pinned")?;
    let operator_status_count = harness.operation_count(&alice_id, "status").await?;
    let operator_status_broker = operator_broker.clone();
    let operator_status_session = alice.clone();
    let operator_status_task = tokio::spawn(async move {
        operator_status_broker
            .status(&operator_status_session, "github")
            .await
    });
    let operator_status = harness
        .latest_operation(&alice_id, "status", operator_status_count)
        .await?;
    let (operator_workspace, operator_sandbox, operator_runtime_uid) =
        harness.capture_bridge_refs(operator_status).await?;
    assert_eq!(
        connection_result(operator_status_task.await?)?.phase,
        ConnectionPhase::Disconnected
    );
    harness
        .wait_operation_finalized(operator_status, Duration::from_secs(90))
        .await?;
    harness.assert_bridge_runtime_absent(
        &operator_workspace,
        &operator_sandbox,
        &operator_runtime_uid,
    )?;
    let operator_binding: (String, String) = sqlx::query_as(
        "SELECT artifact_trust_mode, bridge_image_digest \
         FROM connection_operations WHERE operation_id = $1",
    )
    .bind(operator_status)
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(operator_binding.0, "operator-pinned");
    assert_eq!(operator_binding.1, harness.bridge_image);

    tokio::time::sleep(Duration::from_secs(6)).await;
    harness.stop_controller();
    let drifted_status_count = harness.operation_count(&alice_id, "status").await?;
    let drifted_status_broker = broker.clone();
    let drifted_status_session = alice.clone();
    let drifted_status_task = tokio::spawn(async move {
        drifted_status_broker
            .status(&drifted_status_session, "github")
            .await
    });
    let drifted_status = harness
        .latest_operation(&alice_id, "status", drifted_status_count)
        .await?;
    let replacement_status_count = harness.operation_count(&alice_id, "status").await?;
    let replacement_status_broker = operator_broker.clone();
    let replacement_status_session = alice.clone();
    let replacement_status_task = tokio::spawn(async move {
        replacement_status_broker
            .status(&replacement_status_session, "github")
            .await
    });
    let replacement_status = harness
        .latest_operation(&alice_id, "status", replacement_status_count)
        .await?;
    assert_ne!(replacement_status, drifted_status);
    assert_eq!(
        drifted_status_task.await?,
        Err(ConnectionBrokerError::Unavailable),
        "a changed execution binding must terminalize the queued operation"
    );
    let drifted_failure: (String, Option<String>) = sqlx::query_as(
        "SELECT operation_state, failure_category FROM connection_operations \
         WHERE operation_id = $1",
    )
    .bind(drifted_status)
    .fetch_one(&harness.database)
    .await?;
    assert_eq!(
        drifted_failure,
        ("failed".to_owned(), Some("binding_mismatch".to_owned()))
    );
    let expected_drift_report = format!(
        "connection operation failed: operation_id={drifted_status} category=binding_mismatch"
    );
    assert!(
        harness
            .failure_reports
            .lock()
            .map_err(|_| io::Error::other("connection failure report collector was poisoned"))?
            .iter()
            .any(|report| report == &expected_drift_report),
        "store-owned binding drift must use the connection failure reporter"
    );
    harness.start_controller();
    assert_eq!(
        connection_result(replacement_status_task.await?)?.phase,
        ConnectionPhase::Disconnected
    );
    harness
        .wait_operation_finalized(replacement_status, Duration::from_secs(90))
        .await?;
    harness.wait_runtime_phase(
        ALICE_NAMESPACE,
        ALICE_RUNTIME,
        "Running",
        Duration::from_secs(5),
    )?;
    harness.wait_runtime_phase(
        BOB_NAMESPACE,
        BOB_RUNTIME,
        "Running",
        Duration::from_secs(5),
    )?;

    harness.delete_runtime(ALICE_NAMESPACE, ALICE_AFTER_DISCONNECT_RUNTIME);
    harness.delete_runtime(BOB_NAMESPACE, BOB_RUNTIME);
    harness.delete_runtime(ALICE_NAMESPACE, ALICE_RUNTIME);
    Ok(())
}
