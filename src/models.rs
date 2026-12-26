use crate::config::ensure_models_dir_exists;
use crate::protocol::{
    AgentEvent, ModelAgentOnnxSpec, ModelEntry, ModelMirrorConfig, ModelPruneItem,
};
use crate::security::{is_allowed_download_url, is_valid_model_key, is_valid_rel_path, is_valid_repo_id};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, Mutex as AsyncMutex};
use tracing::{info, warn};

const META_FILENAME: &str = "meta.json";

/// Per-model async lock so concurrent tabs requesting the same uncached model
/// never collide on `.part` files or duplicate downloads.
fn model_download_lock(model_key: &str) -> Arc<AsyncMutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(model_key.to_string())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelMetaFile {
    model_key: String,
    repo_id: String,
    onnx_file: String,
    size_bytes: u64,
    downloaded_at: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn model_dir(models_dir: &str, model_key: &str) -> PathBuf {
    ensure_models_dir_exists(models_dir).join(model_key)
}

pub fn model_onnx_path(models_dir: &str, model_key: &str, onnx_file: &str) -> PathBuf {
    model_dir(models_dir, model_key).join(onnx_file.replace('/', std::path::MAIN_SEPARATOR_STR))
}

pub fn list_cached_models(models_dir: &str) -> Vec<ModelEntry> {
    let root = ensure_models_dir_exists(models_dir);
    let mut entries = Vec::new();
    let Ok(read_dir) = fs::read_dir(&root) else {
        return entries;
    };

    for item in read_dir.flatten() {
        let dir = item.path();
        if !dir.is_dir() {
            continue;
        }
        let meta_path = dir.join(META_FILENAME);
        if let Ok(raw) = fs::read_to_string(&meta_path) {
            if let Ok(meta) = serde_json::from_str::<ModelMetaFile>(&raw) {
                let onnx_path = model_onnx_path(models_dir, &meta.model_key, &meta.onnx_file);
                let ready = onnx_path.is_file();
                entries.push(ModelEntry {
                    model_key: meta.model_key,
                    repo_id: meta.repo_id,
                    onnx_file: meta.onnx_file,
                    size_bytes: meta.size_bytes,
                    downloaded_at: meta.downloaded_at,
                    ready,
                });
            }
        }
    }
    entries.sort_by(|a, b| a.model_key.cmp(&b.model_key));
    entries
}

pub async fn delete_cached_model(models_dir: &str, model_key: &str) -> Result<bool, String> {
    if !is_valid_model_key(model_key) {
        return Err("Некорректный ключ модели".to_string());
    }
    let lock = model_download_lock(model_key);
    let _dl_guard = lock.lock().await;
    let dir = model_dir(models_dir, model_key);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("Не удалось удалить модель: {e}"))?;
    Ok(true)
}

fn append_suffix_path(dest: &Path, suffix: &str) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn build_candidate_urls(
    repo_id: &str,
    rel_file: &str,
    mirror_cfg: Option<&ModelMirrorConfig>,
) -> (Vec<String>, Vec<String>) {
    let mut urls = Vec::new();
    let mut configured_bases = Vec::new();

    if let Some(cfg) = mirror_cfg {
        if let Some(primary) = cfg.primary_base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            configured_bases.push(primary.to_string());
            urls.push(format!(
                "{}/{}/resolve/main/{}",
                primary.trim_end_matches('/'),
                repo_id,
                rel_file
            ));
        }
        if let Some(fallback) = cfg.fallback_base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            configured_bases.push(fallback.to_string());
            urls.push(format!(
                "{}/{}/resolve/main/{}",
                fallback.trim_end_matches('/'),
                repo_id,
                rel_file
            ));
        }
        if cfg.allow_hf_dev_fallback {
            urls.push(format!(
                "https://huggingface.co/{}/resolve/main/{}",
                repo_id, rel_file
            ));
        }
    } else {
        urls.push(format!(
            "https://huggingface.co/{}/resolve/main/{}",
            repo_id, rel_file
        ));
    }

    (urls, configured_bases)
}

pub async fn ensure_model_downloaded<F>(
    models_dir: &str,
    model_key: &str,
    repo_id: &str,
    spec: &ModelAgentOnnxSpec,
    mirror_cfg: Option<&ModelMirrorConfig>,
    events_tx: &broadcast::Sender<AgentEvent>,
    is_cancelled: F,
) -> Result<PathBuf, String>
where
    F: Fn() -> bool,
{
    if !is_valid_model_key(model_key) {
        return Err("Некорректный modelKey".to_string());
    }
    if !is_valid_repo_id(repo_id) {
        return Err("Некорректный repoId".to_string());
    }
    if !is_valid_rel_path(&spec.onnx_file) {
        return Err("Некорректный путь onnxFile".to_string());
    }

    let mut files = vec![spec.onnx_file.clone()];
    if let Some(extra) = &spec.extra_files {
        for f in extra {
            if !is_valid_rel_path(f) {
                return Err(format!("Некорректный путь extraFile: {f}"));
            }
            files.push(f.clone());
        }
    }

    // Serialize downloads per modelKey across concurrent tabs/requests
    let lock = model_download_lock(model_key);
    let _dl_guard = lock.lock().await;

    if is_cancelled() {
        return Err("Загрузка модели отменена пользователем".to_string());
    }

    let target_onnx = model_onnx_path(models_dir, model_key, &spec.onnx_file);
    let all_present = files
        .iter()
        .all(|f| model_onnx_path(models_dir, model_key, f).is_file());
    if all_present {
        return Ok(target_onnx);
    }

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .user_agent(format!("PreseterAccelerator/{}", crate::protocol::APP_VERSION))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let mut total_size: u64 = 0;

    for rel_file in &files {
        let dest = model_onnx_path(models_dir, model_key, rel_file);
        if dest.is_file() {
            total_size += fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            continue;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Не удалось создать директорию модели: {e}"))?;
        }

        let (candidates, configured_bases) = build_candidate_urls(repo_id, rel_file, mirror_cfg);
        let mut last_err = "Нет доступных зеркал для скачивания модели".to_string();
        let mut downloaded = false;

        for url in candidates {
            if !is_allowed_download_url(&url, &configured_bases) {
                warn!("Blocked disallowed model download URL: {url}");
                continue;
            }
            info!("Downloading model {model_key} ({rel_file}) from {url}");
            match download_file_with_resume(&client, &url, &dest, model_key, events_tx, &is_cancelled).await {
                Ok(bytes_written) => {
                    total_size += bytes_written;
                    downloaded = true;
                    break;
                }
                Err(err) => {
                    if is_cancelled() {
                        return Err("Загрузка модели отменена пользователем".to_string());
                    }
                    warn!("Download attempt failed for {url}: {err}");
                    last_err = err;
                }
            }
        }

        if !downloaded {
            let _ = events_tx.send(AgentEvent::ModelDownload {
                model_key: model_key.to_string(),
                loaded_bytes: 0,
                total_bytes: 0,
                percent: 0,
                status: "error".to_string(),
                error: Some(last_err.clone()),
            });
            return Err(last_err);
        }
    }

    if let Some(expected_sha) = spec.sha256.as_deref() {
        let actual_sha = compute_sha256(&target_onnx)?;
        if !actual_sha.eq_ignore_ascii_case(expected_sha) {
            let _ = fs::remove_file(&target_onnx);
            return Err("Контрольная сумма SHA-256 модели не совпала".to_string());
        }
    }

    let meta = ModelMetaFile {
        model_key: model_key.to_string(),
        repo_id: repo_id.to_string(),
        onnx_file: spec.onnx_file.clone(),
        size_bytes: total_size,
        downloaded_at: now_ms(),
    };
    let meta_path = model_dir(models_dir, model_key).join(META_FILENAME);
    if let Ok(json) = serde_json::to_string_pretty(&meta) {
        let _ = fs::write(meta_path, json);
    }

    let _ = events_tx.send(AgentEvent::ModelDownload {
        model_key: model_key.to_string(),
        loaded_bytes: total_size,
        total_bytes: total_size,
        percent: 100,
        status: "cached".to_string(),
        error: None,
    });

    Ok(target_onnx)
}

async fn download_file_with_resume<F>(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    model_key: &str,
    events_tx: &broadcast::Sender<AgentEvent>,
    is_cancelled: &F,
) -> Result<u64, String>
where
    F: Fn() -> bool,
{
    let part_path = append_suffix_path(dest, ".part");
    let mut existing_len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);

    let mut req = client.get(url);
    if existing_len > 0 {
        req = req.header("Range", format!("bytes={existing_len}-"));
    }

    let mut resp = req
        .send()
        .await
        .map_err(|e| format!("Ошибка сети при скачивании: {e}"))?;

    // If a stale .part file exceeds remote length (416), drop .part and restart cleanly
    if resp.status().as_u16() == 416 && existing_len > 0 {
        let _ = fs::remove_file(&part_path);
        existing_len = 0;
        resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("Ошибка сети при повторном скачивании: {e}"))?;
    }

    let status = resp.status();
    if !status.is_success() && status.as_u16() != 206 {
        return Err(format!("Сервер вернул статус {}", status.as_u16()));
    }

    let resumed = status.as_u16() == 206 && existing_len > 0;
    let content_len = resp.content_length().unwrap_or(0);
    let total_bytes = if resumed {
        existing_len + content_len
    } else {
        content_len
    };

    let mut file = if resumed {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(&part_path)
            .await
            .map_err(|e| format!("Ошибка открытия .part: {e}"))?
    } else {
        tokio::fs::File::create(&part_path)
            .await
            .map_err(|e| format!("Ошибка создания .part: {e}"))?
    };

    let mut loaded_bytes = if resumed { existing_len } else { 0 };
    let mut last_percent: u8 = 255;
    let mut stream = resp.bytes_stream();

    while let Some(chunk_res) = stream.next().await {
        if is_cancelled() {
            let _ = file.flush().await;
            return Err("Загрузка модели отменена пользователем".to_string());
        }
        let chunk = chunk_res.map_err(|e| format!("Обрыв загрузки: {e}"))?;
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Ошибка записи на диск: {e}"))?;
        loaded_bytes += chunk.len() as u64;

        let percent = if total_bytes > 0 {
            ((loaded_bytes.saturating_mul(100)) / total_bytes).min(99) as u8
        } else {
            0
        };
        if percent != last_percent {
            last_percent = percent;
            let _ = events_tx.send(AgentEvent::ModelDownload {
                model_key: model_key.to_string(),
                loaded_bytes,
                total_bytes,
                percent,
                status: "downloading".to_string(),
                error: None,
            });
        }
    }

    file.flush()
        .await
        .map_err(|e| format!("Ошибка flush: {e}"))?;
    drop(file);

    if total_bytes > 0 && loaded_bytes < total_bytes {
        return Err(format!(
            "Загрузка модели прервана до завершения ({loaded_bytes} из {total_bytes} байт)"
        ));
    }

    fs::rename(&part_path, dest).map_err(|e| format!("Ошибка финализации файла модели: {e}"))?;
    Ok(loaded_bytes)
}

pub async fn import_model_bytes(
    models_dir: &str,
    model_key: &str,
    repo_id: &str,
    onnx_file: &str,
    bytes: &[u8],
    events_tx: &broadcast::Sender<AgentEvent>,
) -> Result<u64, String> {
    if !is_valid_model_key(model_key) {
        return Err("Некорректный modelKey".to_string());
    }
    if !is_valid_repo_id(repo_id) {
        return Err("Некорректный repoId".to_string());
    }
    if !is_valid_rel_path(onnx_file) {
        return Err("Некорректный путь onnxFile".to_string());
    }
    if bytes.len() < 1024 {
        return Err("Файл модели слишком мал или повреждён".to_string());
    }

    let lock = model_download_lock(model_key);
    let _dl_guard = lock.lock().await;

    let dest = model_onnx_path(models_dir, model_key, onnx_file);
    if dest.is_file() {
        let existing_size = fs::metadata(&dest).map(|m| m.len()).unwrap_or(bytes.len() as u64);
        return Ok(existing_size);
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Не удалось создать директорию модели: {e}"))?;
    }

    let part_path = append_suffix_path(&dest, ".import.part");
    tokio::fs::write(&part_path, bytes)
        .await
        .map_err(|e| format!("Не удалось записать импортированную модель: {e}"))?;
    fs::rename(&part_path, &dest)
        .map_err(|e| format!("Не удалось финализировать импортированную модель: {e}"))?;

    let size_bytes = bytes.len() as u64;
    let meta = ModelMetaFile {
        model_key: model_key.to_string(),
        repo_id: repo_id.to_string(),
        onnx_file: onnx_file.to_string(),
        size_bytes,
        downloaded_at: now_ms(),
    };
    let meta_path = model_dir(models_dir, model_key).join(META_FILENAME);
    if let Ok(json) = serde_json::to_string_pretty(&meta) {
        let _ = fs::write(meta_path, json);
    }

    info!("Imported model {model_key} locally from browser cache ({size_bytes} bytes)");
    let _ = events_tx.send(AgentEvent::ModelDownload {
        model_key: model_key.to_string(),
        loaded_bytes: size_bytes,
        total_bytes: size_bytes,
        percent: 100,
        status: "cached".to_string(),
        error: None,
    });

    Ok(size_bytes)
}

pub async fn read_cached_model_file(
    models_dir: &str,
    model_key: &str,
) -> Result<(Vec<u8>, String), String> {
    if !is_valid_model_key(model_key) {
        return Err("Некорректный modelKey".to_string());
    }
    let meta_path = model_dir(models_dir, model_key).join(META_FILENAME);
    let raw = fs::read_to_string(&meta_path)
        .map_err(|_| "Модель не найдена в кэше ускорителя".to_string())?;
    let meta: ModelMetaFile = serde_json::from_str(&raw)
        .map_err(|_| "Повреждённый meta.json модели".to_string())?;
    let onnx_path = model_onnx_path(models_dir, &meta.model_key, &meta.onnx_file);
    let bytes = tokio::fs::read(&onnx_path)
        .await
        .map_err(|_| "Файл модели отсутствует на диске".to_string())?;
    Ok((bytes, meta.onnx_file))
}

/// Removes ONLY obsolete/deprecated models whose key is no longer in the site's MODEL_CATALOG
/// or whose repoId/onnxFile was replaced by a newer model revision. Active models are never touched.
pub fn prune_obsolete_models(models_dir: &str, valid_models: &[ModelPruneItem]) -> Vec<String> {
    if valid_models.is_empty() {
        return Vec::new();
    }
    let valid_map: HashMap<&str, (&str, &str)> = valid_models
        .iter()
        .map(|m| (m.model_key.as_str(), (m.repo_id.as_str(), m.onnx_file.as_str())))
        .collect();

    let root = ensure_models_dir_exists(models_dir);
    let Ok(read_dir) = fs::read_dir(&root) else {
        return Vec::new();
    };

    let mut removed = Vec::new();
    for item in read_dir.flatten() {
        let dir = item.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(dir_name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_valid_model_key(dir_name) {
            continue;
        }

        let meta_path = dir.join(META_FILENAME);
        let is_obsolete = match valid_map.get(dir_name) {
            None => true,
            Some((expected_repo, expected_onnx)) => {
                if let Ok(raw) = fs::read_to_string(&meta_path) {
                    if let Ok(meta) = serde_json::from_str::<ModelMetaFile>(&raw) {
                        meta.repo_id != *expected_repo || meta.onnx_file != *expected_onnx
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        };

        if is_obsolete {
            if fs::remove_dir_all(&dir).is_ok() {
                info!("Pruned obsolete local model directory: {dir_name}");
                removed.push(dir_name.to_string());
            }
        }
    }
    removed.sort();
    removed
}

fn compute_sha256(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("Не удалось прочитать файл для SHA-256: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(hex::encode(hasher.finalize()))
}
