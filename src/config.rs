use crate::protocol::{AgentSettings, AgentSettingsPatch, GpuInfo};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::warn;

const APP_DIR_NAME: &str = "PreseterAccelerator";
const LEGACY_APP_DIR_NAME: &str = "PreseterLocalEngine";
const CONFIG_FILE_NAME: &str = "config.json";
const AUTOSTART_VALUE_NAME: &str = "PreseterAccelerator";
const LEGACY_AUTOSTART_VALUE_NAME: &str = "PreseterLocalEngine";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedConfig {
    pub agent_token: Option<String>,
    pub settings: AgentSettings,
    #[serde(default)]
    pub gpu_index_user_selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_hardware_fp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration_updated_at: Option<u64>,
}

pub fn app_data_dir() -> PathBuf {
    if let Some(msix_cache) = crate::package_env::msix_local_cache_dir() {
        return msix_cache.join(APP_DIR_NAME);
    }
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    let current = base.join(APP_DIR_NAME);
    let legacy = base.join(LEGACY_APP_DIR_NAME);
    // Seamless 1-time migration from pre-1.0 PreseterLocalEngine data folder (preserves models & pairing)
    if !current.exists() && legacy.exists() {
        if fs::rename(&legacy, &current).is_err() {
            return legacy;
        }
    }
    current
}

pub fn default_models_dir() -> PathBuf {
    app_data_dir().join("models")
}

pub fn config_path() -> PathBuf {
    app_data_dir().join(CONFIG_FILE_NAME)
}

pub fn generate_secret_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill(buf.as_mut_slice());
    hex::encode(buf)
}

pub fn load_or_create_config() -> PersistedConfig {
    let dir = app_data_dir();
    let _ = fs::create_dir_all(&dir);
    let path = config_path();

    if let Ok(raw) = fs::read_to_string(&path) {
        let clean = raw.trim_start_matches('\u{feff}');
        if let Ok(mut parsed) = serde_json::from_str::<PersistedConfig>(clean) {
            if parsed.settings.models_dir.trim().is_empty()
                || (!Path::new(&parsed.settings.models_dir).exists()
                    && parsed.settings.models_dir.contains(LEGACY_APP_DIR_NAME))
            {
                parsed.settings.models_dir = default_models_dir().to_string_lossy().to_string();
                save_config(&parsed);
            }
            // Migrate legacy 240s / 45s idle timeouts down to 15s so RAM/VRAM returns to ~10 MB quickly after a batch
            if parsed.settings.idle_unload_sec == 240 || parsed.settings.idle_unload_sec == 45 {
                parsed.settings.idle_unload_sec = 15;
                save_config(&parsed);
            }
            let _ = fs::create_dir_all(&parsed.settings.models_dir);
            return parsed;
        }
    }

    let models_dir = default_models_dir();
    let _ = fs::create_dir_all(&models_dir);

    let cfg = PersistedConfig {
        agent_token: None,
        settings: AgentSettings {
            execution_provider: "auto".to_string(),
            gpu_index: 0,
            models_dir: models_dir.to_string_lossy().to_string(),
            idle_unload_sec: 15,
            autostart: true,
            mirror_config: None,
            model_overrides: std::collections::HashMap::new(),
        },
        gpu_index_user_selected: false,
        calibration_hardware_fp: None,
        calibration_app_version: None,
        calibration_updated_at: None,
    };
    save_config(&cfg);
    // Apply default autostart on first launch ("download and forget")
    let _ = set_windows_autostart(cfg.settings.autostart);
    cfg
}

pub fn save_config(cfg: &PersistedConfig) {
    let dir = app_data_dir();
    let _ = fs::create_dir_all(&dir);
    let path = config_path();
    let tmp = dir.join(format!("config.{}.tmp", uuid::Uuid::new_v4().simple()));
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        if let Err(err) = fs::write(&tmp, &json) {
            warn!("Failed to write temporary config: {err}");
            return;
        }
        if let Err(err) = fs::rename(&tmp, &path) {
            warn!("Atomic rename of config.json failed ({err}), retrying direct write");
            let _ = fs::remove_file(&tmp);
            if let Err(err2) = fs::write(&path, &json) {
                warn!("Direct write of config.json failed: {err2}");
            }
        }
    }
}

pub fn validate_models_dir(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Путь к папке моделей не может быть пустым".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err("Укажите абсолютный путь к папке моделей".to_string());
    }
    let lower = trimmed.to_lowercase().replace('/', "\\");
    let forbidden_prefixes = [
        "c:\\windows",
        "c:\\program files",
        "c:\\program files (x86)",
        "c:\\programdata\\microsoft",
    ];
    for prefix in forbidden_prefixes {
        if lower == prefix || lower.starts_with(&format!("{prefix}\\")) {
            return Err("Нельзя использовать системную директорию Windows".to_string());
        }
    }
    fs::create_dir_all(&path)
        .map_err(|e| format!("Не удалось создать папку моделей: {e}"))?;
    Ok(path)
}

pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn apply_settings_patch(
    cfg: &mut PersistedConfig,
    patch: AgentSettingsPatch,
    current_hardware_fp: &str,
    available_gpus: &[GpuInfo],
) -> Result<(), String> {
    if let Some(provider) = patch.execution_provider {
        let allowed = ["auto", "directml", "cuda", "coreml", "cpu"];
        if !allowed.contains(&provider.as_str()) {
            return Err(format!("Неизвестный ускоритель: {provider}"));
        }
        cfg.settings.execution_provider = provider;
    }
    if let Some(gpu_index) = patch.gpu_index {
        let valid_gpu = if available_gpus.is_empty() {
            gpu_index == 0
        } else {
            available_gpus.iter().any(|g| g.index == gpu_index)
        };
        if !valid_gpu {
            return Err(format!(
                "Видеокарта с индексом {gpu_index} не найдена в системе"
            ));
        }
        let changed = cfg.settings.gpu_index != gpu_index;
        cfg.settings.gpu_index = gpu_index;
        cfg.gpu_index_user_selected = true;
        if changed {
            // Switching GPU invalidates previous per-model calibration overrides
            cfg.settings.model_overrides.clear();
            cfg.calibration_app_version = None;
            cfg.calibration_updated_at = None;
        }
    }
    if let Some(models_dir) = patch.models_dir {
        let valid = validate_models_dir(&models_dir)?;
        cfg.settings.models_dir = valid.to_string_lossy().to_string();
    }
    if let Some(idle_sec) = patch.idle_unload_sec {
        cfg.settings.idle_unload_sec = idle_sec.clamp(10, 3600);
    }
    if let Some(autostart) = patch.autostart {
        cfg.settings.autostart = autostart;
        if let Err(err) = set_windows_autostart(autostart) {
            warn!("Failed to update autostart registry entry: {err}");
        }
    }
    if let Some(mirror_config) = patch.mirror_config {
        cfg.settings.mirror_config = Some(mirror_config);
    }
    if let Some(overrides) = patch.model_overrides {
        let allowed_modes = ["auto", "directml", "directml-safe", "cpu", "disabled"];
        let mut clean = std::collections::HashMap::new();
        for (k, v) in overrides {
            if crate::security::is_valid_model_key(&k) && allowed_modes.contains(&v.as_str()) {
                if v != "auto" {
                    clean.insert(k, v);
                }
            }
        }
        cfg.settings.model_overrides = clean;
        if cfg.settings.model_overrides.is_empty() && patch.mark_calibrated != Some(true) {
            cfg.calibration_hardware_fp = None;
            cfg.calibration_app_version = None;
            cfg.calibration_updated_at = None;
        }
    }
    if patch.mark_calibrated == Some(true) {
        cfg.calibration_hardware_fp = Some(current_hardware_fp.to_string());
        cfg.calibration_app_version = Some(crate::protocol::APP_VERSION.to_string());
        cfg.calibration_updated_at = Some(now_unix_ms());
    }
    save_config(cfg);
    Ok(())
}

#[cfg(windows)]
pub fn set_windows_autostart(enabled: bool) -> Result<(), String> {
    // Inside Microsoft Store MSIX packages, startup is managed via Windows StartupTask
    // (declared in AppxManifest.xml), so we never write raw paths into HKCU\Run.
    if crate::package_env::is_packaged_msix() {
        return Ok(());
    }

    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (run_key, _) = hkcu
        .create_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run")
        .map_err(|e| e.to_string())?;

    // Always clean up legacy pre-1.0 autostart value so Windows never launches duplicates
    let _ = run_key.delete_value(LEGACY_AUTOSTART_VALUE_NAME);
    if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cmd = format!("\"{}\" --autostart", exe.to_string_lossy());
        run_key
            .set_value(AUTOSTART_VALUE_NAME, &cmd)
            .map_err(|e| e.to_string())?;
    } else {
        let _ = run_key.delete_value(AUTOSTART_VALUE_NAME);
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_windows_autostart(_enabled: bool) -> Result<(), String> {
    Ok(())
}

pub fn ensure_models_dir_exists(models_dir: &str) -> PathBuf {
    let p = Path::new(models_dir).to_path_buf();
    let _ = fs::create_dir_all(&p);
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::AgentSettings;

    fn dummy_cfg() -> PersistedConfig {
        PersistedConfig {
            agent_token: Some("tok".into()),
            settings: AgentSettings {
                execution_provider: "auto".into(),
                gpu_index: 0,
                models_dir: std::env::temp_dir().to_string_lossy().to_string(),
                idle_unload_sec: 15,
                autostart: false,
                mirror_config: None,
                model_overrides: std::collections::HashMap::new(),
            },
            gpu_index_user_selected: false,
            calibration_hardware_fp: None,
            calibration_app_version: None,
            calibration_updated_at: None,
        }
    }

    #[test]
    fn rejects_system_and_relative_models_dirs() {
        assert!(validate_models_dir("").is_err());
        assert!(validate_models_dir("relative\\dir").is_err());
        assert!(validate_models_dir("C:\\Windows").is_err());
        assert!(validate_models_dir("c:/windows/system32").is_err());
        assert!(validate_models_dir("C:\\Program Files\\Test").is_err());
        assert!(validate_models_dir("C:\\ProgramData\\Microsoft\\X").is_err());
    }

    #[test]
    fn validates_gpu_index_against_available_gpus() {
        let gpus = vec![GpuInfo {
            index: 0,
            name: "RTX 3060".into(),
            vram_mb: 12000,
            shared_vram_mb: None,
            is_integrated: Some(false),
            vendor: Some("NVIDIA".into()),
        }];
        let mut cfg = dummy_cfg();
        let bad_patch = AgentSettingsPatch {
            execution_provider: None,
            gpu_index: Some(99),
            models_dir: None,
            idle_unload_sec: None,
            autostart: None,
            mirror_config: None,
            model_overrides: None,
            mark_calibrated: None,
        };
        assert!(apply_settings_patch(&mut cfg, bad_patch, "fp", &gpus).is_err());
        assert_eq!(cfg.settings.gpu_index, 0);
    }
}
