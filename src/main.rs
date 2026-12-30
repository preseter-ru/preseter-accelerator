#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

mod blobs;
mod config;
mod hardware;
mod lease;
mod models;
mod onnx_worker;
mod package_env;
mod protocol;
mod security;
mod server;
#[cfg(windows)]
mod status_window;
mod tray;
mod worker_host;

use tracing::{error, info};

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Isolated child process mode: never starts HTTP server or tray UI.
    if args.iter().any(|a| a == "--worker") {
        onnx_worker::run_worker_loop();
        return;
    }

    let is_autostart =
        args.iter().any(|a| a == "--autostart") || package_env::is_msix_startup_activation();
    let no_tray = args.iter().any(|a| a == "--no-tray");
    let no_open = args.iter().any(|a| a == "--no-open") || is_autostart;
    let dev_mode = args.iter().any(|a| a == "--dev");

    // Single-instance guard: never spawn a second daemon on another port.
    // If already running and user clicks the desktop/Start shortcut again, bring the existing status window to front.
    let _single_instance_guard = match acquire_single_instance_lock() {
        Some(guard) => guard,
        None => {
            if !no_open {
                #[cfg(windows)]
                let focused = status_window::notify_existing_instance_to_show();
                #[cfg(not(windows))]
                let focused = false;
                if !focused {
                    let url = tray::build_connect_url(protocol::DEFAULT_PORT, None, dev_mode);
                    tray::open_url_in_browser(&url);
                }
            }
            return;
        }
    };

    init_logging();

    let cfg = config::load_or_create_config();
    let already_paired = cfg.agent_token.is_some();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Failed to create tokio runtime");

    let state = server::build_app_state(cfg);
    let (listener, port) = match rt.block_on(server::bind_local_listener()) {
        Ok(res) => res,
        Err(err) => {
            error!("{err}");
            return;
        }
    };

    info!("Preseter Accelerator listening on http://127.0.0.1:{port}");

    let router = server::build_router(state.clone());
    server::spawn_background_housekeeping(state.clone(), rt.handle());

    let pair_code_for_first_run = rt.block_on(async { state.pairing_code.read().await.clone() });

    rt.spawn(async move {
        if let Err(err) = axum::serve(listener, router).await {
            error!("HTTP server exited with error: {err}");
        }
    });

    // Zero-friction onboarding ("download and forget"):
    // On first manual launch (not yet paired), wait briefly for HTTP listener readiness,
    // then automatically open preseter.ru with one-time pairing code.
    if !already_paired && !no_open {
        let url = tray::build_connect_url(port, Some(&pair_code_for_first_run), dev_mode);
        info!("First launch — opening browser for automatic pairing: {url}");
        std::thread::sleep(std::time::Duration::from_millis(400));
        tray::open_url_in_browser(&url);
    }

    if no_tray {
        rt.block_on(async {
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending::<()>().await;
            }
            state.worker.force_kill().await;
        });
    } else {
        // Show compact status window on manual launch; stay silently in tray on --autostart / --no-open
        tray::run_tray_loop(state, port, rt.handle().clone(), dev_mode, !no_open);
    }
}

fn init_logging() {
    let logs_dir = config::app_data_dir().join("logs");
    let _ = std::fs::create_dir_all(&logs_dir);
    let log_path = logs_dir.join("engine.log");
    // Rotate log file if it exceeds 2 MB
    if let Ok(meta) = std::fs::metadata(&log_path) {
        if meta.len() > 2 * 1024 * 1024 {
            let old_path = logs_dir.join("engine.log.old");
            let _ = std::fs::remove_file(&old_path);
            let _ = std::fs::rename(&log_path, &old_path);
        }
    }
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .try_init();
    }
}

#[cfg(windows)]
struct SingleInstanceGuard(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn acquire_single_instance_lock() -> Option<SingleInstanceGuard> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = OsStr::new("Local\\PreseterAcceleratorSingleInstance")
        .encode_wide()
        .chain(Some(0))
        .collect();

    unsafe {
        let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

#[cfg(not(windows))]
struct SingleInstanceGuard;

#[cfg(not(windows))]
fn acquire_single_instance_lock() -> Option<SingleInstanceGuard> {
    Some(SingleInstanceGuard)
}
