use crate::blobs::{BlobStore, MAX_BLOB_BYTES};
use crate::config::{apply_settings_patch, generate_secret_hex, save_config, PersistedConfig};
use crate::hardware::{probe_hardware, HostHardwareInfo};
use crate::models::{
    delete_cached_model, ensure_model_downloaded, import_model_bytes, list_cached_models,
    prune_obsolete_models, read_cached_model_file,
};
use crate::protocol::{
    AgentEvent, AgentSettingsPatch, BlobUploadResponse, CapabilitiesResponse, HealthResponse,
    JobRequest, JobResponse, ModelDownloadRequest, ModelPruneRequest, ModelPruneResponse,
    PairRequest, PairResponse, RuntimeInfo, APP_VERSION, DEFAULT_PORT, MAX_PORT, PROTOCOL_VERSION,
};
use crate::security::{
    apply_security_headers, check_origin, constant_time_eq, handle_preflight, is_valid_model_key,
    sanitize_blob_content_type, verify_token,
};
use crate::onnx_worker::validate_agent_spec;
use crate::worker_host::{cleanup_stale_temp_jobs, WorkerSupervisor};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use futures_util::Stream;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, RwLock};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tracing::info;
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<RwLock<PersistedConfig>>,
    pub pairing_code: Arc<RwLock<String>>,
    pub hardware: Arc<HostHardwareInfo>,
    pub blobs: BlobStore,
    pub worker: WorkerSupervisor,
    pub events_tx: broadcast::Sender<AgentEvent>,
    pub last_client_seen: Arc<RwLock<Option<Instant>>>,
}

pub async fn bind_local_listener() -> Result<(TcpListener, u16), String> {
    for port in DEFAULT_PORT..=MAX_PORT {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        if let Ok(listener) = TcpListener::bind(addr).await {
            return Ok((listener, port));
        }
    }
    Err(format!(
        "Не удалось занять локальный порт в диапазоне {DEFAULT_PORT}..{MAX_PORT}"
    ))
}

pub fn build_app_state(mut cfg: PersistedConfig) -> AppState {
    cleanup_stale_temp_jobs();
    let (events_tx, _) = broadcast::channel(128);
    let worker = WorkerSupervisor::new(events_tx.clone());
    let hardware = Arc::new(probe_hardware());
    let pairing_code = generate_secret_hex(16);

    // On dual-GPU laptops (iGPU at DXGI 0 + discrete NVIDIA/AMD at DXGI 1), automatically select
    // the discrete GPU unless the user explicitly picked an adapter or the saved index no longer exists.
    let saved_gpu_exists = hardware
        .gpus
        .iter()
        .any(|g| g.index == cfg.settings.gpu_index);
    if !hardware.gpus.is_empty()
        && (!cfg.gpu_index_user_selected || !saved_gpu_exists)
        && cfg.settings.gpu_index != hardware.preferred_gpu_index
    {
        info!(
            "Auto-selecting preferred GPU adapter {} (was {})",
            hardware.preferred_gpu_index, cfg.settings.gpu_index
        );
        cfg.settings.gpu_index = hardware.preferred_gpu_index;
        cfg.settings.model_overrides.clear();
        cfg.calibration_app_version = None;
        cfg.calibration_updated_at = None;
        save_config(&cfg);
    }

    // If hardware changed since last calibration, automatically clear old per-model overrides
    // so new GPU/CPU does not inherit stale disables or slow fallbacks.
    if let Some(ref prev_fp) = cfg.calibration_hardware_fp {
        if prev_fp != &hardware.hardware_fingerprint && !cfg.settings.model_overrides.is_empty() {
            info!(
                "Hardware fingerprint changed ({prev_fp} -> {}), clearing stale model overrides",
                hardware.hardware_fingerprint
            );
            cfg.settings.model_overrides.clear();
            save_config(&cfg);
        }
    }

    AppState {
        config: Arc::new(RwLock::new(cfg)),
        pairing_code: Arc::new(RwLock::new(pairing_code)),
        hardware,
        blobs: BlobStore::new(),
        worker,
        events_tx,
        last_client_seen: Arc::new(RwLock::new(None)),
    }
}

pub fn spawn_background_housekeeping(state: AppState, rt: &tokio::runtime::Handle) {
    rt.spawn(async move {
        // Trim startup DXGI/DLL working-set pages right after boot so idle footprint stays ~10 MB
        tokio::time::sleep(Duration::from_secs(2)).await;
        crate::worker_host::trim_host_working_set();

        let mut interval = tokio::time::interval(Duration::from_secs(3));
        loop {
            interval.tick().await;
            let freed_blobs = state.blobs.gc_expired().await;
            let idle_sec = state.config.read().await.settings.idle_unload_sec;
            state.worker.shutdown_if_idle(idle_sec).await;
            if freed_blobs > 0 {
                let (_, is_processing, _) = state.worker.status().await;
                if !is_processing {
                    crate::worker_host::trim_host_working_set();
                }
            }
        }
    });
}

pub fn build_router(state: AppState) -> Router {
    let blob_routes = Router::new()
        .route("/v1/blobs", post(upload_blob))
        .layer(DefaultBodyLimit::max(MAX_BLOB_BYTES));

    let model_import_routes = Router::new()
        .route("/v1/models/{key}/import", post(post_model_import))
        .layer(DefaultBodyLimit::max(600 * 1024 * 1024));

    let protected_routes = Router::new()
        .route("/v1/unpair", post(post_unpair))
        .route("/v1/capabilities", get(get_capabilities))
        .route("/v1/settings", patch(patch_settings))
        .route("/v1/models", get(get_models))
        .route("/v1/models/prune", post(post_models_prune))
        .route("/v1/models/{key}/download", post(post_model_download))
        .route("/v1/models/{key}/file", get(get_model_file))
        .route("/v1/models/{key}", delete(delete_model))
        .route("/v1/blobs/{id}", get(get_blob).delete(delete_blob))
        .route("/v1/jobs", post(post_job))
        .route("/v1/jobs/{id}/cancel", post(post_job_cancel))
        .route("/v1/events", get(get_events))
        .merge(blob_routes)
        .merge(model_import_routes)
        .layer(middleware::from_fn_with_state(state.clone(), auth_middleware));

    Router::new()
        .route("/v1/health", get(get_health))
        .route("/v1/pair", post(post_pair))
        .merge(protected_routes)
        .layer(middleware::from_fn(security_middleware))
        .with_state(state)
}

async fn auth_middleware(
    State(state): State<AppState>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    if let Err(resp) = require_auth(&state, req.headers()).await {
        return resp;
    }
    next.run(req).await
}

async fn security_middleware(req: Request<axum::body::Body>, next: Next) -> Response {
    if let Some(preflight) = handle_preflight(req.headers(), req.method()) {
        return preflight;
    }

    let origin = match check_origin(req.headers()) {
        Ok(o) => o,
        Err(resp) => return resp,
    };

    let mut resp = next.run(req).await;
    apply_security_headers(resp.headers_mut(), origin.as_deref());
    resp
}

async fn get_health(State(state): State<AppState>) -> Json<HealthResponse> {
    let paired = state.config.read().await.agent_token.is_some();
    Json(HealthResponse {
        ok: true,
        version: APP_VERSION.to_string(),
        protocol_version: PROTOCOL_VERSION,
        paired,
    })
}

async fn post_pair(
    State(state): State<AppState>,
    Json(body): Json<PairRequest>,
) -> Result<Json<PairResponse>, Response> {
    let expected = state.pairing_code.read().await.clone();
    if !constant_time_eq(body.code.trim().as_bytes(), expected.as_bytes()) {
        return Err((StatusCode::UNAUTHORIZED, "Неверный или устаревший код подключения").into_response());
    }

    let token = {
        let mut cfg = state.config.write().await;
        let tok = cfg
            .agent_token
            .clone()
            .unwrap_or_else(|| generate_secret_hex(32));
        cfg.agent_token = Some(tok.clone());
        save_config(&cfg);
        tok
    };

    // Rotate one-time pairing code after successful exchange
    *state.pairing_code.write().await = generate_secret_hex(16);
    *state.last_client_seen.write().await = Some(Instant::now());
    info!("Browser paired successfully with Preseter Accelerator");

    Ok(Json(PairResponse {
        agent_token: token,
        protocol_version: PROTOCOL_VERSION,
        version: APP_VERSION.to_string(),
    }))
}

async fn post_unpair(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, Response> {
    require_auth(&state, &headers).await?;
    {
        let mut cfg = state.config.write().await;
        cfg.agent_token = None;
        save_config(&cfg);
    }
    *state.pairing_code.write().await = generate_secret_hex(16);
    *state.last_client_seen.write().await = None;
    state.worker.force_kill().await;
    info!("Browser unpaired from Preseter Accelerator");
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn require_auth(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    let expected = state.config.read().await.agent_token.clone();
    verify_token(headers, expected.as_deref())?;
    *state.last_client_seen.write().await = Some(Instant::now());
    Ok(())
}

async fn get_capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<CapabilitiesResponse>, Response> {
    require_auth(&state, &headers).await?;
    let (settings, cal_fp, cal_ver, cal_at) = {
        let cfg = state.config.read().await;
        (
            cfg.settings.clone(),
            cfg.calibration_hardware_fp.clone(),
            cfg.calibration_app_version.clone(),
            cfg.calibration_updated_at,
        )
    };
    let (worker_active, is_processing, loaded_model_key) = state.worker.status().await;

    let calibration_status = match (cal_fp.as_deref(), cal_ver.as_deref()) {
        (None, _) | (_, None) => "none",
        (Some(fp), _) if fp != state.hardware.hardware_fingerprint => "stale-hardware",
        (Some(_), Some(ver)) if ver != APP_VERSION => "stale-version",
        (Some(_), Some(_)) => "fresh",
    };

    Ok(Json(CapabilitiesResponse {
        protocol_version: PROTOCOL_VERSION,
        version: APP_VERSION.to_string(),
        os: state.hardware.os.clone(),
        arch: state.hardware.arch.clone(),
        cpu_model: state.hardware.cpu_model.clone(),
        cpu_cores: state.hardware.cpu_cores,
        total_ram_mb: state.hardware.total_ram_mb,
        gpus: state.hardware.gpus.clone(),
        available_providers: state.hardware.available_providers.clone(),
        runtimes: vec![RuntimeInfo {
            kind: "onnx".to_string(),
            version: "ort-2.0".to_string(),
            ready: true,
        }],
        tasks: vec!["remove-bg".to_string(), "upscale".to_string()],
        worker_active,
        is_processing,
        loaded_model_key,
        hardware_fingerprint: state.hardware.hardware_fingerprint.clone(),
        calibration_status: calibration_status.to_string(),
        calibration_app_version: cal_ver,
        calibration_updated_at: cal_at,
        settings,
    }))
}

async fn patch_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(patch): Json<AgentSettingsPatch>,
) -> Result<Json<CapabilitiesResponse>, Response> {
    require_auth(&state, &headers).await?;
    {
        let mut cfg = state.config.write().await;
        if let Err(err) = apply_settings_patch(
            &mut cfg,
            patch,
            &state.hardware.hardware_fingerprint,
            &state.hardware.gpus,
        ) {
            return Err((StatusCode::BAD_REQUEST, err).into_response());
        }
    }
    get_capabilities(State(state), headers).await
}

async fn get_models(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<crate::protocol::ModelEntry>>, Response> {
    require_auth(&state, &headers).await?;
    let models_dir = state.config.read().await.settings.models_dir.clone();
    Ok(Json(list_cached_models(&models_dir)))
}

async fn post_model_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
    Json(body): Json<ModelDownloadRequest>,
) -> Result<Json<serde_json::Value>, Response> {
    require_auth(&state, &headers).await?;
    if !is_valid_model_key(&key) {
        return Err((StatusCode::BAD_REQUEST, "Некорректный ключ модели").into_response());
    }
    let (models_dir, mirror_cfg) = {
        let cfg = state.config.read().await;
        (cfg.settings.models_dir.clone(), cfg.settings.mirror_config.clone())
    };

    ensure_model_downloaded(
        &models_dir,
        &key,
        &body.repo_id,
        &body.agent_spec,
        mirror_cfg.as_ref(),
        &state.events_tx,
        || false,
    )
    .await
    .map_err(|e| (StatusCode::BAD_GATEWAY, e).into_response())?;

    Ok(Json(serde_json::json!({ "ok": true, "modelKey": key })))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelImportQuery {
    repo_id: String,
    onnx_file: String,
}

async fn post_model_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
    Query(query): Query<ModelImportQuery>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, Response> {
    require_auth(&state, &headers).await?;
    let models_dir = state.config.read().await.settings.models_dir.clone();
    let size_bytes = import_model_bytes(
        &models_dir,
        &key,
        &query.repo_id,
        &query.onnx_file,
        &body,
        &state.events_tx,
    )
    .await
    .map_err(|e| (StatusCode::BAD_REQUEST, e).into_response())?;
    Ok(Json(serde_json::json!({ "ok": true, "modelKey": key, "sizeBytes": size_bytes })))
}

async fn get_model_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
) -> Result<Response, Response> {
    require_auth(&state, &headers).await?;
    let models_dir = state.config.read().await.settings.models_dir.clone();
    let (bytes, _onnx_file) = read_cached_model_file(&models_dir, &key)
        .await
        .map_err(|e| (StatusCode::NOT_FOUND, e).into_response())?;
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("application/octet-stream"),
    );
    Ok(resp)
}

async fn post_models_prune(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ModelPruneRequest>,
) -> Result<Json<ModelPruneResponse>, Response> {
    require_auth(&state, &headers).await?;
    let models_dir = state.config.read().await.settings.models_dir.clone();
    let removed_keys = prune_obsolete_models(&models_dir, &req.valid_models);
    Ok(Json(ModelPruneResponse {
        ok: true,
        removed_keys,
    }))
}

async fn delete_model(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
) -> Result<Json<serde_json::Value>, Response> {
    require_auth(&state, &headers).await?;
    let models_dir = state.config.read().await.settings.models_dir.clone();
    let deleted = delete_cached_model(&models_dir, &key)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e).into_response())?;
    Ok(Json(serde_json::json!({ "ok": true, "deleted": deleted })))
}

async fn upload_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<BlobUploadResponse>, Response> {
    require_auth(&state, &headers).await?;
    if body.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Пустой blob").into_response());
    }
    let content_type = sanitize_blob_content_type(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
    );
    let (blob_id, size_bytes) = state.blobs.put(body, content_type).await;
    Ok(Json(BlobUploadResponse {
        blob_id,
        size_bytes,
    }))
}

async fn get_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, Response> {
    require_auth(&state, &headers).await?;
    let Some((bytes, content_type)) = state.blobs.get(&id).await else {
        return Err((StatusCode::NOT_FOUND, "Blob не найден").into_response());
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    if let Ok(val) = HeaderValue::from_str(&content_type) {
        resp.headers_mut().insert("content-type", val);
    }
    Ok(resp)
}

async fn delete_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, Response> {
    require_auth(&state, &headers).await?;
    let deleted = state.blobs.delete(&id).await;
    Ok(Json(serde_json::json!({ "ok": true, "deleted": deleted })))
}

async fn post_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<JobRequest>,
) -> Result<Json<JobResponse>, Response> {
    require_auth(&state, &headers).await?;
    crate::lease::verify_lease_header(&headers)?;
    if !is_valid_model_key(&req.model_key) {
        return Err((StatusCode::BAD_REQUEST, "Некорректный modelKey").into_response());
    }
    if let Err(err) = validate_agent_spec(&req.task, &req.agent_spec) {
        return Err((StatusCode::BAD_REQUEST, err).into_response());
    }

    let Some((input_bytes, _)) = state.blobs.get(&req.inputs.image).await else {
        return Err((StatusCode::NOT_FOUND, "Входной blob не найден").into_response());
    };

    let (models_dir, mirror_cfg, base_provider, gpu_index, model_override) = {
        let cfg = state.config.read().await;
        (
            cfg.settings.models_dir.clone(),
            cfg.settings.mirror_config.clone(),
            cfg.settings.execution_provider.clone(),
            cfg.settings.gpu_index,
            cfg.settings.model_overrides.get(&req.model_key).cloned(),
        )
    };

    let explicit_override = req
        .params
        .get("providerOverride")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| matches!(*s, "auto" | "directml" | "directml-safe" | "cpu"));

    let provider = if let Some(ov) = explicit_override {
        ov.to_string()
    } else {
        match model_override.as_deref() {
            Some("disabled") => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Модель отключена после калибровки на этом компьютере. Повторите тест в разделе «Ускоритель» после обновления драйверов.",
                )
                    .into_response());
            }
            Some("directml") => "directml".to_string(),
            Some("directml-safe") => "directml-safe".to_string(),
            Some("cpu") => "cpu".to_string(),
            _ => base_provider,
        }
    };

    let job_id = req
        .client_job_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("job_{}", Uuid::new_v4().simple()));

    // Zero-friction: automatically download model on first use if not cached yet (cancelable by job_id)
    let worker_for_cancel = state.worker.clone();
    let job_id_for_cancel = job_id.clone();
    let model_path = ensure_model_downloaded(
        &models_dir,
        &req.model_key,
        &req.repo_id,
        &req.agent_spec,
        mirror_cfg.as_ref(),
        &state.events_tx,
        move || worker_for_cancel.is_job_cancelled(&job_id_for_cancel),
    )
    .await
    .map_err(|e| {
        state.worker.clear_cancelled_job(&job_id);
        (StatusCode::BAD_GATEWAY, e).into_response()
    })?;

    let tile_size = req
        .params
        .get("tileSize")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);
    let tile_overlap = req
        .params
        .get("tileOverlap")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);

    let (worker_resp, output_bytes) = state
        .worker
        .run_inference(
            &job_id,
            &req.task,
            &req.model_key,
            &model_path.to_string_lossy(),
            &input_bytes,
            &provider,
            gpu_index,
            &req.agent_spec,
            tile_size,
            tile_overlap,
        )
        .await
        .map_err(|e| {
            let status = if e.bad_request {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (status, e.message).into_response()
        })?;

    // Runtime self-learning: when auto-recovery switched a model to directml-safe or cpu,
    // persist that override immediately so future runs (even after reboot) skip the crash/TDR!
    // Note: intentionally do NOT set calibration_app_version here so UI does not claim full calibration is done.
    if explicit_override.is_none() {
        if let Some(ref learned) = worker_resp.learned_mode {
            let mut cfg = state.config.write().await;
            cfg.settings
                .model_overrides
                .insert(req.model_key.clone(), learned.clone());
            if cfg.calibration_hardware_fp.is_none() {
                cfg.calibration_hardware_fp = Some(state.hardware.hardware_fingerprint.clone());
            }
            save_config(&cfg);
            info!(
                "Self-learned optimal mode '{}' for model '{}' on hardware {}",
                learned, req.model_key, state.hardware.hardware_fingerprint
            );
        }
    }

    let output_mime = if worker_resp.output_kind.as_deref() == Some("rgb-bmp") {
        "image/bmp"
    } else {
        "image/png"
    };
    let (output_blob_id, _) = state.blobs.put(output_bytes, output_mime.to_string()).await;

    Ok(Json(JobResponse {
        job_id,
        status: "done".to_string(),
        output_blob_id: Some(output_blob_id),
        output_kind: worker_resp.output_kind,
        width: worker_resp.width,
        height: worker_resp.height,
        duration_ms: Some(worker_resp.duration_ms),
        provider_used: worker_resp.provider_used,
        learned_mode: worker_resp.learned_mode,
        error: None,
    }))
}

async fn post_job_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, Response> {
    require_auth(&state, &headers).await?;
    let killed_active = state.worker.cancel_job(&id).await;
    Ok(Json(serde_json::json!({ "ok": true, "killedActive": killed_active })))
}

async fn get_events(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, Response> {
    require_auth(&state, &headers).await?;
    let rx = state.events_tx.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(event) => serde_json::to_string(&event)
            .ok()
            .map(|json| Ok(Event::default().data(json))),
        Err(_) => None,
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}
