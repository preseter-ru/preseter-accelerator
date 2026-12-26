use crate::config::app_data_dir;
use crate::onnx_worker::{WorkerInferRequest, WorkerInferResponse};
use crate::protocol::AgentEvent;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{broadcast, Mutex};
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkerRequestWire<'a> {
    id: &'a str,
    task: &'a str,
    model_key: &'a str,
    model_path: &'a str,
    input_path: &'a str,
    output_path: &'a str,
    provider: &'a str,
    gpu_index: u32,
    agent_spec: &'a crate::protocol::ModelAgentOnnxSpec,
    tile_size: Option<u32>,
    tile_overlap: Option<u32>,
}

struct ActiveWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    loaded_model_key: Option<String>,
    last_used: Instant,
}

#[derive(Clone)]
pub struct WorkerSupervisor {
    inner: Arc<Mutex<Option<ActiveWorker>>>,
    active_jobs: Arc<AtomicUsize>,
    worker_pid: Arc<AtomicU32>,
    loaded_model_key: Arc<RwLock<Option<String>>>,
    active_job_id: Arc<RwLock<Option<String>>>,
    cancelled_jobs: Arc<RwLock<HashSet<String>>>,
    cancel_generation: Arc<AtomicU64>,
    events_tx: broadcast::Sender<AgentEvent>,
}

#[derive(Debug)]
pub struct WorkerJobError {
    pub message: String,
    pub bad_request: bool,
}

impl WorkerJobError {
    fn bad(message: impl Into<String>) -> Self {
        Self { message: message.into(), bad_request: true }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self { message: message.into(), bad_request: false }
    }
}

pub fn cleanup_stale_temp_jobs() {
    let dir = temp_jobs_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        info!("Cleaned up {removed} orphaned temp file(s) from tmp-jobs/");
    }
}

struct ActiveJobGuard {
    active_jobs: Arc<AtomicUsize>,
    active_job_id: Arc<RwLock<Option<String>>>,
    cancelled_jobs: Arc<RwLock<HashSet<String>>>,
    job_id: String,
}
impl Drop for ActiveJobGuard {
    fn drop(&mut self) {
        self.active_jobs.fetch_sub(1, Ordering::SeqCst);
        if let Ok(mut g) = self.active_job_id.write() {
            if g.as_deref() == Some(self.job_id.as_str()) {
                *g = None;
            }
        }
        if let Ok(mut set) = self.cancelled_jobs.write() {
            set.remove(&self.job_id);
        }
    }
}

struct TempFileCleanup(PathBuf, PathBuf);
impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_file(&self.1);
    }
}

/// Drop guard protecting the worker stdio pipe: if the Axum HTTP handler future is
/// cancelled/dropped mid-inference (browser tab closed, Web Worker terminated, fetch aborted),
/// immediately kill the child worker PID so the next request NEVER reads a stale response
/// from a desynchronized stdout pipe.
struct InFlightPipeGuard<'a> {
    completed: bool,
    worker_exited: bool,
    worker_slot: &'a mut Option<ActiveWorker>,
    worker_pid: &'a AtomicU32,
    loaded_model_key: &'a RwLock<Option<String>>,
    events_tx: &'a broadcast::Sender<AgentEvent>,
}
impl Drop for InFlightPipeGuard<'_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let pid = self.worker_pid.swap(0, Ordering::SeqCst);
        if let Ok(mut g) = self.loaded_model_key.write() {
            *g = None;
        }
        if pid != 0 {
            if self.worker_exited {
                warn!("ONNX worker PID {pid} exited unexpectedly (EOF) — resetting worker slot");
            } else {
                warn!("HTTP job future dropped mid-inference — killing ONNX worker PID {pid} to keep stdio pipe clean");
            }
            kill_pid_immediately(pid);
        }
        if let Some(mut w) = self.worker_slot.take() {
            let _ = w.child.start_kill();
        }
        let _ = self.events_tx.send(AgentEvent::WorkerState {
            worker_active: false,
            loaded_model_key: None,
        });
    }
}

impl WorkerSupervisor {
    pub fn new(events_tx: broadcast::Sender<AgentEvent>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
            active_jobs: Arc::new(AtomicUsize::new(0)),
            worker_pid: Arc::new(AtomicU32::new(0)),
            loaded_model_key: Arc::new(RwLock::new(None)),
            active_job_id: Arc::new(RwLock::new(None)),
            cancelled_jobs: Arc::new(RwLock::new(HashSet::new())),
            cancel_generation: Arc::new(AtomicU64::new(0)),
            events_tx,
        }
    }

    pub fn is_job_cancelled(&self, job_id: &str) -> bool {
        self.cancelled_jobs
            .read()
            .map(|set| set.contains(job_id))
            .unwrap_or(false)
    }

    pub fn clear_cancelled_job(&self, job_id: &str) {
        if let Ok(mut set) = self.cancelled_jobs.write() {
            set.remove(job_id);
        }
    }

    /// Scoped cancellation:
    /// - `"active"` kills whatever job is currently running (backward-compatible).
    /// - Any specific `job_id` marks it cancelled (aborts in-flight download too) and ONLY
    ///   kills the ONNX worker if that exact job is currently executing (so Tab A never kills Tab B).
    pub async fn cancel_job(&self, target_id: &str) -> bool {
        if target_id == "active" {
            self.force_kill().await;
            return true;
        }
        if let Ok(mut set) = self.cancelled_jobs.write() {
            if set.len() > 256 {
                set.clear();
            }
            set.insert(target_id.to_string());
        }
        let matches_active = self
            .active_job_id
            .read()
            .ok()
            .and_then(|g| g.clone())
            .as_deref()
            == Some(target_id);
        if matches_active {
            // Kill ONLY the currently executing worker without bumping global cancel_generation,
            // so other tabs' queued jobs waiting on the worker mutex are NOT falsely aborted.
            self.kill_worker_only().await;
            return true;
        }
        false
    }

    /// Lock-free status snapshot so `/v1/capabilities` and the Windows tray NEVER block
    /// during long-running GPU/CPU inference jobs.
    pub async fn status(&self) -> (bool, bool, Option<String>) {
        let worker_active = self.worker_pid.load(Ordering::SeqCst) != 0;
        let is_processing = self.active_jobs.load(Ordering::SeqCst) > 0;
        let loaded = self
            .loaded_model_key
            .read()
            .ok()
            .and_then(|g| g.clone());
        (worker_active, is_processing, loaded)
    }

    fn set_loaded_model(&self, key: Option<String>) {
        if let Ok(mut g) = self.loaded_model_key.write() {
            *g = key;
        }
    }

    pub async fn shutdown_if_idle(&self, idle_unload_sec: u64) {
        if self.active_jobs.load(Ordering::SeqCst) > 0 {
            return;
        }
        let mut guard = self.inner.lock().await;
        let should_stop = guard
            .as_ref()
            .map(|w| w.last_used.elapsed() >= Duration::from_secs(idle_unload_sec))
            .unwrap_or(false);

        if should_stop {
            if let Some(mut worker) = guard.take() {
                self.worker_pid.store(0, Ordering::SeqCst);
                self.set_loaded_model(None);
                info!("Idle timeout reached ({idle_unload_sec}s) — terminating ONNX worker to reclaim 100% RAM/VRAM");
                let _ = worker.stdin.write_all(b"{\"cmd\":\"shutdown\"}\n").await;
                let _ = worker.stdin.flush().await;
                let _ = tokio::time::timeout(Duration::from_secs(2), worker.child.wait()).await;
                let _ = worker.child.kill().await;
                let _ = self.events_tx.send(AgentEvent::WorkerState {
                    worker_active: false,
                    loaded_model_key: None,
                });
                trim_host_working_set();
            }
        }
    }

    async fn kill_worker_only(&self) {
        // Lock-free instant kill by PID so in-flight inference aborts immediately without waiting on self.inner mutex
        let pid = self.worker_pid.swap(0, Ordering::SeqCst);
        self.set_loaded_model(None);
        if pid != 0 {
            warn!("Killing active ONNX worker PID {pid} immediately");
            kill_pid_immediately(pid);
        }
        let mut guard = self.inner.lock().await;
        if let Some(mut worker) = guard.take() {
            let _ = worker.child.kill().await;
            let _ = self.events_tx.send(AgentEvent::WorkerState {
                worker_active: false,
                loaded_model_key: None,
            });
        }
        trim_host_working_set();
    }

    pub async fn force_kill(&self) {
        self.cancel_generation.fetch_add(1, Ordering::SeqCst);
        self.kill_worker_only().await;
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_inference(
        &self,
        job_id: &str,
        task: &str,
        model_key: &str,
        model_path: &str,
        input_bytes: &[u8],
        provider: &str,
        gpu_index: u32,
        agent_spec: &crate::protocol::ModelAgentOnnxSpec,
        tile_size: Option<u32>,
        tile_overlap: Option<u32>,
    ) -> Result<(WorkerInferResponse, Vec<u8>), WorkerJobError> {
        if self.is_job_cancelled(job_id) {
            self.clear_cancelled_job(job_id);
            return Err(WorkerJobError::internal("Задача отменена пользователем"));
        }

        self.active_jobs.fetch_add(1, Ordering::SeqCst);
        let _job_guard = ActiveJobGuard {
            active_jobs: self.active_jobs.clone(),
            active_job_id: self.active_job_id.clone(),
            cancelled_jobs: self.cancelled_jobs.clone(),
            job_id: job_id.to_string(),
        };
        let start_gen = self.cancel_generation.load(Ordering::SeqCst);

        let tmp_dir = temp_jobs_dir();
        let _ = fs::create_dir_all(&tmp_dir);
        let token = Uuid::new_v4().simple().to_string();
        let in_path = tmp_dir.join(format!("{token}_in.bin"));
        let out_path = tmp_dir.join(format!("{token}_out.png"));

        fs::write(&in_path, input_bytes)
            .map_err(|e| WorkerJobError::internal(format!("Не удалось записать временный входной файл: {e}")))?;
        let _tmp_cleanup = TempFileCleanup(in_path.clone(), out_path.clone());

        let mut result = self
            .send_to_worker(
                job_id,
                task,
                model_key,
                model_path,
                &in_path,
                &out_path,
                provider,
                gpu_index,
                agent_spec,
                tile_size,
                tile_overlap,
            )
            .await;

        // Self-healing fallback: if DirectML crashes/fails (and was NOT cancelled by user or non-retryable input error),
        // retry once in a fresh worker with directml-safe, and in `auto` mode finally fall back to CPU.
        let is_cancelled_now = || {
            self.cancel_generation.load(Ordering::SeqCst) != start_gen
                || self.is_job_cancelled(job_id)
        };
        if is_cancelled_now() {
            result = Err(WorkerJobError::internal("Задача отменена пользователем"));
        } else if let Err(ref first_err) = result {
            if !first_err.bad_request {
                warn!(
                    "job={job_id} model={model_key} req_provider={provider} failed: {}",
                    first_err.message
                );
                if provider == "directml" || provider == "auto" {
                    warn!("Killing worker & retrying {model_key} in fresh worker with directml-safe");
                    self.kill_worker_only().await;
                    if is_cancelled_now() {
                        result = Err(WorkerJobError::internal("Задача отменена пользователем"));
                    } else {
                        match self
                            .send_to_worker(
                                job_id,
                                task,
                                model_key,
                                model_path,
                                &in_path,
                                &out_path,
                                "directml-safe",
                                gpu_index,
                                agent_spec,
                                tile_size,
                                tile_overlap,
                            )
                            .await
                        {
                            Ok(mut safe_resp) => {
                                safe_resp.learned_mode = Some("directml-safe".to_string());
                                result = Ok(safe_resp);
                            }
                            Err(safe_err) => {
                                warn!(
                                    "job={job_id} model={model_key} fresh directml-safe retry failed: {}",
                                    safe_err.message
                                );
                                if provider == "auto" && !safe_err.bad_request && !is_cancelled_now() {
                                    warn!("Retrying {model_key} automatically on CPU after directml-safe failure");
                                    self.kill_worker_only().await;
                                    match self
                                        .send_to_worker(
                                            job_id,
                                            task,
                                            model_key,
                                            model_path,
                                            &in_path,
                                            &out_path,
                                            "cpu",
                                            gpu_index,
                                            agent_spec,
                                            tile_size,
                                            tile_overlap,
                                        )
                                        .await
                                    {
                                        Ok(mut cpu_resp) => {
                                            cpu_resp.learned_mode = Some("cpu".to_string());
                                            result = Ok(cpu_resp);
                                        }
                                        Err(cpu_err) => {
                                            result = Err(WorkerJobError::internal(format!(
                                                "{} | fresh directml-safe: {} | cpu: {}",
                                                first_err.message, safe_err.message, cpu_err.message
                                            )));
                                        }
                                    }
                                } else {
                                    result = Err(WorkerJobError {
                                        message: format!(
                                            "{} | fresh directml-safe: {}",
                                            first_err.message, safe_err.message
                                        ),
                                        bad_request: safe_err.bad_request,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Ok(ref ok_resp) = result {
            let load_ms = ok_resp.load_ms.unwrap_or(0);
            let infer_ms = ok_resp.duration_ms.saturating_sub(load_ms);
            info!(
                "job={job_id} model={model_key} task={task} req_provider={provider} -> used={:?} learned={:?} total={}ms (load={}ms infer={}ms) ({:?}x{:?})",
                ok_resp.provider_used,
                ok_resp.learned_mode,
                ok_resp.duration_ms,
                load_ms,
                infer_ms,
                ok_resp.width,
                ok_resp.height
            );
        }

        let out_bytes = if result.is_ok() {
            fs::read(&out_path)
                .map_err(|e| WorkerJobError::internal(format!("Не удалось прочитать результат воркера: {e}")))
        } else {
            Ok(Vec::new())
        };

        let _ = fs::remove_file(&in_path);
        let _ = fs::remove_file(&out_path);

        let resp = result?;
        let bytes = out_bytes?;
        Ok((resp, bytes))
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_to_worker(
        &self,
        job_id: &str,
        task: &str,
        model_key: &str,
        model_path: &str,
        in_path: &PathBuf,
        out_path: &PathBuf,
        provider: &str,
        gpu_index: u32,
        agent_spec: &crate::protocol::ModelAgentOnnxSpec,
        tile_size: Option<u32>,
        tile_overlap: Option<u32>,
    ) -> Result<WorkerInferResponse, WorkerJobError> {
        let mut guard = self.inner.lock().await;

        if self.is_job_cancelled(job_id) {
            return Err(WorkerJobError::internal("Задача отменена пользователем"));
        }

        if let Ok(mut active) = self.active_job_id.write() {
            *active = Some(job_id.to_string());
        }

        if guard.is_none() {
            let spawned = spawn_worker_process().map_err(WorkerJobError::internal)?;
            if let Some(pid) = spawned.child.id() {
                self.worker_pid.store(pid, Ordering::SeqCst);
            }
            self.set_loaded_model(Some(model_key.to_string()));
            *guard = Some(spawned);
            let _ = self.events_tx.send(AgentEvent::WorkerState {
                worker_active: true,
                loaded_model_key: Some(model_key.to_string()),
            });
        }

        let wire = WorkerRequestWire {
            id: job_id,
            task,
            model_key,
            model_path,
            input_path: &in_path.to_string_lossy(),
            output_path: &out_path.to_string_lossy(),
            provider,
            gpu_index,
            agent_spec,
            tile_size,
            tile_overlap,
        };

        let mut payload = serde_json::to_string(&wire)
            .map_err(|e| WorkerJobError::internal(format!("Serialize error: {e}")))?;
        payload.push('\n');

        let mut pipe_guard = InFlightPipeGuard {
            completed: false,
            worker_exited: false,
            worker_slot: &mut *guard,
            worker_pid: &self.worker_pid,
            loaded_model_key: &self.loaded_model_key,
            events_tx: &self.events_tx,
        };

        let worker = pipe_guard
            .worker_slot
            .as_mut()
            .ok_or_else(|| WorkerJobError::internal("Воркер не запущен"))?;

        if let Err(err) = worker.stdin.write_all(payload.as_bytes()).await {
            return Err(WorkerJobError::internal(format!(
                "Ошибка отправки задачи в воркер: {err}"
            )));
        }
        let _ = worker.stdin.flush().await;

        let mut line = String::new();
        match worker.stdout.read_line(&mut line).await {
            Ok(0) => {
                pipe_guard.worker_exited = true;
                Err(WorkerJobError::internal(
                    "Воркер неожиданно завершился (возможно, нехватка VRAM/ОЗУ)",
                ))
            }
            Ok(_) => {
                let resp: WorkerInferResponse = serde_json::from_str(line.trim())
                    .map_err(|e| WorkerJobError::internal(format!("Некорректный ответ воркера: {e}")))?;
                if resp.id != job_id {
                    return Err(WorkerJobError::internal(format!(
                        "Рассинхронизация ответа воркера (ожидали {job_id}, получили {})",
                        resp.id
                    )));
                }
                worker.last_used = Instant::now();
                worker.loaded_model_key = Some(model_key.to_string());
                self.set_loaded_model(Some(model_key.to_string()));
                pipe_guard.completed = true;
                if !resp.ok {
                    let msg = resp
                        .error
                        .unwrap_or_else(|| "Неизвестная ошибка ONNX-воркера".to_string());
                    return Err(if resp.non_retryable {
                        WorkerJobError::bad(msg)
                    } else {
                        WorkerJobError::internal(msg)
                    });
                }
                Ok(resp)
            }
            Err(err) => Err(WorkerJobError::internal(format!(
                "Ошибка чтения ответа воркера: {err}"
            ))),
        }
    }
}

pub fn trim_host_working_set() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Memory::{
            SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}

fn kill_pid_immediately(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
    }
}

fn spawn_worker_process() -> Result<ActiveWorker, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("--worker")
        .arg("--runtime")
        .arg("onnx")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Не удалось запустить дочерний ONNX-воркер: {e}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Worker stdin unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Worker stdout unavailable".to_string())?;

    info!("Spawned isolated ONNX worker process");
    Ok(ActiveWorker {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        loaded_model_key: None,
        last_used: Instant::now(),
    })
}

fn temp_jobs_dir() -> PathBuf {
    app_data_dir().join("tmp-jobs")
}

// Keep unused import clean if protocol evolves
#[allow(dead_code)]
fn _assert_wire_compatible(_: WorkerInferRequest) {}
