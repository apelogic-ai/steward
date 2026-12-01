#[path = "../../rustls_crypto_provider.rs"]
mod rustls_crypto_provider;

use std::env;
use std::error::Error;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::serve::Listener;
use kube::Client;
use steward_adapter_github_artifact::GitHubArtifactVerifier;
use steward_adapter_jira::{JiraAdapter, JiraConfig};
use steward_adapter_litellm::{DEFAULT_SPEND_LOG_TIMEOUT, LiteLlmAdapter, LiteLlmConfig};
use steward_adapter_openshell::{
    OpenShellConnectionConfig, OpenShellRuntime, OpenShellTaskLogMode,
    validate_connections_bridge_gateway_origin,
};
use steward_ports::{
    InferenceCapabilities, InferenceObservation, InferencePlane, InferenceRequest, PortError,
    ProvisionedInference,
};
use steward_store::{PgStore, TaskOrchestrationMode};
use steward_types::InferenceMode;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinError, JoinSet};
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::server::TlsStream;

#[cfg(not(test))]
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(25);
const MAX_PENDING_TLS_HANDSHAKES: usize = 64;
const GITHUB_ATTESTATION_TRUST_MODE: &str = "github-attestation";
const OPERATOR_PINNED_TRUST_MODE: &str = "operator-pinned";

#[derive(Clone, Debug, Eq, PartialEq)]
struct VerifiedConnectionsBridgeArtifact {
    image_reference: String,
    trust_mode: String,
    digest: String,
}

#[derive(Clone)]
enum DeploymentInferencePlane {
    Stock(LiteLlmAdapter),
    Managed(steward_controller::ManagedInferencePlane),
}

impl InferencePlane for DeploymentInferencePlane {
    fn capabilities(&self) -> InferenceCapabilities {
        match self {
            Self::Stock(plane) => plane.capabilities(),
            Self::Managed(plane) => plane.capabilities(),
        }
    }

    fn usage_report_timeout(&self) -> Duration {
        match self {
            Self::Stock(plane) => plane.usage_report_timeout(),
            Self::Managed(plane) => plane.usage_report_timeout(),
        }
    }

    async fn validate_configuration(
        &self,
        models: &[steward_types::ModelRef],
        budget: &steward_types::Budget,
    ) -> Result<(), PortError> {
        match self {
            Self::Stock(plane) => plane.validate_configuration(models, budget).await,
            Self::Managed(plane) => plane.validate_configuration(models, budget).await,
        }
    }

    async fn provision(
        &self,
        request: &InferenceRequest,
    ) -> Result<ProvisionedInference, PortError> {
        match self {
            Self::Stock(plane) => plane.provision(request).await,
            Self::Managed(plane) => plane.provision(request).await,
        }
    }

    async fn reconcile_configuration(&self, request: &InferenceRequest) -> Result<(), PortError> {
        match self {
            Self::Stock(plane) => plane.reconcile_configuration(request).await,
            Self::Managed(plane) => plane.reconcile_configuration(request).await,
        }
    }

    async fn observe(&self, request: &InferenceRequest) -> Result<InferenceObservation, PortError> {
        match self {
            Self::Stock(plane) => plane.observe(request).await,
            Self::Managed(plane) => plane.observe(request).await,
        }
    }

    async fn revoke(&self, request: &InferenceRequest) -> Result<(), PortError> {
        match self {
            Self::Stock(plane) => plane.revoke(request).await,
            Self::Managed(plane) => plane.revoke(request).await,
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    rustls_crypto_provider::install()?;
    if env::args().nth(1).as_deref() == Some("validate-jira-config") {
        jira_adapter()?;
        return Ok(());
    }
    if env::args().nth(1).as_deref() == Some("validate-core-config") {
        core_only_configuration()?;
        return Ok(());
    }
    if !execution_enabled()? {
        return run_core_only().await;
    }
    let openshell_config = openshell_connection_config()?;
    let client = Client::try_default().await?;
    let sandbox_runtime = OpenShellRuntime::connect(openshell_config)
        .await
        .map_err(|error| io::Error::other(format!("OpenShell connection failed: {error:?}")))?;
    if env::var("STEWARD_S0_BOOTSTRAP").as_deref() == Ok("1") {
        steward_controller::run_controller(client, sandbox_runtime).await;
        return Ok(());
    }

    let database_url = required("STEWARD_DATABASE_URL")?;
    let task_orchestration_mode = task_orchestration_mode()?;
    let store = PgStore::connect(&database_url).await?;
    store.migrate().await?;
    let inference = match inference_mode()? {
        InferenceMode::Stock => DeploymentInferencePlane::Stock(
            LiteLlmAdapter::new_with_spend_log_timeout(
                LiteLlmConfig {
                    base_url: required("STEWARD_LITELLM_URL")?,
                    master_key: required("STEWARD_LITELLM_MASTER_KEY")?,
                },
                litellm_spend_log_timeout()?,
            )
            .map_err(|error| {
                io::Error::other(format!("inference plane configuration failed: {error:?}"))
            })?,
        ),
        InferenceMode::Managed => {
            DeploymentInferencePlane::Managed(steward_controller::ManagedInferencePlane)
        }
    };
    let controller_config = runtime_controller_config()?;
    let listener = tls_listener(
        &env::var("STEWARD_WEBHOOK_BIND").unwrap_or_else(|_| "0.0.0.0:8443".to_owned()),
        &required("STEWARD_TLS_CERT_DER")?,
        &required("STEWARD_TLS_KEY_DER")?,
    )
    .await?;
    let webhook = axum::serve(
        listener,
        steward_controller::webhook_router_for_controller_with_catalog(
            store.clone(),
            inference.clone(),
            required("STEWARD_CONTROLLER_USERNAME")?,
            required("STEWARD_APISERVER_USERNAME")?,
        ),
    );
    if task_orchestration_mode.is_active() {
        let decisions = jira_adapter()?;
        let approval_dispatcher =
            steward_controller::run_task_approval_dispatcher(store.clone(), decisions);
        let controller = steward_controller::run_controller_with_planes_config(
            client,
            sandbox_runtime,
            inference,
            store,
            task_orchestration_mode,
            controller_config,
        );
        tokio::select! {
            result = webhook => result?,
            () = approval_dispatcher => return Err(io::Error::other("task approval dispatcher exited").into()),
            () = controller => return Err(io::Error::other("controller exited").into()),
        }
    } else {
        let controller = steward_controller::run_controller_with_planes_config(
            client,
            sandbox_runtime,
            inference,
            store,
            task_orchestration_mode,
            controller_config,
        );
        tokio::select! {
            result = webhook => result?,
            () = controller => return Err(io::Error::other("controller exited").into()),
        }
    }
    Ok(())
}

fn execution_enabled() -> Result<bool, io::Error> {
    match env::var("STEWARD_EXECUTION_ENABLED") {
        Ok(value) if value == "true" => Ok(true),
        Ok(value) if value == "false" => Ok(false),
        Err(env::VarError::NotPresent) => Ok(true),
        _ => Err(io::Error::other(
            "STEWARD_EXECUTION_ENABLED must be true or false",
        )),
    }
}

fn inference_mode() -> Result<InferenceMode, io::Error> {
    let value = env::var("STEWARD_INFERENCE_MODE").unwrap_or_else(|_| "stock".to_owned());
    parse_inference_mode(&value)
}

fn runtime_controller_config() -> Result<steward_controller::RuntimeControllerConfig, io::Error> {
    match env::var("STEWARD_INFERENCE_OBSERVATION_INTERVAL_SECONDS") {
        Ok(value) => parse_runtime_controller_config(Some(&value)),
        Err(env::VarError::NotPresent) => parse_runtime_controller_config(None),
        Err(env::VarError::NotUnicode(_)) => Err(io::Error::other(
            "STEWARD_INFERENCE_OBSERVATION_INTERVAL_SECONDS must be Unicode",
        )),
    }
}

fn litellm_spend_log_timeout() -> Result<Duration, io::Error> {
    match env::var("STEWARD_LITELLM_SPEND_LOG_TIMEOUT_SECONDS") {
        Ok(value) => parse_litellm_spend_log_timeout(Some(&value)),
        Err(env::VarError::NotPresent) => parse_litellm_spend_log_timeout(None),
        Err(env::VarError::NotUnicode(_)) => Err(io::Error::other(
            "STEWARD_LITELLM_SPEND_LOG_TIMEOUT_SECONDS must be Unicode",
        )),
    }
}

fn parse_litellm_spend_log_timeout(value: Option<&str>) -> Result<Duration, io::Error> {
    let Some(value) = value else {
        return Ok(DEFAULT_SPEND_LOG_TIMEOUT);
    };
    let seconds = value.parse::<u64>().map_err(|_| {
        io::Error::other(
            "STEWARD_LITELLM_SPEND_LOG_TIMEOUT_SECONDS must be a positive whole number",
        )
    })?;
    if seconds == 0 {
        return Err(io::Error::other(
            "STEWARD_LITELLM_SPEND_LOG_TIMEOUT_SECONDS must be a positive whole number",
        ));
    }
    Ok(Duration::from_secs(seconds))
}

fn parse_runtime_controller_config(
    interval_seconds: Option<&str>,
) -> Result<steward_controller::RuntimeControllerConfig, io::Error> {
    let interval_seconds = interval_seconds
        .unwrap_or("15")
        .parse::<u64>()
        .map_err(|_| {
            io::Error::other(
                "STEWARD_INFERENCE_OBSERVATION_INTERVAL_SECONDS must be a whole number",
            )
        })?;
    steward_controller::RuntimeControllerConfig::new(Duration::from_secs(interval_seconds))
        .map_err(io::Error::other)
}

fn parse_inference_mode(value: &str) -> Result<InferenceMode, io::Error> {
    InferenceMode::parse(value).map_err(io::Error::other)
}

fn core_only_configuration() -> Result<(), io::Error> {
    if execution_enabled()? {
        return Err(io::Error::other(
            "core-only mode requires STEWARD_EXECUTION_ENABLED=false",
        ));
    }
    if task_orchestration_mode()?.is_active() {
        return Err(io::Error::other(
            "core-only mode requires staged Task orchestration",
        ));
    }
    Ok(())
}

async fn run_core_only() -> Result<(), Box<dyn Error>> {
    core_only_configuration()?;
    let client = Client::try_default().await?;
    let store = PgStore::connect(&required("STEWARD_DATABASE_URL")?).await?;
    store.migrate().await?;
    let listener = tls_listener(
        &env::var("STEWARD_WEBHOOK_BIND").unwrap_or_else(|_| "0.0.0.0:8443".to_owned()),
        &required("STEWARD_TLS_CERT_DER")?,
        &required("STEWARD_TLS_KEY_DER")?,
    )
    .await?;
    let webhook = axum::serve(
        listener,
        steward_controller::webhook_router_for_controller_with_catalog(
            store.clone(),
            steward_controller::NoInferencePlane,
            required("STEWARD_CONTROLLER_USERNAME")?,
            required("STEWARD_APISERVER_USERNAME")?,
        ),
    );
    let controller = steward_controller::run_controller_with_store(
        client,
        steward_controller::DisabledSandboxRuntime,
        store,
    );
    tokio::select! {
        result = webhook => result?,
        () = controller => return Err(io::Error::other("core-only controller exited").into()),
    }
    Ok(())
}

fn jira_adapter() -> Result<JiraAdapter, io::Error> {
    let optional = |name| match env::var(name) {
        Ok(value) => Ok(value),
        Err(env::VarError::NotPresent) => Ok(String::new()),
        Err(env::VarError::NotUnicode(_)) => {
            Err(io::Error::other(format!("{name} must be Unicode")))
        }
    };
    JiraAdapter::new(
        JiraConfig {
            base_url: optional("STEWARD_JIRA_BASE_URL")?,
            project_key: optional("STEWARD_JIRA_PROJECT_KEY")?,
            account_email: optional("STEWARD_JIRA_ACCOUNT_EMAIL")?,
        },
        optional("STEWARD_JIRA_TOKEN")?,
    )
    .map_err(|error| io::Error::other(format!("decision channel configuration failed: {error:?}")))
}

fn task_orchestration_mode() -> Result<TaskOrchestrationMode, io::Error> {
    let value = required("STEWARD_TASK_ORCHESTRATION_MODE")?;
    TaskOrchestrationMode::parse(&value)
        .map_err(|_| io::Error::other("STEWARD_TASK_ORCHESTRATION_MODE must be staged or active"))
}

fn required(name: &str) -> Result<String, io::Error> {
    env::var(name).map_err(|_| io::Error::other(format!("{name} is required")))
}

fn required_file(name: &str) -> Result<Vec<u8>, io::Error> {
    let path = required(name)?;
    fs::read(&path).map_err(|error| io::Error::other(format!("failed to read {name}: {error}")))
}

fn openshell_connection_config() -> Result<OpenShellConnectionConfig, io::Error> {
    let task_log_mode = openshell_task_log_mode(env::var("STEWARD_OPENSHELL_TASK_LOG_MODE"))?;
    let stable_bridge_image = verified_stable_bridge_image_configuration()?;
    let bridge_artifact = verified_connections_bridge_image_configuration()?;
    if let Some(artifact) = bridge_artifact.as_ref() {
        eprintln!("{}", connections_bridge_startup_log(artifact));
    }
    let bridge_image = bridge_artifact
        .as_ref()
        .map(|artifact| artifact.image_reference.clone());
    let bridge_artifact_trust_mode = bridge_artifact
        .as_ref()
        .map(|artifact| artifact.trust_mode.clone());
    Ok(OpenShellConnectionConfig {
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
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_default(),
        task_log_mode,
        stable_bridge_gateway_origin: bridge_gateway_origin_for_image(
            &stable_bridge_image,
            env::var("STEWARD_STABLE_BRIDGE_MCP_GW_ORIGIN").ok(),
            "STEWARD_STABLE_BRIDGE_MCP_GW_ORIGIN",
        )?,
        stable_bridge_image,
        bridge_gateway_origin: bridge_gateway_origin_for_image(
            &bridge_image,
            env::var("STEWARD_CONNECTIONS_MCP_GW_ORIGIN").ok(),
            "STEWARD_CONNECTIONS_MCP_GW_ORIGIN",
        )?,
        bridge_gateway_version: bridge_gateway_version_for_image(
            &bridge_image,
            env::var("STEWARD_CONNECTIONS_MCP_GW_VERSION").ok(),
        )?,
        bridge_runtime_namespace: bridge_image
            .as_ref()
            .map(|_| required("STEWARD_CONNECTIONS_RUNTIME_NAMESPACE"))
            .transpose()?,
        bridge_image,
        bridge_artifact_trust_mode,
        inference_endpoints: inference_endpoints(|name| env::var(name).ok()),
    })
}

/// The model gateway endpoints that agents use. They only help to explain a failed run, so an
/// unset endpoint is not an error.
fn inference_endpoints(read: impl Fn(&str) -> Option<String>) -> Vec<String> {
    [
        "STEWARD_TASK_INFERENCE_ENDPOINT",
        "STEWARD_TASK_ANTHROPIC_INFERENCE_ENDPOINT",
    ]
    .into_iter()
    .filter_map(read)
    .filter(|endpoint| !endpoint.is_empty())
    .collect()
}

fn connections_bridge_startup_log(artifact: &VerifiedConnectionsBridgeArtifact) -> String {
    format!(
        "connections bridge artifact: trust_mode={} digest={}",
        artifact.trust_mode, artifact.digest
    )
}

fn openshell_task_log_mode(
    value: Result<String, env::VarError>,
) -> Result<OpenShellTaskLogMode, io::Error> {
    match value {
        Err(env::VarError::NotPresent) => Ok(OpenShellTaskLogMode::Off),
        Ok(ref value) if value == "off" => Ok(OpenShellTaskLogMode::Off),
        Ok(ref value) if value == "full" => Ok(OpenShellTaskLogMode::Full),
        Ok(value) => Err(io::Error::other(format!(
            "STEWARD_OPENSHELL_TASK_LOG_MODE must be off or full, got {value:?}"
        ))),
        Err(env::VarError::NotUnicode(_)) => Err(io::Error::other(
            "STEWARD_OPENSHELL_TASK_LOG_MODE must be Unicode off or full",
        )),
    }
}

fn bridge_gateway_origin_for_image(
    bridge_image: &Option<String>,
    configured_origin: Option<String>,
    variable_name: &str,
) -> Result<Option<String>, io::Error> {
    match (bridge_image, configured_origin) {
        (None, None) => Ok(None),
        (Some(_), Some(origin)) => {
            validate_connections_bridge_gateway_origin(&origin).map_err(|error| {
                io::Error::other(format!(
                    "{variable_name} must be an exact HTTP(S) origin: {error:?}"
                ))
            })?;
            Ok(Some(origin))
        }
        (Some(_), None) => Err(io::Error::other(format!(
            "bridge image provenance requires {variable_name}"
        ))),
        (None, Some(_)) => Err(io::Error::other(format!(
            "{variable_name} requires bridge image provenance"
        ))),
    }
}

fn bridge_gateway_version_for_image(
    bridge_image: &Option<String>,
    configured_version: Option<String>,
) -> Result<Option<String>, io::Error> {
    match (bridge_image, configured_version) {
        (None, None) => Ok(None),
        (Some(_), Some(version)) if matches!(version.as_str(), "0.3.2" | "0.4.9") => {
            Ok(Some(version))
        }
        (Some(_), Some(_)) => Err(io::Error::other(
            "STEWARD_CONNECTIONS_MCP_GW_VERSION must be a supported authority-pinned release",
        )),
        (Some(_), None) => Err(io::Error::other(
            "bridge image provenance requires STEWARD_CONNECTIONS_MCP_GW_VERSION",
        )),
        (None, Some(_)) => Err(io::Error::other(
            "STEWARD_CONNECTIONS_MCP_GW_VERSION requires bridge image provenance",
        )),
    }
}

/// Reads one all-or-nothing artifact trust configuration. GitHub-attestation mode retains offline
/// provenance verification; operator-pinned mode accepts only an explicit canonical digest and
/// delegates provenance responsibility to the deployment system.
fn verified_connections_bridge_image_configuration()
-> Result<Option<VerifiedConnectionsBridgeArtifact>, io::Error> {
    let trust_mode = env::var("STEWARD_CONNECTIONS_BRIDGE_ARTIFACT_TRUST_MODE").ok();
    let image = env::var("STEWARD_CONNECTIONS_BRIDGE_IMAGE").ok();
    let signer_identity = env::var("STEWARD_CONNECTIONS_BRIDGE_SIGNER_IDENTITY").ok();
    let source_repository = env::var("STEWARD_CONNECTIONS_BRIDGE_SOURCE_REPOSITORY").ok();
    let source_commit = env::var("STEWARD_CONNECTIONS_BRIDGE_SOURCE_COMMIT").ok();
    let bundle_file = env::var("STEWARD_CONNECTIONS_BRIDGE_ATTESTATION_BUNDLE_FILE").ok();
    verify_connections_bridge_image_configuration(
        trust_mode,
        image,
        signer_identity,
        source_repository,
        source_commit,
        bundle_file,
    )
}

fn verify_connections_bridge_image_configuration(
    trust_mode: Option<String>,
    image: Option<String>,
    signer_identity: Option<String>,
    source_repository: Option<String>,
    source_commit: Option<String>,
    bundle_file: Option<String>,
) -> Result<Option<VerifiedConnectionsBridgeArtifact>, io::Error> {
    let configured = [
        image.as_ref(),
        signer_identity.as_ref(),
        source_repository.as_ref(),
        source_commit.as_ref(),
        bundle_file.as_ref(),
    ]
    .iter()
    .any(|value| value.is_some());
    if !configured {
        return match trust_mode {
            None => Ok(None),
            Some(_) => Err(io::Error::other(
                "connections bridge trust mode requires a complete bridge configuration",
            )),
        };
    }
    let normalized_mode = trust_mode.unwrap_or_else(|| GITHUB_ATTESTATION_TRUST_MODE.to_owned());
    match normalized_mode.as_str() {
        GITHUB_ATTESTATION_TRUST_MODE => verified_bridge_image_configuration(
            image,
            signer_identity,
            source_repository,
            source_commit,
            bundle_file,
        )
        .map(|verified| {
            verified.map(|image_reference| VerifiedConnectionsBridgeArtifact {
                digest: image_digest(&image_reference).to_owned(),
                image_reference,
                trust_mode: GITHUB_ATTESTATION_TRUST_MODE.to_owned(),
            })
        }),
        OPERATOR_PINNED_TRUST_MODE => {
            if [
                signer_identity.as_deref(),
                source_repository.as_deref(),
                source_commit.as_deref(),
                bundle_file.as_deref(),
            ]
            .iter()
            .flatten()
            .any(|value| !value.is_empty())
            {
                return Err(io::Error::other(
                    "operator-pinned connections bridge cannot include attestation configuration",
                ));
            }
            let image_reference = image.ok_or_else(|| {
                io::Error::other("operator-pinned connections bridge image is required")
            })?;
            if !valid_operator_pinned_image(&image_reference) {
                return Err(io::Error::other(
                    "operator-pinned connections bridge image must be an exact canonical sha256 OCI reference",
                ));
            }
            Ok(Some(VerifiedConnectionsBridgeArtifact {
                digest: image_digest(&image_reference).to_owned(),
                image_reference,
                trust_mode: OPERATOR_PINNED_TRUST_MODE.to_owned(),
            }))
        }
        _ => Err(io::Error::other(
            "STEWARD_CONNECTIONS_BRIDGE_ARTIFACT_TRUST_MODE must be github-attestation or operator-pinned",
        )),
    }
}

fn image_digest(image_reference: &str) -> &str {
    image_reference
        .rsplit_once('@')
        .map_or("invalid", |(_, digest)| digest)
}

fn valid_operator_pinned_image(value: &str) -> bool {
    if value
        .bytes()
        .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        || value.matches('@').count() != 1
        || value.contains("://")
    {
        return false;
    }
    let Some((repository, digest)) = value.split_once('@') else {
        return false;
    };
    let mut components = repository.split('/');
    let Some(registry) = components.next() else {
        return false;
    };
    let (registry, port) = registry
        .split_once(':')
        .map_or((registry, None), |(registry, port)| (registry, Some(port)));
    let valid_component = |component: &str| {
        !component.is_empty()
            && component.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            })
    };
    if !valid_component(registry)
        || port
            .is_some_and(|port| port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()))
        || components.any(|component| !valid_component(component))
    {
        return false;
    }
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn verified_stable_bridge_image_configuration() -> Result<Option<String>, io::Error> {
    verified_bridge_image_configuration(
        env::var("STEWARD_STABLE_BRIDGE_IMAGE").ok(),
        env::var("STEWARD_STABLE_BRIDGE_SIGNER_IDENTITY").ok(),
        env::var("STEWARD_STABLE_BRIDGE_SOURCE_REPOSITORY").ok(),
        env::var("STEWARD_STABLE_BRIDGE_SOURCE_COMMIT").ok(),
        env::var("STEWARD_STABLE_BRIDGE_ATTESTATION_BUNDLE_FILE").ok(),
    )
}

fn verified_bridge_image_configuration(
    image: Option<String>,
    signer_identity: Option<String>,
    source_repository: Option<String>,
    source_commit: Option<String>,
    bundle_file: Option<String>,
) -> Result<Option<String>, io::Error> {
    let values = [
        image.as_ref(),
        signer_identity.as_ref(),
        source_repository.as_ref(),
        source_commit.as_ref(),
        bundle_file.as_ref(),
    ];
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    if values.iter().any(Option::is_none) {
        return Err(io::Error::other(
            "bridge image provenance requires image, signer identity, source repository, source commit, and attestation bundle together",
        ));
    }
    let bundle = fs::read_to_string(
        bundle_file
            .as_deref()
            .ok_or_else(|| io::Error::other("bridge image provenance bundle path is required"))?,
    )
    .map_err(|_| io::Error::other("read bridge image provenance bundle"))?;
    verify_bridge_image_provenance(
        image,
        signer_identity,
        source_repository,
        source_commit,
        Some(bundle),
    )
}

fn verify_bridge_image_provenance(
    image: Option<String>,
    signer_identity: Option<String>,
    source_repository: Option<String>,
    source_commit: Option<String>,
    bundle: Option<String>,
) -> Result<Option<String>, io::Error> {
    let values = [
        image.as_ref(),
        signer_identity.as_ref(),
        source_repository.as_ref(),
        source_commit.as_ref(),
        bundle.as_ref(),
    ];
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    if values.iter().any(Option::is_none) {
        return Err(io::Error::other(
            "bridge image provenance requires image, signer identity, source repository, source commit, and attestation bundle together",
        ));
    }
    GitHubArtifactVerifier::from_jsonl(
        image.ok_or_else(|| io::Error::other("bridge image is required"))?,
        signer_identity.ok_or_else(|| io::Error::other("bridge signer identity is required"))?,
        source_repository
            .ok_or_else(|| io::Error::other("bridge source repository is required"))?,
        source_commit.ok_or_else(|| io::Error::other("bridge source commit is required"))?,
        &bundle.ok_or_else(|| io::Error::other("bridge image provenance bundle is required"))?,
    )
    .map_err(|_| io::Error::other("bridge image provenance configuration is invalid"))?
    .verify()
    .map(|artifact| Some(artifact.image_reference().to_owned()))
    .map_err(|_| io::Error::other("bridge image provenance is unverified"))
}

async fn tls_listener(
    bind: &str,
    certificate_path: &str,
    private_key_path: &str,
) -> Result<TlsListener, Box<dyn Error>> {
    let (certificates, private_key) =
        decode_tls_material(fs::read(certificate_path)?, fs::read(private_key_path)?)?;
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certificates, private_key)?;
    Ok(TlsListener {
        acceptor: TlsAcceptor::from(Arc::new(config)),
        handshakes: JoinSet::new(),
        listener: TcpListener::bind(bind).await?,
    })
}

fn decode_tls_material(
    certificate_bytes: Vec<u8>,
    private_key_bytes: Vec<u8>,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), Box<dyn Error>> {
    let certificates = if certificate_bytes.starts_with(b"-----BEGIN") {
        CertificateDer::pem_slice_iter(&certificate_bytes).collect::<Result<Vec<_>, _>>()?
    } else {
        vec![CertificateDer::from(certificate_bytes)]
    };
    if certificates.is_empty() {
        return Err(io::Error::other("TLS certificate file contains no certificates").into());
    }
    let private_key = if private_key_bytes.starts_with(b"-----BEGIN") {
        PrivateKeyDer::from_pem_slice(&private_key_bytes)?
    } else {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private_key_bytes))
    };
    Ok((certificates, private_key))
}

struct TlsListener {
    acceptor: TlsAcceptor,
    handshakes: JoinSet<Option<TlsConnection>>,
    listener: TcpListener,
}

type TlsConnection = (TlsStream<TcpStream>, std::net::SocketAddr);
type JoinedHandshake = Option<Result<Option<TlsConnection>, JoinError>>;

fn completed_handshake(result: JoinedHandshake) -> Option<TlsConnection> {
    match result {
        Some(Ok(connection)) => connection,
        Some(Err(error)) => {
            eprintln!("webhook TLS handshake task failed: {error}");
            None
        }
        None => None,
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if self.handshakes.len() >= MAX_PENDING_TLS_HANDSHAKES {
                if let Some(connection) = completed_handshake(self.handshakes.join_next().await) {
                    return connection;
                }
                continue;
            }
            let has_pending_handshakes = !self.handshakes.is_empty();
            tokio::select! {
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, address)) => {
                        let acceptor = self.acceptor.clone();
                        self.handshakes.spawn(async move {
                            match timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                                Ok(Ok(stream)) => Some((stream, address)),
                                Ok(Err(error)) => {
                                    eprintln!("webhook TLS handshake failed: {error}");
                                    None
                                }
                                Err(_) => {
                                    eprintln!("webhook TLS handshake timed out");
                                    None
                                }
                            }
                        });
                    }
                    Err(error) => {
                        eprintln!("webhook listener accept failed: {error}");
                        sleep(Duration::from_secs(1)).await;
                    }
                },
                completed = self.handshakes.join_next(), if has_pending_handshakes => {
                    if let Some(connection) = completed_handshake(completed) {
                        return connection;
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::serve::Listener;
    use tokio::io::AsyncReadExt;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;
    use tokio_rustls::TlsAcceptor;
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::rustls::server::ResolvesServerCertUsingSni;

    use super::{
        DeploymentInferencePlane, GITHUB_ATTESTATION_TRUST_MODE, OPERATOR_PINNED_TRUST_MODE,
        TlsListener, bridge_gateway_origin_for_image, bridge_gateway_version_for_image,
        connections_bridge_startup_log, decode_tls_material, inference_endpoints,
        openshell_task_log_mode, parse_inference_mode, parse_litellm_spend_log_timeout,
        parse_runtime_controller_config, rustls_crypto_provider, verify_bridge_image_provenance,
        verify_connections_bridge_image_configuration,
    };
    use steward_adapter_litellm::{LiteLlmAdapter, LiteLlmConfig};
    use steward_adapter_openshell::OpenShellTaskLogMode;
    use steward_ports::InferencePlane;

    #[test]
    fn task_log_mode_accepts_unset_off_and_full() -> Result<(), String> {
        assert_eq!(
            openshell_task_log_mode(Err(std::env::VarError::NotPresent))
                .map_err(|error| error.to_string())?,
            OpenShellTaskLogMode::Off
        );
        assert_eq!(
            openshell_task_log_mode(Ok("off".to_owned())).map_err(|error| error.to_string())?,
            OpenShellTaskLogMode::Off
        );
        assert_eq!(
            openshell_task_log_mode(Ok("full".to_owned())).map_err(|error| error.to_string())?,
            OpenShellTaskLogMode::Full
        );
        Ok(())
    }

    #[test]
    fn model_gateway_endpoints_are_optional_configuration() {
        assert!(inference_endpoints(|_| None).is_empty());
        assert!(inference_endpoints(|_| Some(String::new())).is_empty());
        assert_eq!(
            inference_endpoints(|name| Some(format!("https://{name}.example.test"))),
            [
                "https://STEWARD_TASK_INFERENCE_ENDPOINT.example.test",
                "https://STEWARD_TASK_ANTHROPIC_INFERENCE_ENDPOINT.example.test",
            ]
        );
    }

    #[test]
    fn managed_inference_mode_is_accepted_by_controller_startup() {
        assert_eq!(
            parse_inference_mode("stock").ok(),
            Some(steward_types::InferenceMode::Stock)
        );
        assert_eq!(
            parse_inference_mode("managed").ok(),
            Some(steward_types::InferenceMode::Managed),
            "the controller must activate the managed inference plane without provisioning stock keys"
        );
    }

    #[test]
    fn inference_observation_interval_respects_the_settlement_window() -> Result<(), String> {
        assert_eq!(
            parse_runtime_controller_config(None)
                .map_err(|error| error.to_string())?
                .inference_observation_interval(),
            Duration::from_secs(15)
        );
        assert!(parse_runtime_controller_config(Some("11")).is_err());
        assert!(parse_runtime_controller_config(Some("61")).is_err());
        assert_eq!(
            parse_runtime_controller_config(Some("30"))
                .map_err(|error| error.to_string())?
                .inference_observation_interval(),
            Duration::from_secs(30)
        );
        Ok(())
    }

    #[test]
    fn litellm_spend_log_timeout_uses_the_default_and_configured_seconds() -> Result<(), String> {
        assert_eq!(
            parse_litellm_spend_log_timeout(None).map_err(|error| error.to_string())?,
            Duration::from_secs(10)
        );
        assert_eq!(
            parse_litellm_spend_log_timeout(Some("17")).map_err(|error| error.to_string())?,
            Duration::from_secs(17)
        );
        for invalid in ["", "0", "1.5", "forever"] {
            assert!(
                parse_litellm_spend_log_timeout(Some(invalid)).is_err(),
                "invalid timeout {invalid:?} was accepted"
            );
        }
        Ok(())
    }

    #[test]
    fn deployment_inference_plane_preserves_the_configured_usage_report_timeout()
    -> Result<(), String> {
        let plane = DeploymentInferencePlane::Stock(
            LiteLlmAdapter::new_with_spend_log_timeout(
                LiteLlmConfig {
                    base_url: "http://127.0.0.1:1".to_owned(),
                    master_key: "fixture-management-value".to_owned(),
                },
                Duration::from_secs(17),
            )
            .map_err(|error| format!("test inference plane configuration failed: {error:?}"))?,
        );

        assert_eq!(plane.usage_report_timeout(), Duration::from_secs(17));
        Ok(())
    }

    #[test]
    fn task_log_mode_rejects_every_other_value_with_the_setting_name() -> Result<(), String> {
        for invalid in ["", "OFF", "verbose", "full "] {
            let error = openshell_task_log_mode(Ok(invalid.to_owned()))
                .err()
                .ok_or_else(|| format!("unsupported task log mode {invalid:?} was accepted"))?;
            assert!(
                error
                    .to_string()
                    .contains("STEWARD_OPENSHELL_TASK_LOG_MODE")
                    && error.to_string().contains("off or full"),
                "the startup error must identify the setting and its accepted values"
            );
        }
        let non_unicode = openshell_task_log_mode(Err(std::env::VarError::NotUnicode(
            std::ffi::OsString::from("not-a-mode"),
        )))
        .err()
        .ok_or_else(|| "a non-Unicode task log mode was accepted".to_owned())?;
        assert!(
            non_unicode
                .to_string()
                .contains("STEWARD_OPENSHELL_TASK_LOG_MODE"),
            "a non-Unicode startup error must identify the setting"
        );
        Ok(())
    }

    #[test]
    fn bridge_image_configuration_is_all_or_nothing_and_fails_closed() -> Result<(), String> {
        assert_eq!(
            verify_bridge_image_provenance(None, None, None, None, None)
                .map_err(|error| error.to_string())?,
            None
        );
        assert!(
            verify_bridge_image_provenance(
                Some("registry.example.test/steward-bridge@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()),
                None,
                None,
                None,
                None,
            )
            .is_err(),
            "a bare image reference cannot bypass provenance verification"
        );
        assert!(
            verify_bridge_image_provenance(
                Some("registry.example.test/steward-bridge@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()),
                Some("https://github.com/example-org/steward/.github/workflows/release.yml@refs/tags/v0.1.0".to_owned()),
                Some("https://github.com/example-org/steward".to_owned()),
                Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()),
                Some("not-a-signed-bundle".to_owned()),
            )
            .is_err(),
            "an unverifiable configured bridge is rejected before OpenShell is contacted"
        );
        Ok(())
    }

    #[test]
    fn connections_bridge_operator_pinned_mode_is_explicit_strict_and_unattested()
    -> Result<(), String> {
        let digest = "a".repeat(64);
        let image = format!("registry.example.test:5000/team/bridge@sha256:{digest}");
        let verified = verify_connections_bridge_image_configuration(
            Some(OPERATOR_PINNED_TRUST_MODE.to_owned()),
            Some(image.clone()),
            None,
            None,
            None,
            None,
        )
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "operator-pinned configuration was treated as disabled".to_owned())?;
        assert_eq!(verified.image_reference, image);
        assert_eq!(verified.trust_mode, OPERATOR_PINNED_TRUST_MODE);
        assert_eq!(verified.digest, format!("sha256:{digest}"));

        for invalid in [
            "registry.example.test/team/bridge:latest".to_owned(),
            format!("registry.example.test/team/bridge:tag@sha256:{digest}"),
            format!("registry.example.test/team/bridge@@sha256:{digest}"),
            format!("registry.example.test//team/bridge@sha256:{digest}"),
            format!("https://registry.example.test/team/bridge@sha256:{digest}"),
            format!("registry.example.test/team/bridge @sha256:{digest}"),
            format!(
                "registry.example.test/team/bridge@sha256:{}",
                "A".repeat(64)
            ),
        ] {
            assert!(
                verify_connections_bridge_image_configuration(
                    Some(OPERATOR_PINNED_TRUST_MODE.to_owned()),
                    Some(invalid.clone()),
                    None,
                    None,
                    None,
                    None,
                )
                .is_err(),
                "operator-pinned startup accepted {invalid:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn connections_bridge_trust_mode_defaults_to_github_and_rejects_contradictions() {
        let image = Some(
            "registry.example.test/team/bridge@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .to_owned(),
        );
        let default_result = verify_connections_bridge_image_configuration(
            None,
            image.clone(),
            None,
            None,
            None,
            None,
        );
        assert!(matches!(
            default_result,
            Err(ref error) if error.to_string().contains("provenance")
        ));

        assert!(
            verify_connections_bridge_image_configuration(
                Some(OPERATOR_PINNED_TRUST_MODE.to_owned()),
                image.clone(),
                Some("configured-signer".to_owned()),
                None,
                None,
                None,
            )
            .is_err(),
            "operator trust must reject even partial attestation configuration"
        );
        assert!(
            verify_connections_bridge_image_configuration(
                Some("unknown".to_owned()),
                image,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        assert_eq!(GITHUB_ATTESTATION_TRUST_MODE, "github-attestation");
    }

    #[test]
    fn connections_bridge_startup_log_contains_only_mode_and_digest() -> Result<(), String> {
        let image = "private-registry.example.test/team/bridge@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let artifact = verify_connections_bridge_image_configuration(
            Some(OPERATOR_PINNED_TRUST_MODE.to_owned()),
            Some(image.to_owned()),
            None,
            None,
            None,
            None,
        )
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "operator artifact is missing".to_owned())?;
        let log = connections_bridge_startup_log(&artifact);
        assert!(log.contains("trust_mode=operator-pinned"));
        assert!(log.contains("digest=sha256:"));
        assert!(!log.contains("private-registry") && !log.contains("team/bridge"));
        Ok(())
    }

    #[test]
    fn bridge_gateway_origin_is_paired_with_a_verified_bridge_image() {
        let image = Some(
            "registry.example.test/steward-bridge@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        );
        assert!(
            bridge_gateway_origin_for_image(&image, None, "STEWARD_CONNECTIONS_MCP_GW_ORIGIN",)
                .is_err(),
            "the controller must not construct a bridge-capable runtime without its server-owned gateway origin"
        );
        assert!(
            bridge_gateway_origin_for_image(
                &None,
                Some("https://mcp-gw.example.test".to_owned()),
                "STEWARD_CONNECTIONS_MCP_GW_ORIGIN",
            )
            .is_err(),
            "a gateway origin cannot turn on the bridge without verified image provenance"
        );
    }

    #[test]
    fn bridge_gateway_version_is_paired_and_exactly_pinned() {
        let image = Some(
            "registry.example.test/steward-bridge@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        );
        assert!(
            matches!(
                bridge_gateway_version_for_image(&image, Some("0.3.2".to_owned())),
                Ok(Some(ref version)) if version == "0.3.2"
            ),
            "the exact authority-pinned gateway version must be retained"
        );
        assert!(
            bridge_gateway_version_for_image(&image, Some("0.3.1".to_owned())).is_err(),
            "an incompatible deployed OAuth contract must fail controller startup"
        );
        assert!(bridge_gateway_version_for_image(&image, None).is_err());
        assert!(bridge_gateway_version_for_image(&None, Some("0.3.2".to_owned())).is_err());
    }

    #[test]
    fn bridge_gateway_origin_is_rejected_before_controller_startup_when_not_exact() {
        let image = Some(
            "registry.example.test/steward-bridge@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        );
        for invalid_origin in [
            " https://mcp-gw.example.test",
            "https://bridge-user@mcp-gw.example.test",
            "https://mcp-gw.example.test:70000",
            "https://mcp-gw.example.test:0",
            "https://mcp-gw.example.test/path",
            "https://mcp-gw.example.test?target=other",
            "https://mcp-gw.example.test#fragment",
        ] {
            assert!(
                bridge_gateway_origin_for_image(
                    &image,
                    Some(invalid_origin.to_owned()),
                    "STEWARD_CONNECTIONS_MCP_GW_ORIGIN",
                )
                .is_err(),
                "controller startup must reject non-exact bridge origin {invalid_origin:?}"
            );
        }
        let accepted_origin = bridge_gateway_origin_for_image(
            &image,
            Some("https://mcp-gw.example.test:8443".to_owned()),
            "STEWARD_CONNECTIONS_MCP_GW_ORIGIN",
        );
        assert!(
            matches!(accepted_origin, Ok(Some(ref origin)) if origin == "https://mcp-gw.example.test:8443"),
            "an exact HTTPS origin must be accepted and retained before controller startup"
        );
    }

    #[test]
    fn cert_manager_pem_tls_material_is_decoded() -> Result<(), String> {
        let private_key_pem = [
            b"-----BEGIN ".as_slice(),
            b"PRIVATE KEY-----\nBAUG\n-----END PRIVATE KEY-----\n".as_slice(),
        ]
        .concat();
        let (certificates, private_key) = decode_tls_material(
            b"-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n".to_vec(),
            private_key_pem,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(certificates.len(), 1);
        assert_eq!(certificates[0].as_ref(), &[1, 2, 3]);
        assert_eq!(private_key.secret_der(), &[4, 5, 6]);
        Ok(())
    }

    #[tokio::test]
    async fn stalled_tls_handshakes_do_not_serialize_acceptance() -> Result<(), String> {
        rustls_crypto_provider::install().map_err(|error| error.to_string())?;
        let tcp = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| format!("bind test listener: {error}"))?;
        let address = tcp
            .local_addr()
            .map_err(|error| format!("read test listener address: {error}"))?;
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(ResolvesServerCertUsingSni::new()));
        let mut listener = TlsListener {
            acceptor: TlsAcceptor::from(Arc::new(config)),
            handshakes: tokio::task::JoinSet::new(),
            listener: tcp,
        };
        let task = tokio::spawn(async move { listener.accept().await });
        let mut stalled = Vec::new();
        for _ in 0..6 {
            stalled.push(
                TcpStream::connect(address)
                    .await
                    .map_err(|error| format!("connect stalled client: {error}"))?,
            );
        }
        let closed = timeout(Duration::from_millis(100), async {
            for stream in &mut stalled {
                let mut byte = [0_u8; 1];
                let read = stream
                    .read(&mut byte)
                    .await
                    .map_err(|error| format!("read stalled client: {error}"))?;
                if read != 0 {
                    return Err("stalled TLS client received unexpected bytes".to_owned());
                }
            }
            Ok::<(), String>(())
        })
        .await;
        task.abort();
        assert!(
            matches!(closed, Ok(Ok(()))),
            "stalled TLS handshakes must time out concurrently"
        );
        Ok(())
    }
}
