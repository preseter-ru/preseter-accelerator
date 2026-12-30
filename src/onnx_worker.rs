use crate::protocol::ModelAgentOnnxSpec;
use half::f16;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{ExtendedColorType, GrayImage, ImageEncoder};
use ort::environment::Environment;
use ort::ep;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::{Tensor, TensorElementType, TensorRef, ValueType};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, BufWriter, Write};
use std::time::Instant;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerInferRequest {
    pub id: String,
    pub task: String,
    pub model_key: String,
    pub model_path: String,
    pub input_path: String,
    pub output_path: String,
    pub provider: String,
    pub gpu_index: u32,
    pub agent_spec: ModelAgentOnnxSpec,
    pub tile_size: Option<u32>,
    pub tile_overlap: Option<u32>,
}

pub const MAX_REMOVE_BG_DIM: u32 = 16_384;
pub const MAX_REMOVE_BG_PIXELS: u64 = 100_000_000;
pub const MAX_UPSCALE_OUT_DIM: u32 = 12_288;
pub const MAX_UPSCALE_OUT_PIXELS: u64 = 40_000_000;

pub fn validate_agent_spec(task: &str, spec: &ModelAgentOnnxSpec) -> Result<(), String> {
    if !matches!(task, "remove-bg" | "upscale") {
        return Err(format!("Неподдерживаемая задача: {task}"));
    }
    for &m in &spec.mean {
        if !m.is_finite() {
            return Err("Некорректный параметр mean в agentSpec".to_string());
        }
    }
    for &s in &spec.std {
        if !s.is_finite() || s.abs() < 1e-6 {
            return Err("Некорректный параметр std в agentSpec (деление на ноль)".to_string());
        }
    }
    if let Some(sz) = spec.input_size {
        if !(64..=4096).contains(&sz) {
            return Err(format!(
                "Некорректный inputSize={sz} (допустимо 64..=4096)"
            ));
        }
    }
    if let Some(scale) = spec.scale_factor {
        if !(1..=8).contains(&scale) {
            return Err(format!(
                "Некорректный scaleFactor={scale} (допустимо 1..=8)"
            ));
        }
    }
    if let Some(tile) = spec.default_tile_size {
        if !(32..=2048).contains(&tile) {
            return Err(format!("Некорректный defaultTileSize={tile}"));
        }
    }
    Ok(())
}

#[derive(Debug)]
enum InferError {
    NonRetryable(String),
    Degenerate(String),
    Runtime(String),
}

impl InferError {
    fn into_message(self) -> String {
        match self {
            InferError::NonRetryable(s) | InferError::Degenerate(s) | InferError::Runtime(s) => s,
        }
    }
    fn is_non_retryable(&self) -> bool {
        matches!(self, InferError::NonRetryable(_))
    }
    fn is_degenerate(&self) -> bool {
        matches!(self, InferError::Degenerate(_))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerInferResponse {
    pub id: String,
    pub ok: bool,
    pub output_kind: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_ms: Option<u64>,
    pub provider_used: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learned_mode: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub non_retryable: bool,
    pub error: Option<String>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

struct LoadedSession {
    model_key: String,
    gpu_index: u32,
    safe_dml: bool,
    provider_used: String,
    session: Session,
}

pub fn run_worker_loop() {
    let env = match ort::init().with_name("preseter-accelerator").build() {
        Ok(e) => e,
        Err(_) => return,
    };
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut current: Option<LoadedSession> = None;
    let mut dml_blocklist: HashSet<(u32, String)> = HashSet::new();
    let mut dml_safe_models: HashSet<(u32, String)> = HashSet::new();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "{\"cmd\":\"shutdown\"}" {
            break;
        }

        let req: WorkerInferRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let resp = WorkerInferResponse {
                    id: String::new(),
                    ok: false,
                    output_kind: None,
                    width: None,
                    height: None,
                    duration_ms: 0,
                    load_ms: None,
                    provider_used: None,
                    learned_mode: None,
                    non_retryable: true,
                    error: Some(format!("Invalid worker request: {e}")),
                };
                let _ = writeln!(stdout, "{}", serde_json::to_string(&resp).unwrap_or_default());
                let _ = stdout.flush();
                continue;
            }
        };

        let start = Instant::now();
        let resp = match execute_request(
            &env,
            &req,
            &mut current,
            &mut dml_blocklist,
            &mut dml_safe_models,
        ) {
            Ok((output_kind, width, height, provider_used, learned_mode, load_ms)) => WorkerInferResponse {
                id: req.id,
                ok: true,
                output_kind: Some(output_kind),
                width: Some(width),
                height: Some(height),
                duration_ms: start.elapsed().as_millis() as u64,
                load_ms: Some(load_ms),
                provider_used: Some(provider_used),
                learned_mode,
                non_retryable: false,
                error: None,
            },
            Err(err) => WorkerInferResponse {
                id: req.id,
                ok: false,
                output_kind: None,
                width: None,
                height: None,
                duration_ms: start.elapsed().as_millis() as u64,
                load_ms: None,
                provider_used: None,
                learned_mode: None,
                non_retryable: err.is_non_retryable(),
                error: Some(err.into_message()),
            },
        };

        let _ = writeln!(stdout, "{}", serde_json::to_string(&resp).unwrap_or_default());
        let _ = stdout.flush();
    }
}

fn create_ort_session(
    env: &Environment,
    model_path: &str,
    requested_provider: &str,
    gpu_index: u32,
    safe_dml: bool,
) -> Result<(Session, String), String> {
    let use_dml = requested_provider == "auto" || requested_provider == "directml";

    if use_dml {
        let dml_attempt = (|| -> ort::Result<Session> {
            let mut builder = Session::builder(env)?;
            // Official ONNX Runtime DirectML requirement: disable memory pattern & parallel execution
            builder = builder
                .with_memory_pattern(false)?
                .with_parallel_execution(false)?;
            if safe_dml {
                // Safe DirectML mode for heavy/complex segmentation and transformer graphs on integrated GPUs:
                // disables DirectML's monolithic DmlGraphFusion so GPU dispatches stay under Windows' 2s TDR timeout
                // while keeping the shared DML memory arena enabled (prevents WDDM E_FAIL 0x80004005 under memory pressure).
                builder = builder
                    .with_optimization_level(GraphOptimizationLevel::Level1)?
                    .with_config_entry("ep.dml.disable_graph_fusion", "1")?
                    .with_config_entry("ep.dml.enable_cpu_sync_spinning", "1")?;
            } else {
                // Fast DirectML mode: spin-wait CPU sync avoids OS sleep jitter across tiles/batches.
                // Note: intentionally do NOT enable ep.dml.enable_graph_capture without GPU-pinned IoBinding
                // (DirectML 1.15+ replays captured command lists against stale tensor addresses on run #2).
                builder = builder
                    .with_config_entry("ep.dml.enable_cpu_sync_spinning", "1")?;
            }
            builder = builder.with_execution_providers([
                ep::DirectML::default()
                    .with_device_id(gpu_index as i32)
                    .build(),
                ep::CPU::default().build(),
            ])?;
            builder.commit_from_file(model_path)
        })();

        if let Ok(session) = dml_attempt {
            return Ok((session, "directml".to_string()));
        }
    }

    let optimal_threads = std::thread::available_parallelism()
        .map(|n| (n.get() * 2 / 3).clamp(2, 8))
        .unwrap_or(4);
    let cpu_session = (|| -> ort::Result<Session> {
        let mut builder = Session::builder(env)?;
        builder = builder
            .with_intra_threads(optimal_threads)?
            .with_inter_threads(1)?
            .with_flush_to_zero()?
            .with_approximate_gelu()?
            .with_cast_chain_elimination()?
            .with_execution_providers([ep::CPU::default().build()])?;
        builder.commit_from_file(model_path)
    })()
    .map_err(|e| format!("Не удалось загрузить ONNX-сессию: {e}"))?;

    Ok((cpu_session, "cpu".to_string()))
}

fn encode_fast_png(
    path: &str,
    buf: &[u8],
    width: u32,
    height: u32,
    color: ExtendedColorType,
) -> Result<(), String> {
    let out_file = fs::File::create(path)
        .map_err(|e| format!("Ошибка создания выходного файла: {e}"))?;
    let writer = BufWriter::new(out_file);
    let encoder = PngEncoder::new_with_quality(writer, CompressionType::Fast, PngFilterType::NoFilter);
    encoder
        .write_image(buf, width, height, color)
        .map_err(|e| format!("Ошибка кодирования PNG: {e}"))
}

/// Zero-compression 24-bit bottom-up BMP writer for 4K loopback upscale outputs.
/// ~20-40x faster than PNG deflate on 4K images and decoded natively by Chrome createImageBitmap.
fn encode_fast_bmp_rgb(
    path: &str,
    rgb: &[u8],
    width: u32,
    height: u32,
) -> Result<(), String> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w
        .checked_mul(3)
        .ok_or_else(|| "Переполнение размера BMP".to_string())?;
    let row_stride = (row_bytes + 3) & !3;
    let pad_bytes = row_stride - row_bytes;
    let pixel_data_usize = row_stride
        .checked_mul(h)
        .ok_or_else(|| "Переполнение размера BMP".to_string())?;
    let pixel_data_size = u32::try_from(pixel_data_usize)
        .map_err(|_| "Выходной BMP превышает лимит формата (4 ГБ)".to_string())?;
    let file_size = 54u32
        .checked_add(pixel_data_size)
        .ok_or_else(|| "Выходной BMP превышает лимит формата (4 ГБ)".to_string())?;

    let out_file = fs::File::create(path)
        .map_err(|e| format!("Ошибка создания выходного BMP-файла: {e}"))?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, out_file);

    // 14-byte BITMAPFILEHEADER + 40-byte BITMAPINFOHEADER
    let mut header = [0u8; 54];
    header[0] = b'B';
    header[1] = b'M';
    header[2..6].copy_from_slice(&file_size.to_le_bytes());
    header[10..14].copy_from_slice(&54u32.to_le_bytes());
    header[14..18].copy_from_slice(&40u32.to_le_bytes());
    header[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    header[22..26].copy_from_slice(&(height as i32).to_le_bytes());
    header[26..28].copy_from_slice(&1u16.to_le_bytes());
    header[28..30].copy_from_slice(&24u16.to_le_bytes());
    header[34..38].copy_from_slice(&pixel_data_size.to_le_bytes());

    writer
        .write_all(&header)
        .map_err(|e| format!("Ошибка записи заголовка BMP: {e}"))?;

    let mut row_buf = vec![0u8; row_stride];
    for y in (0..h).rev() {
        let src_row = &rgb[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..w {
            let i = x * 3;
            row_buf[i] = src_row[i + 2];
            row_buf[i + 1] = src_row[i + 1];
            row_buf[i + 2] = src_row[i];
        }
        if pad_bytes > 0 {
            row_buf[row_bytes..row_stride].fill(0);
        }
        writer
            .write_all(&row_buf)
            .map_err(|e| format!("Ошибка записи строки BMP: {e}"))?;
    }
    writer
        .flush()
        .map_err(|e| format!("Ошибка сохранения BMP: {e}"))?;
    Ok(())
}

fn execute_request(
    env: &Environment,
    req: &WorkerInferRequest,
    current: &mut Option<LoadedSession>,
    dml_blocklist: &mut HashSet<(u32, String)>,
    dml_safe_models: &mut HashSet<(u32, String)>,
) -> Result<(String, u32, u32, String, Option<String>, u64), InferError> {
    validate_agent_spec(&req.task, &req.agent_spec).map_err(InferError::NonRetryable)?;

    let input_bytes = fs::read(&req.input_path)
        .map_err(|e| InferError::NonRetryable(format!("Не удалось прочитать входное изображение: {e}")))?;
    let dyn_img = image::load_from_memory(&input_bytes)
        .map_err(|e| InferError::NonRetryable(format!("Не удалось декодировать изображение: {e}")))?;

    let key = (req.gpu_index, req.model_key.clone());
    let requested_safe_dml = req.provider == "directml-safe";
    let base_provider = if requested_safe_dml {
        "directml"
    } else {
        req.provider.as_str()
    };
    let effective_provider = if base_provider == "auto" && dml_blocklist.contains(&key) {
        "cpu"
    } else {
        base_provider
    };
    let use_safe_dml = requested_safe_dml || dml_safe_models.contains(&key);

    let attempt = run_with_provider(env, req, current, &dyn_img, effective_provider, use_safe_dml);
    match attempt {
        Ok((kind, w, h, prov, load_ms, _out_range)) => {
            let learned = if prov == "directml" && use_safe_dml && !requested_safe_dml {
                Some("directml-safe".to_string())
            } else {
                None
            };
            Ok((kind, w, h, prov, learned, load_ms))
        }
        Err(err) if err.is_non_retryable() => Err(err),
        Err(err) if effective_provider != "cpu" => {
            let mut only_degenerate = err.is_degenerate();
            let mut combined_err = err.into_message();
            // Step 1: If standard DirectML (Level3 fusion) hit TDR / driver fault / FP16 defect,
            // retry once on DirectML with Level1 + ep.dml.disable_graph_fusion=1.
            if !use_safe_dml {
                *current = None;
                match run_with_provider(env, req, current, &dyn_img, "directml", true) {
                    Ok((kind, w, h, prov, load_ms, _out_range)) => {
                        dml_safe_models.insert(key);
                        return Ok((kind, w, h, prov, Some("directml-safe".to_string()), load_ms));
                    }
                    Err(safe_err) if safe_err.is_non_retryable() => return Err(safe_err),
                    Err(safe_err) => {
                        only_degenerate = only_degenerate && safe_err.is_degenerate();
                        combined_err = format!("{combined_err} | directml-safe: {}", safe_err.into_message());
                    }
                }
            }
            // Step 2: In auto mode, seamlessly fall back to CPU.
            // If DirectML only failed due to a flat/degenerate output AND CPU also produces a flat output,
            // the input image genuinely has no foreground/contrast — do NOT poison dml_blocklist/modelOverrides!
            if base_provider == "auto" {
                *current = None;
                return run_with_provider(env, req, current, &dyn_img, "cpu", false)
                    .map(|(kind, w, h, prov, load_ms, cpu_out_range)| {
                        let cpu_also_flat = only_degenerate && cpu_out_range < 2;
                        if cpu_also_flat {
                            (kind, w, h, prov, None, load_ms)
                        } else {
                            dml_blocklist.insert(key);
                            (kind, w, h, prov, Some("cpu".to_string()), load_ms)
                        }
                    })
                    .map_err(|cpu_err| {
                        InferError::Runtime(format!(
                            "{combined_err} (CPU fallback also failed: {})",
                            cpu_err.into_message()
                        ))
                    });
            }
            Err(InferError::Runtime(combined_err))
        }
        Err(err) => Err(err),
    }
}

fn run_with_provider(
    env: &Environment,
    req: &WorkerInferRequest,
    current: &mut Option<LoadedSession>,
    dyn_img: &image::DynamicImage,
    provider_override: &str,
    safe_dml: bool,
) -> Result<(String, u32, u32, String, u64, u8), InferError> {
    // Validate task & input image dimensions BEFORE loading/reloading ONNX session
    let img_w = dyn_img.width();
    let img_h = dyn_img.height();
    if img_w == 0 || img_h == 0 {
        return Err(InferError::NonRetryable("Изображение имеет нулевой размер".to_string()));
    }
    match req.task.as_str() {
        "remove-bg" => {
            if img_w > MAX_REMOVE_BG_DIM
                || img_h > MAX_REMOVE_BG_DIM
                || (img_w as u64) * (img_h as u64) > MAX_REMOVE_BG_PIXELS
            {
                return Err(InferError::NonRetryable(format!(
                    "Изображение {img_w}×{img_h} превышает допустимый лимит для выреза фона"
                )));
            }
        }
        "upscale" => {
            let scale = req.agent_spec.scale_factor.unwrap_or(4);
            let out_w = img_w.checked_mul(scale).ok_or_else(|| {
                InferError::NonRetryable("Переполнение ширины при увеличении".to_string())
            })?;
            let out_h = img_h.checked_mul(scale).ok_or_else(|| {
                InferError::NonRetryable("Переполнение высоты при увеличении".to_string())
            })?;
            if out_w > MAX_UPSCALE_OUT_DIM
                || out_h > MAX_UPSCALE_OUT_DIM
                || (out_w as u64) * (out_h as u64) > MAX_UPSCALE_OUT_PIXELS
            {
                return Err(InferError::NonRetryable(format!(
                    "Результат увеличения {out_w}×{out_h} превышает лимит ускорителя ({MAX_UPSCALE_OUT_DIM}px / 40 Мп). Уменьшите исходник перед апскейлом."
                )));
            }
        }
        other => {
            return Err(InferError::NonRetryable(format!(
                "Неподдерживаемая задача воркера: {other}"
            )));
        }
    }

    let effective_provider = provider_override;
    let wants_dml = effective_provider == "auto" || effective_provider == "directml";

    let needs_reload = match current.as_ref() {
        Some(s) => {
            s.model_key != req.model_key
                || s.gpu_index != req.gpu_index
                || if wants_dml {
                    // Reuse an already-warmed DirectML session across both "auto" and "directml"
                    // as long as safe_dml matches; reuse CPU fallback only when "auto" is requested.
                    if s.provider_used == "directml" {
                        s.safe_dml != safe_dml
                    } else {
                        !(effective_provider == "auto" && s.provider_used == "cpu")
                    }
                } else {
                    s.provider_used != "cpu"
                }
        }
        None => true,
    };

    let mut load_ms = 0u64;
    if needs_reload {
        *current = None;
        let load_start = Instant::now();
        let (session, provider_used) = create_ort_session(
            env,
            &req.model_path,
            effective_provider,
            req.gpu_index,
            safe_dml,
        )
        .map_err(InferError::Runtime)?;
        load_ms = load_start.elapsed().as_millis() as u64;
        *current = Some(LoadedSession {
            model_key: req.model_key.clone(),
            gpu_index: req.gpu_index,
            safe_dml,
            provider_used,
            session,
        });
    }

    let loaded = current
        .as_mut()
        .ok_or_else(|| InferError::Runtime("Failed to acquire ONNX session".to_string()))?;
    let provider_used = loaded.provider_used.clone();
    let check_dml_sanity = provider_used == "directml";

    match req.task.as_str() {
        "remove-bg" => {
            let (mask_img, w, h, out_range) =
                run_remove_bg(&mut loaded.session, dyn_img, &req.agent_spec, check_dml_sanity)?;
            encode_fast_png(&req.output_path, mask_img.as_raw(), w, h, ExtendedColorType::L8)
                .map_err(InferError::Runtime)?;
            Ok(("alpha-mask-png".to_string(), w, h, provider_used, load_ms, out_range))
        }
        "upscale" => {
            let tile_size = req
                .tile_size
                .or(req.agent_spec.default_tile_size)
                .unwrap_or(256);
            let tile_overlap = req
                .tile_overlap
                .or(req.agent_spec.tile_overlap)
                .unwrap_or(16);
            let (out_buf, w, h, out_range) = run_upscale(
                &mut loaded.session,
                dyn_img,
                &req.agent_spec,
                tile_size,
                tile_overlap,
                check_dml_sanity,
            )?;
            encode_fast_bmp_rgb(&req.output_path, &out_buf, w, h).map_err(InferError::Runtime)?;
            Ok(("rgb-bmp".to_string(), w, h, provider_used, load_ms, out_range))
        }
        other => Err(InferError::NonRetryable(format!(
            "Неподдерживаемая задача воркера: {other}"
        ))),
    }
}

fn is_input_fp16(session: &Session, name: &str, fallback_fp16: bool) -> bool {
    if let Some(info) = session.inputs().iter().find(|i| i.name() == name) {
        if let ValueType::Tensor { ty, .. } = info.dtype() {
            return *ty == TensorElementType::Float16;
        }
    }
    fallback_fp16
}

fn run_remove_bg(
    session: &mut Session,
    img: &image::DynamicImage,
    spec: &ModelAgentOnnxSpec,
    check_dml_sanity: bool,
) -> Result<(GrayImage, u32, u32, u8), InferError> {
    let orig_w = img.width();
    let orig_h = img.height();
    let target = spec.input_size.unwrap_or(1024);

    let resized = if orig_w == target && orig_h == target {
        img.to_rgb8()
    } else {
        img.resize_exact(target, target, FilterType::Triangle).to_rgb8()
    };
    let rgb_raw = resized.as_raw();

    // Sample input contrast so genuinely solid-color images never trigger false FP16 driver fallbacks
    let mut in_min = 255u8;
    let mut in_max = 0u8;
    if check_dml_sanity {
        for &b in rgb_raw.iter().step_by(97) {
            if b < in_min { in_min = b; }
            if b > in_max { in_max = b; }
        }
    }

    let input_name = spec
        .input_name
        .clone()
        .or_else(|| session.inputs().first().map(|i| i.name().to_string()))
        .ok_or_else(|| InferError::Runtime("Модель ONNX не имеет входов".to_string()))?;

    let use_fp16 = is_input_fp16(session, &input_name, spec.tensor_dtype == "fp16");
    let hw = (target * target) as usize;

    let mut lut_r = [0.0f32; 256];
    let mut lut_g = [0.0f32; 256];
    let mut lut_b = [0.0f32; 256];
    for v in 0..256 {
        let f = v as f32 / 255.0;
        lut_r[v] = (f - spec.mean[0]) / spec.std[0];
        lut_g[v] = (f - spec.mean[1]) / spec.std[1];
        lut_b[v] = (f - spec.mean[2]) / spec.std[2];
    }

    let outputs = if use_fp16 {
        let mut lut_r16 = [f16::ZERO; 256];
        let mut lut_g16 = [f16::ZERO; 256];
        let mut lut_b16 = [f16::ZERO; 256];
        for v in 0..256 {
            lut_r16[v] = f16::from_f32(lut_r[v]);
            lut_g16[v] = f16::from_f32(lut_g[v]);
            lut_b16[v] = f16::from_f32(lut_b[v]);
        }
        let mut data_f16 = vec![f16::ZERO; 3 * hw];
        let (r_plane, rest) = data_f16.split_at_mut(hw);
        let (g_plane, b_plane) = rest.split_at_mut(hw);
        for i in 0..hw {
            let p = i * 3;
            r_plane[i] = lut_r16[rgb_raw[p] as usize];
            g_plane[i] = lut_g16[rgb_raw[p + 1] as usize];
            b_plane[i] = lut_b16[rgb_raw[p + 2] as usize];
        }
        let tensor = Tensor::from_array(([1usize, 3, target as usize, target as usize], data_f16))
            .map_err(|e| InferError::Runtime(format!("Ошибка создания FP16 тензора: {e}")))?;
        session
            .run(ort::inputs![input_name.as_str() => tensor])
            .map_err(|e| InferError::Runtime(format!("Ошибка инференса ONNX: {e}")))?
    } else {
        let mut input_f32 = vec![0.0f32; 3 * hw];
        let (r_plane, rest) = input_f32.split_at_mut(hw);
        let (g_plane, b_plane) = rest.split_at_mut(hw);
        for i in 0..hw {
            let p = i * 3;
            r_plane[i] = lut_r[rgb_raw[p] as usize];
            g_plane[i] = lut_g[rgb_raw[p + 1] as usize];
            b_plane[i] = lut_b[rgb_raw[p + 2] as usize];
        }
        let tensor = Tensor::from_array(([1usize, 3, target as usize, target as usize], input_f32))
            .map_err(|e| InferError::Runtime(format!("Ошибка создания FP32 тензора: {e}")))?;
        session
            .run(ort::inputs![input_name.as_str() => tensor])
            .map_err(|e| InferError::Runtime(format!("Ошибка инференса ONNX: {e}")))?
    };

    let output_val = if let Some(out_name) = spec.output_name.as_deref() {
        outputs
            .get(out_name)
            .ok_or_else(|| InferError::Runtime(format!("Выходной тензор '{out_name}' не найден")))?
    } else {
        &outputs[0]
    };

    let (out_w, out_h, mask_buf, min_u8, max_u8) =
        if let Ok((shape, slice)) = output_val.try_extract_tensor::<f32>() {
            let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
            let oh = *dims.get(dims.len().saturating_sub(2)).unwrap_or(&(target as usize)) as u32;
            let ow = *dims.get(dims.len().saturating_sub(1)).unwrap_or(&(target as usize)) as u32;
            let plane_len = (ow * oh) as usize;
            if slice.len() < plane_len {
                return Err(InferError::Runtime("Размер выходного тензора меньше ожидаемого".to_string()));
            }
            let plane = &slice[..plane_len];
            if check_dml_sanity && plane.iter().step_by(17).any(|v| !v.is_finite()) {
                return Err(InferError::Runtime("DirectML вернул нечисловые значения (NaN/Inf) в маске".to_string()));
            }
            let use_sigmoid = spec.output_mode == "alpha-mask-sigmoid"
                || plane.iter().step_by(31).any(|&v| v < -0.15 || v > 1.15);
            let mut buf = vec![0u8; plane_len];
            let mut mn = 255u8;
            let mut mx = 0u8;
            for (i, &v) in plane.iter().enumerate() {
                let prob = if use_sigmoid { 1.0 / (1.0 + (-v).exp()) } else { v };
                let b = (prob.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                if b < mn { mn = b; }
                if b > mx { mx = b; }
                buf[i] = b;
            }
            (ow, oh, buf, mn, mx)
        } else if let Ok((shape, slice)) = output_val.try_extract_tensor::<f16>() {
            let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
            let oh = *dims.get(dims.len().saturating_sub(2)).unwrap_or(&(target as usize)) as u32;
            let ow = *dims.get(dims.len().saturating_sub(1)).unwrap_or(&(target as usize)) as u32;
            let plane_len = (ow * oh) as usize;
            if slice.len() < plane_len {
                return Err(InferError::Runtime("Размер выходного тензора меньше ожидаемого".to_string()));
            }
            let plane = &slice[..plane_len];
            if check_dml_sanity && plane.iter().step_by(17).any(|v| !v.to_f32().is_finite()) {
                return Err(InferError::Runtime("DirectML вернул нечисловые значения (NaN/Inf) в маске".to_string()));
            }
            let use_sigmoid = spec.output_mode == "alpha-mask-sigmoid"
                || plane.iter().step_by(31).any(|v| {
                    let f = v.to_f32();
                    f < -0.15 || f > 1.15
                });
            let mut buf = vec![0u8; plane_len];
            let mut mn = 255u8;
            let mut mx = 0u8;
            for (i, v) in plane.iter().enumerate() {
                let f = v.to_f32();
                let prob = if use_sigmoid { 1.0 / (1.0 + (-f).exp()) } else { f };
                let b = (prob.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                if b < mn { mn = b; }
                if b > mx { mx = b; }
                buf[i] = b;
            }
            (ow, oh, buf, mn, mx)
        } else {
            return Err(InferError::Runtime("Неподдерживаемый тип выходного тензора маски".to_string()));
        };

    let out_range = max_u8.saturating_sub(min_u8);
    if check_dml_sanity && in_max.saturating_sub(in_min) >= 8 && out_range < 2 {
        return Err(InferError::Degenerate(
            "DirectML вернул пустую/вырожденную маску (вероятный сбой FP16 драйвера)".to_string(),
        ));
    }

    let raw_mask = GrayImage::from_raw(out_w, out_h, mask_buf)
        .ok_or_else(|| InferError::Runtime("Не удалось собрать изображение маски".to_string()))?;

    let final_mask = if out_w == orig_w && out_h == orig_h {
        raw_mask
    } else {
        image::imageops::resize(&raw_mask, orig_w, orig_h, FilterType::Triangle)
    };

    Ok((final_mask, orig_w, orig_h, out_range))
}

#[inline(always)]
fn float_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[inline(always)]
fn blend_u8(prev: u8, cur: u8, w: f32) -> u8 {
    let v = (prev as f32) * (1.0 - w) + (cur as f32) * w;
    (v.clamp(0.0, 255.0) + 0.5) as u8
}

fn run_upscale(
    session: &mut Session,
    img: &image::DynamicImage,
    spec: &ModelAgentOnnxSpec,
    tile_size: u32,
    tile_overlap: u32,
    check_dml_sanity: bool,
) -> Result<(Vec<u8>, u32, u32, u8), InferError> {
    let rgb = img.to_rgb8();
    let in_w = rgb.width();
    let in_h = rgb.height();
    let rgb_raw = rgb.as_raw();
    let scale = spec.scale_factor.unwrap_or(4);
    let out_w = in_w * scale;
    let out_h = in_h * scale;

    let input_name = spec
        .input_name
        .clone()
        .or_else(|| {
            session
                .inputs()
                .iter()
                .find(|i| i.name() != "denoise_strength")
                .or_else(|| session.inputs().first())
                .map(|i| i.name().to_string())
        })
        .ok_or_else(|| InferError::Runtime("Модель ONNX не имеет входов".to_string()))?;

    let img_fp16 = is_input_fp16(session, &input_name, spec.tensor_dtype == "fp16");
    let has_denoise = session.inputs().iter().any(|i| i.name() == "denoise_strength");
    let denoise_fp16 = has_denoise && is_input_fp16(session, "denoise_strength", img_fp16);

    let tile = tile_size.clamp(64, 512);
    let overlap = tile_overlap.min(tile / 4);
    let step = (tile - overlap * 2).max(32);

    // Direct 3-channel output buffer (48 MB for 4K) — avoids 256 MB f32 accumulators & per-tile copies.
    let out_pixels = (out_w as usize) * (out_h as usize);
    let mut out_buf = vec![0u8; out_pixels * 3];

    // Pre-compute normalization LUT [0..255] -> f32 / f16 for zero division in inner tile loops.
    let mut lut_r = [0.0f32; 256];
    let mut lut_g = [0.0f32; 256];
    let mut lut_b = [0.0f32; 256];
    for v in 0..256 {
        let f = v as f32 / 255.0;
        lut_r[v] = (f - spec.mean[0]) / spec.std[0];
        lut_g[v] = (f - spec.mean[1]) / spec.std[1];
        lut_b[v] = (f - spec.mean[2]) / spec.std[2];
    }
    let mut lut_r16 = [f16::ZERO; 256];
    let mut lut_g16 = [f16::ZERO; 256];
    let mut lut_b16 = [f16::ZERO; 256];
    if img_fp16 {
        for v in 0..256 {
            lut_r16[v] = f16::from_f32(lut_r[v]);
            lut_g16[v] = f16::from_f32(lut_g[v]);
            lut_b16[v] = f16::from_f32(lut_b[v]);
        }
    }

    // Sample input contrast so check_dml_sanity can catch solid-black/flat FP16 driver bugs
    // without ever rejecting legitimately solid-color synthetic test images.
    let mut in_min = 255u8;
    let mut in_max = 0u8;
    if check_dml_sanity {
        for &b in rgb_raw.iter().step_by(97) {
            if b < in_min {
                in_min = b;
            }
            if b > in_max {
                in_max = b;
            }
        }
    }

    // Reusable per-tile input buffers (avoids 20-72 heap allocations per 4K upscale)
    let max_pad_dim = (((tile + 7) / 8) * 8) as usize;
    let max_tile_elems = 3 * max_pad_dim * max_pad_dim;
    let mut tile_buf_f16: Vec<f16> = if img_fp16 {
        vec![f16::ZERO; max_tile_elems]
    } else {
        Vec::new()
    };
    let mut tile_buf_f32: Vec<f32> = if !img_fp16 {
        vec![0.0f32; max_tile_elems]
    } else {
        Vec::new()
    };

    let mut y0 = 0u32;
    while y0 < in_h {
        let mut x0 = 0u32;
        while x0 < in_w {
            let x_end = (x0 + tile).min(in_w);
            let y_end = (y0 + tile).min(in_h);
            let x_start = x_end.saturating_sub(tile);
            let y_start = y_end.saturating_sub(tile);
            let tw = x_end - x_start;
            let th = y_end - y_start;

            // Seamless overlap blending against already-written left/top neighbor pixels
            let blend_left = if x0 > 0 {
                ((x0 + overlap * 2).saturating_sub(x_start) * scale) as usize
            } else {
                0
            };
            let blend_top = if y0 > 0 {
                ((y0 + overlap * 2).saturating_sub(y_start) * scale) as usize
            } else {
                0
            };

            run_upscale_tile_into(
                session,
                &input_name,
                img_fp16,
                has_denoise,
                denoise_fp16,
                rgb_raw,
                in_w,
                x_start,
                y_start,
                tw,
                th,
                scale,
                spec,
                check_dml_sanity,
                &lut_r,
                &lut_g,
                &lut_b,
                &lut_r16,
                &lut_g16,
                &lut_b16,
                &mut tile_buf_f16,
                &mut tile_buf_f32,
                &mut out_buf,
                out_w as usize,
                blend_left,
                blend_top,
            )
            .map_err(InferError::Runtime)?;

            if x_end >= in_w {
                break;
            }
            x0 += step;
        }
        if y0 + tile >= in_h {
            break;
        }
        y0 += step;
    }

    // Sample output contrast for degenerate guard & CPU comparison
    let mut out_min = 255u8;
    let mut out_max = 0u8;
    for &b in out_buf.iter().step_by(97) {
        if b < out_min {
            out_min = b;
        }
        if b > out_max {
            out_max = b;
        }
    }
    let out_range = out_max.saturating_sub(out_min);

    // Degenerate output guard: if real input photo had contrast but DirectML produced a flat/black frame,
    // fail cleanly so worker self-heals to directml-safe or CPU (protects against AMD/Intel FP16 driver bugs).
    if check_dml_sanity && in_max.saturating_sub(in_min) >= 8 && out_range < 2 {
        return Err(InferError::Degenerate(
            "DirectML вернул пустой/одноцветный кадр при апскейле (вероятный сбой FP16 драйвера)"
                .to_string(),
        ));
    }

    Ok((out_buf, out_w, out_h, out_range))
}

#[allow(clippy::too_many_arguments)]
fn run_upscale_tile_into(
    session: &mut Session,
    input_name: &str,
    img_fp16: bool,
    has_denoise: bool,
    denoise_fp16: bool,
    rgb_raw: &[u8],
    in_w: u32,
    x0: u32,
    y0: u32,
    tw: u32,
    th: u32,
    scale: u32,
    spec: &ModelAgentOnnxSpec,
    check_dml_sanity: bool,
    lut_r: &[f32; 256],
    lut_g: &[f32; 256],
    lut_b: &[f32; 256],
    lut_r16: &[f16; 256],
    lut_g16: &[f16; 256],
    lut_b16: &[f16; 256],
    tile_buf_f16: &mut Vec<f16>,
    tile_buf_f32: &mut Vec<f32>,
    out_buf: &mut [u8],
    out_w: usize,
    blend_left: usize,
    blend_top: usize,
) -> Result<(), String> {
    // Pad tile dimensions to a multiple of 8 (required by window-attention models; harmless for CNNs)
    let pad_w = ((tw + 7) / 8) * 8;
    let pad_h = ((th + 7) / 8) * 8;
    let hw = (pad_w * pad_h) as usize;
    let needed = 3 * hw;
    let in_w_usize = in_w as usize;

    let outputs = if img_fp16 {
        if tile_buf_f16.len() < needed {
            tile_buf_f16.resize(needed, f16::ZERO);
        }
        let slice = &mut tile_buf_f16[..needed];
        let (r_plane, rest) = slice.split_at_mut(hw);
        let (g_plane, b_plane) = rest.split_at_mut(hw);
        for y in 0..pad_h {
            let sy = (y0 + y.min(th - 1)) as usize;
            let row_off = sy * in_w_usize;
            let dst_row = (y * pad_w) as usize;
            for x in 0..pad_w {
                let sx = (x0 + x.min(tw - 1)) as usize;
                let p = (row_off + sx) * 3;
                let idx = dst_row + x as usize;
                r_plane[idx] = lut_r16[rgb_raw[p] as usize];
                g_plane[idx] = lut_g16[rgb_raw[p + 1] as usize];
                b_plane[idx] = lut_b16[rgb_raw[p + 2] as usize];
            }
        }
        let tensor = TensorRef::from_array_view((
            [1usize, 3, pad_h as usize, pad_w as usize],
            &tile_buf_f16[..needed],
        ))
        .map_err(|e| format!("Ошибка создания FP16 тайла: {e}"))?;
        if has_denoise {
            if denoise_fp16 {
                let dn = Tensor::from_array(([1usize], vec![f16::from_f32(0.5)]))
                    .map_err(|e| format!("Ошибка создания denoise_strength: {e}"))?;
                session
                    .run(ort::inputs![input_name => tensor, "denoise_strength" => dn])
                    .map_err(|e| format!("Ошибка инференса апскейла: {e}"))?
            } else {
                let dn = Tensor::from_array(([1usize], vec![0.5f32]))
                    .map_err(|e| format!("Ошибка создания denoise_strength: {e}"))?;
                session
                    .run(ort::inputs![input_name => tensor, "denoise_strength" => dn])
                    .map_err(|e| format!("Ошибка инференса апскейла: {e}"))?
            }
        } else {
            session
                .run(ort::inputs![input_name => tensor])
                .map_err(|e| format!("Ошибка инференса апскейла: {e}"))?
        }
    } else {
        if tile_buf_f32.len() < needed {
            tile_buf_f32.resize(needed, 0.0f32);
        }
        let slice = &mut tile_buf_f32[..needed];
        let (r_plane, rest) = slice.split_at_mut(hw);
        let (g_plane, b_plane) = rest.split_at_mut(hw);
        for y in 0..pad_h {
            let sy = (y0 + y.min(th - 1)) as usize;
            let row_off = sy * in_w_usize;
            let dst_row = (y * pad_w) as usize;
            for x in 0..pad_w {
                let sx = (x0 + x.min(tw - 1)) as usize;
                let p = (row_off + sx) * 3;
                let idx = dst_row + x as usize;
                r_plane[idx] = lut_r[rgb_raw[p] as usize];
                g_plane[idx] = lut_g[rgb_raw[p + 1] as usize];
                b_plane[idx] = lut_b[rgb_raw[p + 2] as usize];
            }
        }
        let tensor = TensorRef::from_array_view((
            [1usize, 3, pad_h as usize, pad_w as usize],
            &tile_buf_f32[..needed],
        ))
        .map_err(|e| format!("Ошибка создания FP32 тайла: {e}"))?;
        if has_denoise {
            if denoise_fp16 {
                let dn = Tensor::from_array(([1usize], vec![f16::from_f32(0.5)]))
                    .map_err(|e| format!("Ошибка создания denoise_strength: {e}"))?;
                session
                    .run(ort::inputs![input_name => tensor, "denoise_strength" => dn])
                    .map_err(|e| format!("Ошибка инференса апскейла: {e}"))?
            } else {
                let dn = Tensor::from_array(([1usize], vec![0.5f32]))
                    .map_err(|e| format!("Ошибка создания denoise_strength: {e}"))?;
                session
                    .run(ort::inputs![input_name => tensor, "denoise_strength" => dn])
                    .map_err(|e| format!("Ошибка инференса апскейла: {e}"))?
            }
        } else {
            session
                .run(ort::inputs![input_name => tensor])
                .map_err(|e| format!("Ошибка инференса апскейла: {e}"))?
        }
    };

    let out_val = if let Some(out_name) = spec.output_name.as_deref() {
        outputs
            .get(out_name)
            .ok_or_else(|| format!("Выходной тензор '{out_name}' не найден"))?
    } else {
        &outputs[0]
    };

    let crop_w = (tw * scale) as usize;
    let crop_h = (th * scale) as usize;
    let dst_x0 = (x0 * scale) as usize;
    let dst_y0 = (y0 * scale) as usize;
    let bl = blend_left.min(crop_w);
    let bt = blend_top.min(crop_h);

    if let Ok((shape, slice)) = out_val.try_extract_tensor::<f32>() {
        let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
        let full_out_h = *dims.get(dims.len().saturating_sub(2)).unwrap_or(&((pad_h * scale) as usize));
        let full_out_w = *dims.get(dims.len().saturating_sub(1)).unwrap_or(&((pad_w * scale) as usize));
        let full_hw = full_out_w * full_out_h;
        if slice.len() < full_hw * 3 {
            return Err("Выходной тензор апскейла меньше ожидаемого".to_string());
        }
        if check_dml_sanity && slice[..full_hw * 3].iter().step_by(17).any(|v| !v.is_finite()) {
            return Err("DirectML вернул нечисловые значения (NaN/Inf) при апскейле".to_string());
        }
        let r_ch = &slice[0..full_hw];
        let g_ch = &slice[full_hw..2 * full_hw];
        let b_ch = &slice[2 * full_hw..3 * full_hw];

        for ty in 0..crop_h {
            let sy = ty.min(full_out_h - 1) * full_out_w;
            let dst_row = (dst_y0 + ty) * out_w + dst_x0;
            let wy = if ty < bt { (ty as f32 + 0.5) / (bt as f32) } else { 1.0 };

            if wy >= 1.0 && bl == 0 {
                for tx in 0..crop_w {
                    let s = sy + tx.min(full_out_w - 1);
                    let d = (dst_row + tx) * 3;
                    out_buf[d] = float_to_u8(r_ch[s]);
                    out_buf[d + 1] = float_to_u8(g_ch[s]);
                    out_buf[d + 2] = float_to_u8(b_ch[s]);
                }
            } else {
                for tx in 0..crop_w {
                    let s = sy + tx.min(full_out_w - 1);
                    let d = (dst_row + tx) * 3;
                    let r = float_to_u8(r_ch[s]);
                    let g = float_to_u8(g_ch[s]);
                    let b = float_to_u8(b_ch[s]);
                    if tx < bl || ty < bt {
                        let wx = if tx < bl { (tx as f32 + 0.5) / (bl as f32) } else { 1.0 };
                        let w = wx * wy;
                        out_buf[d] = blend_u8(out_buf[d], r, w);
                        out_buf[d + 1] = blend_u8(out_buf[d + 1], g, w);
                        out_buf[d + 2] = blend_u8(out_buf[d + 2], b, w);
                    } else {
                        out_buf[d] = r;
                        out_buf[d + 1] = g;
                        out_buf[d + 2] = b;
                    }
                }
            }
        }
        Ok(())
    } else if let Ok((shape, slice)) = out_val.try_extract_tensor::<f16>() {
        let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
        let full_out_h = *dims.get(dims.len().saturating_sub(2)).unwrap_or(&((pad_h * scale) as usize));
        let full_out_w = *dims.get(dims.len().saturating_sub(1)).unwrap_or(&((pad_w * scale) as usize));
        let full_hw = full_out_w * full_out_h;
        if slice.len() < full_hw * 3 {
            return Err("Выходной тензор апскейла меньше ожидаемого".to_string());
        }
        if check_dml_sanity && slice[..full_hw * 3].iter().step_by(17).any(|v| !v.to_f32().is_finite()) {
            return Err("DirectML вернул нечисловые значения (NaN/Inf) при апскейле".to_string());
        }
        let r_ch = &slice[0..full_hw];
        let g_ch = &slice[full_hw..2 * full_hw];
        let b_ch = &slice[2 * full_hw..3 * full_hw];

        for ty in 0..crop_h {
            let sy = ty.min(full_out_h - 1) * full_out_w;
            let dst_row = (dst_y0 + ty) * out_w + dst_x0;
            let wy = if ty < bt { (ty as f32 + 0.5) / (bt as f32) } else { 1.0 };

            if wy >= 1.0 && bl == 0 {
                for tx in 0..crop_w {
                    let s = sy + tx.min(full_out_w - 1);
                    let d = (dst_row + tx) * 3;
                    out_buf[d] = float_to_u8(r_ch[s].to_f32());
                    out_buf[d + 1] = float_to_u8(g_ch[s].to_f32());
                    out_buf[d + 2] = float_to_u8(b_ch[s].to_f32());
                }
            } else {
                for tx in 0..crop_w {
                    let s = sy + tx.min(full_out_w - 1);
                    let d = (dst_row + tx) * 3;
                    let r = float_to_u8(r_ch[s].to_f32());
                    let g = float_to_u8(g_ch[s].to_f32());
                    let b = float_to_u8(b_ch[s].to_f32());
                    if tx < bl || ty < bt {
                        let wx = if tx < bl { (tx as f32 + 0.5) / (bl as f32) } else { 1.0 };
                        let w = wx * wy;
                        out_buf[d] = blend_u8(out_buf[d], r, w);
                        out_buf[d + 1] = blend_u8(out_buf[d + 1], g, w);
                        out_buf[d + 2] = blend_u8(out_buf[d + 2], b, w);
                    } else {
                        out_buf[d] = r;
                        out_buf[d + 1] = g;
                        out_buf[d + 2] = b;
                    }
                }
            }
        }
        Ok(())
    } else {
        Err("Неподдерживаемый тип выходного тензора апскейла".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_spec() -> ModelAgentOnnxSpec {
        ModelAgentOnnxSpec {
            runtime: "onnx".into(),
            onnx_file: "onnx/model.onnx".into(),
            extra_files: None,
            sha256: None,
            input_name: None,
            output_name: None,
            input_size: Some(1024),
            mean: [0.0, 0.0, 0.0],
            std: [1.0, 1.0, 1.0],
            tensor_dtype: "fp32".into(),
            output_mode: "rgb-01".into(),
            scale_factor: Some(4),
            default_tile_size: Some(256),
            tile_overlap: Some(16),
        }
    }

    #[test]
    fn validates_agent_spec_bounds() {
        let ok = sample_spec();
        assert!(validate_agent_spec("upscale", &ok).is_ok());
        assert!(validate_agent_spec("remove-bg", &ok).is_ok());
        assert!(validate_agent_spec("shell", &ok).is_err());

        let mut bad_scale = sample_spec();
        bad_scale.scale_factor = Some(0);
        assert!(validate_agent_spec("upscale", &bad_scale).is_err());

        let mut bad_std = sample_spec();
        bad_std.std = [1.0, 0.0, 1.0];
        assert!(validate_agent_spec("remove-bg", &bad_std).is_err());

        let mut bad_input = sample_spec();
        bad_input.input_size = Some(0);
        assert!(validate_agent_spec("remove-bg", &bad_input).is_err());
    }

    #[test]
    fn bmp_rgb_roundtrip_odd_width() {
        let w = 5u32;
        let h = 3u32;
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for i in 0..(w * h) {
            rgb.push((i * 17 % 256) as u8);
            rgb.push((i * 31 % 256) as u8);
            rgb.push((i * 53 % 256) as u8);
        }
        let tmp = std::env::temp_dir().join(format!(
            "preseter_bmp_test_{}.bmp",
            uuid::Uuid::new_v4().simple()
        ));
        encode_fast_bmp_rgb(&tmp.to_string_lossy(), &rgb, w, h).expect("encode bmp");
        let bytes = fs::read(&tmp).expect("read bmp");
        let _ = fs::remove_file(&tmp);
        let decoded = image::load_from_memory(&bytes).expect("decode bmp").to_rgb8();
        assert_eq!(decoded.width(), w);
        assert_eq!(decoded.height(), h);
        assert_eq!(decoded.as_raw(), &rgb);
    }
}
