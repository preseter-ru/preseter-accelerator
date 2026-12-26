use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const PROTOCOL_VERSION: u32 = 1;
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_PORT: u16 = 17845;
pub const MAX_PORT: u16 = 17849;
pub const TOKEN_HEADER: &str = "x-preseter-agent-token";
pub const LEASE_HEADER: &str = "x-preseter-lease";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelMirrorConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_base_url: Option<String>,
    #[serde(default = "default_true")]
    pub allow_hf_dev_fallback: bool,
    #[serde(default = "default_ttl_days")]
    pub default_ttl_days: u32,
}

fn default_true() -> bool {
    true
}

fn default_ttl_days() -> u32 {
    30
}

impl Default for ModelMirrorConfig {
    fn default() -> Self {
        Self {
            primary_base_url: None,
            fallback_base_url: None,
            allow_hf_dev_fallback: true,
            default_ttl_days: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelAgentOnnxSpec {
    #[serde(default = "default_onnx_runtime")]
    pub runtime: String,
    pub onnx_file: String,
    #[serde(default)]
    pub extra_files: Option<Vec<String>>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub input_name: Option<String>,
    #[serde(default)]
    pub output_name: Option<String>,
    #[serde(default)]
    pub input_size: Option<u32>,
    #[serde(default = "default_mean")]
    pub mean: [f32; 3],
    #[serde(default = "default_std")]
    pub std: [f32; 3],
    #[serde(default = "default_tensor_dtype")]
    pub tensor_dtype: String,
    pub output_mode: String,
    #[serde(default)]
    pub scale_factor: Option<u32>,
    #[serde(default)]
    pub default_tile_size: Option<u32>,
    #[serde(default)]
    pub tile_overlap: Option<u32>,
}

fn default_onnx_runtime() -> String {
    "onnx".to_string()
}

fn default_mean() -> [f32; 3] {
    [0.0, 0.0, 0.0]
}

fn default_std() -> [f32; 3] {
    [1.0, 1.0, 1.0]
}

fn default_tensor_dtype() -> String {
    "fp32".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub ok: bool,
    pub version: String,
    pub protocol_version: u32,
    pub paired: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuInfo {
    pub index: u32,
    pub name: String,
    pub vram_mb: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_vram_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_integrated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeInfo {
    pub kind: String,
    pub version: String,
    pub ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSettings {
    pub execution_provider: String,
    pub gpu_index: u32,
    pub models_dir: String,
    pub idle_unload_sec: u64,
    pub autostart: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_config: Option<ModelMirrorConfig>,
    #[serde(default)]
    pub model_overrides: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSettingsPatch {
    pub execution_provider: Option<String>,
    pub gpu_index: Option<u32>,
    pub models_dir: Option<String>,
    pub idle_unload_sec: Option<u64>,
    pub autostart: Option<bool>,
    pub mirror_config: Option<ModelMirrorConfig>,
    pub model_overrides: Option<HashMap<String, String>>,
    pub mark_calibrated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesResponse {
    pub protocol_version: u32,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub cpu_model: String,
    pub cpu_cores: usize,
    pub total_ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub available_providers: Vec<String>,
    pub runtimes: Vec<RuntimeInfo>,
    pub tasks: Vec<String>,
    pub worker_active: bool,
    pub is_processing: bool,
    pub loaded_model_key: Option<String>,
    pub hardware_fingerprint: String,
    pub calibration_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calibration_app_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calibration_updated_at: Option<u64>,
    pub settings: AgentSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelEntry {
    pub model_key: String,
    pub repo_id: String,
    pub onnx_file: String,
    pub size_bytes: u64,
    pub downloaded_at: u64,
    pub ready: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadRequest {
    pub repo_id: String,
    pub agent_spec: ModelAgentOnnxSpec,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPruneItem {
    pub model_key: String,
    pub repo_id: String,
    pub onnx_file: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPruneRequest {
    pub valid_models: Vec<ModelPruneItem>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPruneResponse {
    pub ok: bool,
    pub removed_keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairRequest {
    pub code: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairResponse {
    pub agent_token: String,
    pub protocol_version: u32,
    pub version: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobUploadResponse {
    pub blob_id: String,
    pub size_bytes: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInputs {
    pub image: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRequest {
    #[serde(default)]
    pub client_job_id: Option<String>,
    pub task: String,
    pub model_key: String,
    pub repo_id: String,
    pub agent_spec: ModelAgentOnnxSpec,
    pub inputs: JobInputs,
    #[serde(default)]
    pub params: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobResponse {
    pub job_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_blob_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_used: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub learned_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AgentEvent {
    #[serde(rename_all = "camelCase")]
    ModelDownload {
        model_key: String,
        loaded_bytes: u64,
        total_bytes: u64,
        percent: u8,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    #[allow(dead_code)]
    #[serde(rename_all = "camelCase")]
    JobProgress {
        job_id: String,
        task: String,
        percent: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    WorkerState {
        worker_active: bool,
        loaded_model_key: Option<String>,
    },
}
