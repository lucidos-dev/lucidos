use crate::{
    diagnostic_transport, gateway_hop::HopCaller, remote_gateways::RemoteGateway,
    server::GatewayState,
};
use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use lucidos_diagnostic_log::{
    bundle::{
        Note, Recording, ReportDestination, ReportRequest, SentResult, MAINTAINER_KEYS,
        MAINTAINER_UNAVAILABLE, MAX_NOTE_CHARS, NOTE_CONSENT,
    },
    sent::{SentReport, SentReports},
    snapshot::{SnapshotRequest, MAX_REPORT_REQUEST_BYTES},
};
use lucidos_gateway_base::{
    auth::{self, AuthenticatedDevice, AuthenticatedLocalProcess},
    error::ApiError,
    registry::Workspace,
};
use lucidos_gateway_diagnostics::{
    diagnostic_bundle::{self, BuiltReport},
    diagnostic_drop::{self, Ciphertext},
};
use lucidos_gateway_stamp::{
    diagnostic_send,
    owner_approval::{
        body_sha256_hex, OwnerApprovalBinding, OwnerApprovalCardKind,
        REASON_APPROVAL_ATTESTATION_REQUIRED,
    },
    HEADER_DEVICE_SESSION, HEADER_GATEWAY_STAMP,
};
use serde::{Deserialize, Serialize};
use std::{convert::Infallible, time::Duration};
use tokio::sync::mpsc;

pub(crate) const SEND_PROGRESS_MEDIA: &str = "application/x-ndjson";

static OPERATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[cfg(test)]
pub(crate) static ENABLED_REPORT_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) fn router() -> Router<GatewayState> {
    Router::new()
        .nest("/~/api/v1/diagnostic-bundles", user_export_routes())
        .route(diagnostic_send::AGENT_SEND_PATH, post(send_agent))
        .layer(DefaultBodyLimit::max(MAX_REPORT_REQUEST_BYTES))
        .layer(axum::middleware::from_fn(crate::control::control_authz))
}

/// Admin-hop routes mounted under `/~/api/gateway/v1/admin/diagnostic-bundles`.
/// Excludes `agent-send`, which stays local-process-only on the source gateway.
pub(crate) fn admin_hop_routes() -> Router<GatewayState> {
    user_export_routes().layer(DefaultBodyLimit::max(MAX_REPORT_REQUEST_BYTES))
}

pub(crate) fn user_export_routes() -> Router<GatewayState> {
    Router::new()
        .route("/options", get(options))
        .route("/send", post(send))
        .route("/download", post(download))
}

pub(crate) fn is_owner_device(
    state: &GatewayState,
    device: &AuthenticatedDevice,
    headers: &HeaderMap,
) -> bool {
    !headers.contains_key(auth::HEADER_AGENT_ORIGIN_TOKEN)
        && !headers.contains_key(HEADER_DEVICE_SESSION)
        && state
            .paired_devices()
            .devices
            .iter()
            .any(|pair| pair.id == device.id)
}

enum DiagnosticCaller {
    Local(AuthenticatedDevice),
    Hop(HopCaller),
}

impl DiagnosticCaller {
    fn local_device(&self) -> Option<&AuthenticatedDevice> {
        match self {
            Self::Local(device) => Some(device),
            Self::Hop(_) => None,
        }
    }

    fn device_id(self) -> String {
        match self {
            Self::Local(device) => device.id,
            Self::Hop(caller) => caller.device_id,
        }
    }
}

fn owner_caller(
    state: &GatewayState,
    device: Option<Extension<AuthenticatedDevice>>,
    hop_caller: Option<Extension<HopCaller>>,
    headers: &HeaderMap,
) -> Result<DiagnosticCaller, ApiError> {
    let refusal = || ApiError::forbidden("An owner device must confirm diagnostic reports");
    if let Some(Extension(caller)) = hop_caller {
        if !caller.diagnostic_owner {
            return Err(refusal());
        }
        return Ok(DiagnosticCaller::Hop(caller));
    }
    let Extension(device) = device.ok_or_else(refusal)?;
    if !is_owner_device(state, &device, headers) {
        return Err(refusal());
    }
    Ok(DiagnosticCaller::Local(device))
}

#[derive(Deserialize)]
struct OptionRequest {
    source: String,
    #[serde(default)]
    contextual: bool,
}

#[derive(Serialize)]
struct DestinationOption {
    destination: ReportDestination,
    label: String,
    consent: String,
    unavailable: Option<&'static str>,
}

#[derive(Serialize)]
struct ReportOptions {
    destinations: Vec<DestinationOption>,
    unreachable_gateways: Vec<String>,
    note_max_chars: usize,
    note_consent: &'static str,
}

async fn options(
    State(state): State<GatewayState>,
    device: Option<Extension<AuthenticatedDevice>>,
    hop_caller: Option<Extension<HopCaller>>,
    headers: HeaderMap,
    Query(request): Query<OptionRequest>,
) -> Result<Json<ReportOptions>, ApiError> {
    let caller = owner_caller(&state, device, hop_caller, &headers)?;
    let mut workspaces = state.registered_workspaces();
    if !workspaces.iter().any(|ws| ws.id == request.source) {
        return Err(ApiError::not_found(
            "Open the source workspace directly on its gateway to send diagnostics",
        ));
    }
    let ready = state.delivery_ready_workspaces().await;
    workspaces.sort_by_key(|ws| !ready.contains(&ws.id));
    let option = |destination: ReportDestination, label, unavailable| DestinationOption {
        consent: destination.consent(request.contextual),
        destination,
        label,
        unavailable,
    };
    let mut destinations = vec![option(
        ReportDestination::Maintainer,
        "Lucidos maintainer".into(),
        MAINTAINER_KEYS.is_empty().then_some(MAINTAINER_UNAVAILABLE),
    )];
    destinations.extend(workspaces.into_iter().map(|ws| {
        option(
            ReportDestination::Workspace { workspace: ws.id },
            ws.name,
            None,
        )
    }));
    let mut unreachable_gateways = Vec::new();
    for remote in crate::remote_workspaces::list_for_device(&state, caller.local_device()).await {
        match remote.listing {
            crate::remote_workspaces::Listing::Reachable { workspaces } => {
                destinations.extend(workspaces.into_iter().map(|ws| {
                    option(
                        ReportDestination::PairedWorkspace {
                            pairing: remote.gateway.clone(),
                            workspace: ws.id,
                            pairing_id: remote.pairing_id.clone(),
                        },
                        format!("{} @{}", ws.name, remote.gateway),
                        None,
                    )
                }));
            }
            crate::remote_workspaces::Listing::Unreachable { .. } => {
                unreachable_gateways.push(remote.gateway)
            }
        }
    }
    Ok(Json(ReportOptions {
        destinations,
        unreachable_gateways,
        note_max_chars: MAX_NOTE_CHARS,
        note_consent: NOTE_CONSENT,
    }))
}

struct Report {
    source: Workspace,
    destination: ReportDestination,
    options: SnapshotRequest,
}

impl Report {
    fn new(state: &GatewayState, request: ReportRequest) -> Result<Self, ApiError> {
        let source = state
            .registered_workspaces()
            .into_iter()
            .find(|ws| ws.id == request.source)
            .ok_or_else(|| ApiError::not_found("The source workspace is not registered"))?;
        if request.destination == ReportDestination::Maintainer && MAINTAINER_KEYS.is_empty() {
            return Err(maintainer_unavailable());
        }
        let note = request
            .note
            .as_deref()
            .filter(|note| !note.is_empty())
            .map(Note::new)
            .transpose()
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        Ok(Self {
            source,
            destination: request.destination,
            options: SnapshotRequest {
                note,
                context: request.context,
            },
        })
    }

    async fn collect(&mut self, state: &GatewayState) -> Result<BuiltReport, ApiError> {
        diagnostic_bundle::collect(
            bundle_inputs(state, &self.source),
            self.destination.rendering(),
            std::mem::take(&mut self.options),
        )
        .await
        .map_err(|failure| {
            lucidos_gateway_base::log!(
                "diagnostic bundle preparation failed: {}",
                lucidos_diagnostic_log::private(failure.log_detail)
            );
            ApiError::with_status(StatusCode::SERVICE_UNAVAILABLE, failure.user_message).unchanged()
        })
    }
}

fn bundle_inputs(state: &GatewayState, workspace: &Workspace) -> diagnostic_bundle::BundleInputs {
    diagnostic_bundle::BundleInputs {
        gateway_build: crate::server::GATEWAY_BUILD_ID,
        app_data: state.app_data().clone(),
        workspace_dir: workspace.resolve_dir(state.app_data()),
        client_data: diagnostic_bundle::client_data_dir()
            .filter(|_| state.has_desktop_client() && state.allows_client_diagnostics()),
        boot_failure: state.boot_failure(&workspace.id),
        engine: state
            .engine_address(&workspace.id)
            .map(|address| (address, state.local_token().to_string())),
    }
}

enum Receiver {
    Maintainer,
    Local(String),
    Paired {
        remote: Box<RemoteGateway>,
        target: String,
    },
}

impl Receiver {
    fn resolve(state: &GatewayState, destination: &ReportDestination) -> Result<Self, ApiError> {
        match destination {
            ReportDestination::Workspace { workspace } => state
                .registered_workspaces()
                .into_iter()
                .find(|entry| entry.id == *workspace)
                .map(|entry| Self::Local(entry.id))
                .ok_or_else(|| ApiError::not_found("The receiving workspace is not registered")),
            ReportDestination::PairedWorkspace {
                pairing,
                workspace,
                pairing_id,
            } => {
                if !lucidos_gateway_stamp::is_plain_target(workspace) {
                    return Err(ApiError::bad_request("Invalid paired workspace identifier"));
                }
                let (remote, _) = state
                    .remote_gateways()
                    .pairing_snapshot(pairing)
                    .ok_or_else(|| ApiError::not_found("The receiving gateway is not paired"))?;
                if remote.pairing_id != *pairing_id {
                    return Err(ApiError::conflict(
                        "The receiving pairing changed. Reopen diagnostics to select it again.",
                    ));
                }
                Ok(Self::Paired {
                    remote: Box::new(remote),
                    target: workspace.clone(),
                })
            }
            ReportDestination::Maintainer => Ok(Self::Maintainer),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiagnosticExportAction {
    Send,
    Download,
}

impl DiagnosticExportAction {
    fn card_kind(self) -> OwnerApprovalCardKind {
        match self {
            Self::Send => OwnerApprovalCardKind::DiagnosticSend,
            Self::Download => OwnerApprovalCardKind::DiagnosticDownload,
        }
    }

    pub(crate) fn decision(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Download => "download",
        }
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn approval_attestation_required() -> ApiError {
    ApiError::forbidden("Approval attestation is required to export diagnostics")
        .with_reason(REASON_APPROVAL_ATTESTATION_REQUIRED)
        .unchanged()
}

pub(crate) fn verify_owner_export_approval(
    state: &GatewayState,
    device_id: &str,
    headers: &HeaderMap,
    action: DiagnosticExportAction,
    source: &str,
    body: &[u8],
) -> Result<(String, String), ApiError> {
    let signed = crate::approval_keys::read_approval_headers(headers)
        .map_err(ApiError::from)?
        .ok_or_else(approval_attestation_required)?;
    let body_digest = body_sha256_hex(body);
    let binding = OwnerApprovalBinding {
        card_kind: action.card_kind(),
        thread_id: source,
        card_or_request_id: &body_digest,
        decision: action.decision(),
        persist_scope: "",
        always_deny: false,
    };
    let now = chrono::Utc::now().timestamp();
    state
        .approval_keys()
        .verify_approval_signature(&crate::approval_keys::VerifyApprovalInput {
            device_id,
            key_id: signed.key_id,
            nonce: signed.nonce,
            timestamp: signed.timestamp,
            signature_b64: signed.signature_b64,
            binding: &binding,
            now,
        })
        .map(|_| (body_digest, signed.nonce.to_string()))
        .map_err(ApiError::from)
}

pub(crate) fn verify_admin_hop_export_approval(
    state: &GatewayState,
    device_id: &str,
    headers: &HeaderMap,
    rest: &str,
    remote_pairing_id: &str,
    body: &[u8],
) -> Result<Option<(DiagnosticExportAction, String, String)>, ApiError> {
    let action = match rest.strip_prefix("/diagnostic-bundles").unwrap_or(rest) {
        "/send" => DiagnosticExportAction::Send,
        "/download" => DiagnosticExportAction::Download,
        _ => return Ok(None),
    };
    if matches!(
        crate::approval_keys::read_approval_headers(headers),
        Ok(None)
    ) {
        return Err(approval_attestation_required());
    }
    let request = parse_report_request(body)?;
    let source_scope = format!("{}@{}", request.source, remote_pairing_id);
    let (body_digest, nonce) =
        verify_owner_export_approval(state, device_id, headers, action, &source_scope, body)?;
    Ok(Some((action, body_digest, nonce)))
}

fn parse_report_request(body: &[u8]) -> Result<ReportRequest, ApiError> {
    serde_json::from_slice(body)
        .map_err(|_| ApiError::bad_request("Invalid diagnostic report request").unchanged())
}

fn verify_export_caller_approval(
    state: &GatewayState,
    caller: &DiagnosticCaller,
    headers: &HeaderMap,
    action: DiagnosticExportAction,
    body: &[u8],
) -> Result<ReportRequest, ApiError> {
    match caller {
        DiagnosticCaller::Local(dev) => {
            if matches!(
                crate::approval_keys::read_approval_headers(headers),
                Ok(None)
            ) {
                return Err(approval_attestation_required());
            }
            let request = parse_report_request(body)?;
            verify_owner_export_approval(state, &dev.id, headers, action, &request.source, body)?;
            Ok(request)
        }
        DiagnosticCaller::Hop(hop) => {
            let credential =
                header_str(headers, crate::gateway_protocol::HEADER_GATEWAY_CREDENTIAL)
                    .unwrap_or_default();
            let body_digest = body_sha256_hex(body);
            let Some((nonce, claim_issued_at)) = crate::relay::stamped_diagnostic_approval(
                headers,
                credential,
                action.decision(),
                &body_digest,
            ) else {
                return Err(approval_attestation_required());
            };
            let request = parse_report_request(body)?;
            let now = chrono::Utc::now().timestamp();
            state
                .approval_keys()
                .consume_relayed_nonce(&hop.device_id, &nonce, claim_issued_at, now)
                .map_err(ApiError::from)?;
            Ok(request)
        }
    }
}

pub(crate) fn accepts_send_progress(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|entry| {
            let mut parts = entry.split(';').map(str::trim);
            parts
                .next()
                .is_some_and(|media| media.eq_ignore_ascii_case(SEND_PROGRESS_MEDIA))
                && parts.all(|part| {
                    let Some((name, value)) = part.split_once('=') else {
                        return true;
                    };
                    !name.trim().eq_ignore_ascii_case("q")
                        || value
                            .trim()
                            .parse::<f32>()
                            .is_ok_and(|q| q > 0.0 && q <= 1.0)
                })
        })
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum SendStage {
    Collecting,
    Encrypting,
    Uploading,
    Recording,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum SendProgressEvent<'a> {
    Stage {
        stage: SendStage,
    },
    Done {
        result: &'a SentResult,
    },
    Error {
        status: u16,
        error: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        changed: Option<bool>,
    },
}

impl SendProgressEvent<'_> {
    fn emit(self, progress: Option<&mpsc::UnboundedSender<Bytes>>) {
        if let Some(progress) = progress {
            let mut line = serde_json::to_vec(&self).expect("diagnostic progress is serializable");
            line.push(b'\n');
            let _ = progress.send(line.into());
        }
    }
}

async fn send(
    State(state): State<GatewayState>,
    device: Option<Extension<AuthenticatedDevice>>,
    hop_caller: Option<Extension<HopCaller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = owner_caller(&state, device, hop_caller, &headers)?;
    let request = verify_export_caller_approval(
        &state,
        &caller,
        &headers,
        DiagnosticExportAction::Send,
        &body,
    )?;
    send_report(
        state,
        request,
        Consent::Device(caller.device_id()),
        accepts_send_progress(&headers),
    )
    .await
}

enum Consent {
    Device(String),
    Spent(String),
}

async fn send_agent(
    State(state): State<GatewayState>,
    local: Option<Extension<AuthenticatedLocalProcess>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let refusal = || {
        ApiError::forbidden(
            "An owner-approved diagnostic send must enter through its source engine",
        )
    };
    if local.is_none() {
        return Err(refusal());
    }
    let field = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let permission = field(diagnostic_send::HEADER_APPROVAL).ok_or_else(refusal)?;
    let stamp = field(HEADER_GATEWAY_STAMP).ok_or_else(refusal)?;
    let request: ReportRequest = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("Invalid diagnostic request"))?;
    let key = state.stamp_key(&request.source).ok_or_else(refusal)?;
    if !key.verify_now(
        stamp,
        diagnostic_send::claim(&request.source, permission, &diagnostic_send::digest(&body)),
    ) {
        return Err(refusal());
    }
    send_report(state, request, Consent::Spent(permission.into()), false).await
}

async fn send_report(
    state: GatewayState,
    request: ReportRequest,
    consent: Consent,
    stream_progress: bool,
) -> Result<Response, ApiError> {
    let report = Report::new(&state, request)?;
    let receiver = Receiver::resolve(&state, &report.destination)?;
    let permit = OPERATIONS.try_acquire().map_err(|_| busy())?;
    let device_id = match consent {
        Consent::Device(device_id) => Some(device_id),
        Consent::Spent(permission) => {
            state
                .paired_gateways()
                .accept_operation_nonce(&report.source.id, &permission)
                .map_err(ApiError::conflict)?;
            None
        }
    };
    let (progress, frames) = stream_progress.then(mpsc::unbounded_channel).unzip();
    // INVARIANT: A disconnected caller cannot leave a delivered bundle without a receipt attempt.
    let delivery = tokio::spawn(async move {
        let result = deliver(state, report, receiver, device_id, progress.as_ref()).await;
        drop(permit);
        let event = match &result {
            Ok(result) => SendProgressEvent::Done { result },
            Err(err) => SendProgressEvent::Error {
                status: err.status().as_u16(),
                error: err.message(),
                changed: err.is_unchanged().then_some(false),
            },
        };
        event.emit(progress.as_ref());
        result
    });
    if let Some(frames) = frames {
        let body = Body::from_stream(futures::stream::unfold(frames, |mut frames| async {
            frames
                .recv()
                .await
                .map(|line| (Ok::<_, Infallible>(line), frames))
        }));
        return Ok((
            [
                (header::CONTENT_TYPE, SEND_PROGRESS_MEDIA),
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            body,
        )
            .into_response());
    }
    let result = delivery
        .await
        .map_err(|_| ApiError::internal("The diagnostic send did not complete"))??;
    Ok(Json(result).into_response())
}

async fn deliver(
    state: GatewayState,
    mut report: Report,
    receiver: Receiver,
    device_id: Option<String>,
    progress: Option<&mpsc::UnboundedSender<Bytes>>,
) -> Result<SentResult, ApiError> {
    let mark = |stage| SendProgressEvent::Stage { stage }.emit(progress);
    mark(SendStage::Collecting);
    let BuiltReport { bytes, sources } = report.collect(&state).await?;
    let id = SentReport::new_id();
    let claim = || {
        diagnostic_transport::delivery(
            &format!("workspace:{}", report.source.id),
            &id.to_string(),
            &bytes,
        )
    };
    let plain_size = bytes.len();
    let (report_code, size_bytes) = match receiver {
        Receiver::Maintainer => {
            mark(SendStage::Encrypting);
            let ciphertext = encrypt(bytes).await?;
            let size = ciphertext.size_bytes();
            mark(SendStage::Uploading);
            (
                Some(String::from(diagnostic_drop::upload(ciphertext).await?)),
                size,
            )
        }
        Receiver::Local(target) => {
            mark(SendStage::Uploading);
            diagnostic_transport::send_local(&state, &target, claim()?, bytes).await?;
            (None, plain_size)
        }
        Receiver::Paired { remote, target } => {
            mark(SendStage::Uploading);
            diagnostic_transport::send_paired(&state, &remote, &target, claim()?, bytes).await?;
            (None, plain_size)
        }
    };
    let destination = report.destination.label();
    let receipt = SentReport {
        id,
        destination: destination.clone(),
        report_code: report_code.clone(),
        size_bytes: size_bytes as u64,
        sources,
        device_id,
    };
    mark(SendStage::Recording);
    let recording = record_sent(&state, &report.source, receipt).await;
    Ok(SentResult {
        destination,
        report_code,
        recording,
    })
}

async fn record_sent(state: &GatewayState, workspace: &Workspace, report: SentReport) -> Recording {
    let dir = workspace.resolve_dir(state.app_data());
    let saved = tokio::task::spawn_blocking(move || SentReports::new(&dir).record(&report)).await;
    if !matches!(saved, Ok(Ok(()))) {
        lucidos_gateway_base::log!(
            "diagnostic report delivery succeeded but receipt storage failed"
        );
        return Recording::Unavailable;
    }
    let Some(address) = state.engine_address(&workspace.id) else {
        return Recording::Pending;
    };
    let request = axum::http::Request::post("/api/v1/diagnostic-bundles/sent")
        .body(Body::empty())
        .expect("static diagnostic receipt request");
    let result = tokio::time::timeout(
        Duration::from_secs(12),
        lucidos_gateway_base::engine_hop::send(
            &address,
            request,
            lucidos_gateway_base::engine_hop::Credential::Local(state.local_token()),
        ),
    )
    .await;
    if matches!(result, Ok(Ok(response)) if response.status().is_success()) {
        Recording::Recorded
    } else {
        Recording::Pending
    }
}

fn busy() -> ApiError {
    ApiError::too_many_requests("Another diagnostic report is being prepared")
}

fn maintainer_unavailable() -> ApiError {
    ApiError::with_status(StatusCode::SERVICE_UNAVAILABLE, MAINTAINER_UNAVAILABLE).unchanged()
}

async fn encrypt(bytes: Vec<u8>) -> Result<Ciphertext, ApiError> {
    let error =
        || ApiError::internal("Could not encrypt the maintainer diagnostic bundle").unchanged();
    tokio::task::spawn_blocking(move || Ciphertext::encrypt(&bytes, MAINTAINER_KEYS))
        .await
        .map_err(|_| error())?
        .map_err(|_| error())
}

async fn download(
    State(state): State<GatewayState>,
    device: Option<Extension<AuthenticatedDevice>>,
    hop_caller: Option<Extension<HopCaller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = owner_caller(&state, device, hop_caller, &headers)?;
    let request = verify_export_caller_approval(
        &state,
        &caller,
        &headers,
        DiagnosticExportAction::Download,
        &body,
    )?;
    let mut report = Report::new(&state, request)?;
    Receiver::resolve(&state, &report.destination)?;
    let permit = OPERATIONS.try_acquire().map_err(|_| busy())?;
    let maintainer = report.destination == ReportDestination::Maintainer;
    let bytes = tokio::spawn(async move {
        let _permit = permit;
        let bytes = report.collect(&state).await?.bytes;
        if maintainer {
            Ok(encrypt(bytes).await?.into_bytes())
        } else {
            Ok::<_, ApiError>(bytes)
        }
    })
    .await
    .map_err(|_| ApiError::internal("The diagnostic download did not complete"))??;
    let (media, filename) = if maintainer {
        (
            "application/octet-stream",
            "attachment; filename=diagnostics.age",
        )
    } else {
        (
            "application/zstd",
            "attachment; filename=diagnostics.json.zst",
        )
    };
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_TYPE, media),
            (header::CONTENT_DISPOSITION, filename),
        ],
        bytes,
    )
        .into_response())
}

#[cfg(test)]
#[path = "diagnostic_report_tests.rs"]
mod tests;
