use crate::config::{app_data_dir, save_config, set_windows_autostart};
use crate::package_env::is_packaged_msix;
use crate::protocol::APP_VERSION;
use crate::server::AppState;
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use tokio::runtime::Handle;

const LATEST_MANIFEST_URL: &str =
    "https://preseter.ru/downloads/preseter-accelerator-latest.json";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LatestReleaseManifest {
    version: String,
    #[serde(default)]
    download_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate,
    Available { version: String, url: String },
    Error,
}

pub fn is_newer_semver(candidate: &str, current: &str) -> bool {
    let parse = |s: &str| -> [u32; 3] {
        let mut out = [0u32; 3];
        for (i, part) in s.trim_start_matches('v').split('.').take(3).enumerate() {
            out[i] = part.parse::<u32>().unwrap_or(0);
        }
        out
    };
    parse(candidate) > parse(current)
}

async fn check_available_update() -> UpdateCheckOutcome {
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .user_agent(format!("PreseterAccelerator/{APP_VERSION}"))
        .build()
    else {
        return UpdateCheckOutcome::Error;
    };
    let Ok(resp) = client.get(LATEST_MANIFEST_URL).send().await else {
        return UpdateCheckOutcome::Error;
    };
    if !resp.status().is_success() {
        return UpdateCheckOutcome::Error;
    }
    let Ok(manifest) = resp.json::<LatestReleaseManifest>().await else {
        return UpdateCheckOutcome::Error;
    };
    if is_newer_semver(&manifest.version, APP_VERSION) {
        let url = match manifest.download_url {
            Some(ref u) if u.starts_with("https://") => u.clone(),
            Some(ref u) if u.starts_with('/') => format!("https://preseter.ru{u}"),
            _ => "https://preseter.ru/app/accelerator?update=1".to_string(),
        };
        return UpdateCheckOutcome::Available {
            version: manifest.version,
            url,
        };
    }
    UpdateCheckOutcome::UpToDate
}

pub fn build_connect_url(port: u16, pair_code: Option<&str>, dev_mode: bool) -> String {
    let base = if dev_mode {
        "http://localhost:5173"
    } else {
        "https://preseter.ru"
    };
    match pair_code {
        Some(code) => format!("{base}/app/accelerator?agent_pair={code}&agent_port={port}"),
        None => format!("{base}/app/accelerator?agent_port={port}"),
    }
}

#[cfg(windows)]
pub fn open_url_in_browser(url: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let op: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = OsStr::new(url).encode_wide().chain(Some(0)).collect();
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(not(windows))]
pub fn open_url_in_browser(_url: &str) {}

#[cfg(windows)]
fn open_logs_folder() {
    let logs_dir = app_data_dir().join("logs");
    let _ = std::fs::create_dir_all(&logs_dir);
    open_url_in_browser(&logs_dir.to_string_lossy());
}

#[cfg(windows)]
fn build_brand_tray_icon() -> Option<tray_icon::Icon> {
    const ICON_PNG: &[u8] = include_bytes!("../assets/icon-192.png");
    let img = image::load_from_memory(ICON_PNG).ok()?;
    let resized = img
        .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    tray_icon::Icon::from_rgba(resized.into_raw(), 32, 32).ok()
}

#[cfg(windows)]
fn format_device_and_mode(
    state: &AppState,
    provider: &str,
    gpu_index: u32,
    worker_active: bool,
    is_processing: bool,
) -> (String, String) {
    let selected_gpu = state
        .hardware
        .gpus
        .iter()
        .find(|g| g.index == gpu_index)
        .or_else(|| state.hardware.gpus.first());

    let device_label = if provider == "cpu" {
        format!("CPU · {} потоков", state.hardware.cpu_cores)
    } else if let Some(gpu) = selected_gpu {
        if gpu.vram_mb >= 1024 {
            let gb = ((gpu.vram_mb as f64) / 1024.0).round() as u64;
            format!("{} · {gb} ГБ", gpu.name)
        } else {
            gpu.name.clone()
        }
    } else {
        format!("CPU · {} потоков", state.hardware.cpu_cores)
    };

    let engine_part = match provider {
        "auto" => {
            if selected_gpu.is_some() {
                "DirectML (авто)"
            } else {
                "CPU (авто)"
            }
        }
        "directml" => "DirectML",
        "cpu" => "CPU",
        other => other,
    };

    let worker_part = if is_processing {
        "обработка"
    } else if worker_active {
        "воркер активен"
    } else {
        "в простое"
    };

    (device_label, format!("{engine_part} · {worker_part}"))
}

#[cfg(windows)]
fn read_window_snapshot(
    state: &AppState,
    rt: &Handle,
    update_status: &crate::status_window::UpdateStatus,
    is_msix: bool,
) -> crate::status_window::WindowSnapshot {
    use std::time::Duration;

    let (autostart, paired, provider, gpu_index, recently_active, worker_active, is_processing) =
        rt.block_on(async {
            let cfg = state.config.read().await;
            let seen = *state.last_client_seen.read().await;
            let recent = seen
                .map(|t| t.elapsed() < Duration::from_secs(120))
                .unwrap_or(false);
            let (w_active, processing, _) = state.worker.status().await;
            (
                cfg.settings.autostart,
                cfg.agent_token.is_some(),
                cfg.settings.execution_provider.clone(),
                cfg.settings.gpu_index,
                recent,
                w_active,
                processing,
            )
        });

    let (device_label, mode_label) =
        format_device_and_mode(state, &provider, gpu_index, worker_active, is_processing);

    crate::status_window::WindowSnapshot {
        version: APP_VERSION.to_string(),
        is_msix,
        paired,
        recently_active,
        is_processing,
        worker_active,
        device_label,
        mode_label,
        autostart,
        update: update_status.clone(),
    }
}

#[cfg(windows)]
pub fn run_tray_loop(
    state: AppState,
    port: u16,
    rt: Handle,
    dev_mode: bool,
    show_window_initially: bool,
) {
    use crate::status_window::{
        post_update_result_message, StatusWindow, UpdateStatus, WindowAction, WM_APP_UPDATE_RESULT,
    };
    use std::time::Duration;
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, PostQuitMessage, SetTimer, TranslateMessage, MSG, WM_TIMER,
    };

    let is_msix = is_packaged_msix();
    let initial_update = if is_msix {
        UpdateStatus::ManagedByStore
    } else {
        UpdateStatus::Idle
    };

    let initial_snapshot = read_window_snapshot(&state, &rt, &initial_update, is_msix);

    let initial_status_text = if initial_snapshot.paired {
        format!("v{APP_VERSION} · привязан к preseter.ru")
    } else {
        format!("v{APP_VERSION} · ожидает подключения")
    };
    let initial_primary_label = if initial_snapshot.paired {
        "Открыть Пресетер"
    } else {
        "Подключить Пресетер"
    };

    let status_item = MenuItem::new(initial_status_text, false, None);
    let show_window_item = MenuItem::new("Открыть окно", true, None);
    let primary_item = MenuItem::new(initial_primary_label, true, None);
    let update_item = (!is_msix).then(|| MenuItem::new("Проверить обновления", true, None));
    let autostart_item = (!is_msix).then(|| {
        CheckMenuItem::new(
            "Запускать вместе с Windows",
            true,
            initial_snapshot.autostart,
            None,
        )
    });
    let quit_item = MenuItem::new("Выход", true, None);

    let make_tray_icon = || -> Result<tray_icon::TrayIcon, tray_icon::Error> {
        let menu = Menu::new();
        let _ = menu.append(&status_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&show_window_item);
        let _ = menu.append(&primary_item);
        if let Some(ref item) = update_item {
            let _ = menu.append(item);
        }
        if let Some(ref item) = autostart_item {
            let _ = menu.append(item);
        }
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit_item);

        // Disable menu_on_left_click so left-click opens the status window while right-click opens the menu.
        let mut builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("Ускоритель Пресетер");
        if let Some(icon) = build_brand_tray_icon() {
            builder = builder.with_icon(icon);
        }
        builder.build()
    };

    let mut tray_icon = match make_tray_icon() {
        Ok(icon) => Some(icon),
        Err(err) => {
            tracing::warn!("TrayIconBuilder failed ({err}); continuing with status window loop");
            None
        }
    };

    let status_window = StatusWindow::create(initial_snapshot.clone(), show_window_initially);
    let hwnd_raw = status_window
        .as_ref()
        .map(|w| w.raw_hwnd_isize())
        .unwrap_or(0);

    let update_state: Arc<Mutex<UpdateStatus>> = Arc::new(Mutex::new(initial_update));
    if !is_msix {
        let update_slot = update_state.clone();
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            loop {
                if let UpdateCheckOutcome::Available { version, url } =
                    check_available_update().await
                {
                    if let Ok(mut guard) = update_slot.lock() {
                        *guard = UpdateStatus::Available { version, url };
                    }
                    post_update_result_message(hwnd_raw, false);
                }
                tokio::time::sleep(Duration::from_secs(12 * 3600)).await;
            }
        });
    }

    tracing::info!(
        "UI message loop starting (window={}, tray={})",
        status_window.is_some(),
        tray_icon.is_some()
    );

    let show_window_id = show_window_item.id().clone();
    let primary_id = primary_item.id().clone();
    let update_id = update_item.as_ref().map(|i| i.id().clone());
    let autostart_id = autostart_item.as_ref().map(|i| i.id().clone());
    let quit_id = quit_item.id().clone();

    let menu_rx = MenuEvent::receiver();
    let tray_rx = TrayIconEvent::receiver();

    let mut last_autostart = initial_snapshot.autostart;
    let mut last_paired = initial_snapshot.paired;
    let mut last_status_text = String::new();
    let mut last_update_status = update_state
        .lock()
        .map(|g| g.clone())
        .unwrap_or(UpdateStatus::Idle);

    let trigger_update_check = |from_tray: bool,
                                update_state: &Arc<Mutex<UpdateStatus>>,
                                rt: &Handle,
                                status_window: &Option<StatusWindow>| {
        let current = update_state
            .lock()
            .map(|g| g.clone())
            .unwrap_or(UpdateStatus::Idle);
        match current {
            UpdateStatus::Available { url, .. } => {
                open_url_in_browser(&url);
            }
            UpdateStatus::Checking => {
                if from_tray {
                    if let Some(win) = status_window {
                        win.show();
                    }
                }
            }
            UpdateStatus::ManagedByStore => {}
            _ => {
                if let Ok(mut guard) = update_state.lock() {
                    *guard = UpdateStatus::Checking;
                }
                let slot = update_state.clone();
                rt.spawn(async move {
                    let outcome = check_available_update().await;
                    let next = match outcome {
                        UpdateCheckOutcome::UpToDate => UpdateStatus::UpToDate,
                        UpdateCheckOutcome::Available { version, url } => {
                            UpdateStatus::Available { version, url }
                        }
                        UpdateCheckOutcome::Error => UpdateStatus::Error,
                    };
                    if let Ok(mut guard) = slot.lock() {
                        *guard = next;
                    }
                    post_update_result_message(hwnd_raw, from_tray);
                });
            }
        }
    };

    let sync_ui = |tray_icon: &mut Option<tray_icon::TrayIcon>,
                   last_autostart: &mut bool,
                   last_paired: &mut bool,
                   last_status_text: &mut String,
                   last_update_status: &mut UpdateStatus| {
        // If autostart launched before Explorer's Shell_TrayWnd was ready, attach the tray icon once available
        if tray_icon.is_none() {
            let shell_ready = unsafe {
                windows::Win32::UI::WindowsAndMessaging::FindWindowW(
                    windows::core::w!("Shell_TrayWnd"),
                    windows::core::PCWSTR::null(),
                )
                .is_ok_and(|h| !h.is_invalid())
            };
            if shell_ready {
                if let Ok(icon) = make_tray_icon() {
                    tracing::info!("Shell_TrayWnd became available — tray icon attached");
                    *tray_icon = Some(icon);
                    last_status_text.clear();
                }
            }
        }

        let cur_update = update_state
            .lock()
            .map(|g| g.clone())
            .unwrap_or(UpdateStatus::Idle);
        let snap = read_window_snapshot(&state, &rt, &cur_update, is_msix);

        if let Some(ref win) = status_window {
            win.update_snapshot(snap.clone());
        }

        if snap.autostart != *last_autostart {
            *last_autostart = snap.autostart;
            if let Some(ref item) = autostart_item {
                item.set_checked(snap.autostart);
            }
        }

        if snap.paired != *last_paired {
            *last_paired = snap.paired;
            primary_item.set_text(if snap.paired {
                "Открыть Пресетер"
            } else {
                "Подключить Пресетер"
            });
        }

        if cur_update != *last_update_status {
            *last_update_status = cur_update.clone();
            if let Some(ref item) = update_item {
                match cur_update {
                    UpdateStatus::Available { ref version, .. } => {
                        item.set_text(&format!("Доступно обновление v{version} — скачать"));
                    }
                    UpdateStatus::Checking => {
                        item.set_text("Проверяем обновления…");
                    }
                    UpdateStatus::UpToDate => {
                        item.set_text(&format!("Версия актуальна (v{APP_VERSION})"));
                    }
                    _ => {
                        item.set_text("Проверить обновления");
                    }
                }
            }
        }

        let next_status = if snap.is_processing {
            format!("v{APP_VERSION} · подключён · идёт обработка")
        } else if snap.paired && snap.recently_active {
            format!("v{APP_VERSION} · подключён к preseter.ru")
        } else if snap.paired {
            format!("v{APP_VERSION} · готов (привязан к preseter.ru)")
        } else {
            format!("v{APP_VERSION} · не подключён")
        };

        if next_status != *last_status_text {
            *last_status_text = next_status.clone();
            status_item.set_text(&next_status);
            if let Some(ref icon) = tray_icon {
                let _ = icon.set_tooltip(Some(format!("Ускоритель Пресетер — {next_status}")));
            }
        }
    };

    // Always include a fresh one-time pairing code: POST /v1/pair returns the existing token
    // without breaking open tabs, so one button seamlessly opens preseter.ru AND re-pairs
    // if cookies/localStorage were cleared or the user switched default browsers.
    let open_primary_url = || {
        let pair_code = rt.block_on(async { state.pairing_code.read().await.clone() });
        let url = build_connect_url(port, Some(&pair_code), dev_mode);
        open_url_in_browser(&url);
    };

    let toggle_autostart = |last_autostart: &mut bool| {
        if is_msix {
            open_url_in_browser("ms-settings:startupapps");
            return;
        }
        let next_val = rt.block_on(async {
            let mut cfg = state.config.write().await;
            cfg.settings.autostart = !cfg.settings.autostart;
            let enabled = cfg.settings.autostart;
            let _ = set_windows_autostart(enabled);
            save_config(&cfg);
            enabled
        });
        *last_autostart = next_val;
        if let Some(ref item) = autostart_item {
            item.set_checked(next_val);
        }
    };

    // Native Win32 message loop — 0% CPU in idle, syncs window & tray with website settings every 1.2s
    unsafe {
        let _timer = SetTimer(None, 0, 1200, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);

            if msg.message == WM_TIMER {
                sync_ui(
                    &mut tray_icon,
                    &mut last_autostart,
                    &mut last_paired,
                    &mut last_status_text,
                    &mut last_update_status,
                );
            } else if msg.message == WM_APP_UPDATE_RESULT {
                let from_tray = msg.wParam.0 != 0;
                sync_ui(
                    &mut tray_icon,
                    &mut last_autostart,
                    &mut last_paired,
                    &mut last_status_text,
                    &mut last_update_status,
                );
                if from_tray {
                    let cur = update_state
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or(UpdateStatus::Idle);
                    match cur {
                        UpdateStatus::Available { url, .. } => {
                            open_url_in_browser(&url);
                        }
                        UpdateStatus::UpToDate | UpdateStatus::Error => {
                            // Never open the website when already up to date — show the compact window with inline status instead
                            if let Some(ref win) = status_window {
                                win.show();
                            }
                        }
                        _ => {}
                    }
                }
            }

            // Left-click or double-click on tray icon opens/focuses the compact status window
            while let Ok(ev) = tray_rx.try_recv() {
                let should_show = matches!(
                    ev,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    }
                );
                if should_show {
                    sync_ui(
                        &mut tray_icon,
                        &mut last_autostart,
                        &mut last_paired,
                        &mut last_status_text,
                        &mut last_update_status,
                    );
                    if let Some(ref win) = status_window {
                        win.show();
                    }
                }
            }

            // Process clicks inside the native status window immediately
            let mut should_quit = false;
            if let Some(ref win) = status_window {
                for action in win.drain_actions() {
                    match action {
                        WindowAction::PrimaryAction => open_primary_url(),
                        WindowAction::CheckOrDownloadUpdate => {
                            trigger_update_check(false, &update_state, &rt, &status_window);
                            sync_ui(
                                &mut tray_icon,
                                &mut last_autostart,
                                &mut last_paired,
                                &mut last_status_text,
                                &mut last_update_status,
                            );
                        }
                        WindowAction::ToggleAutostart => {
                            toggle_autostart(&mut last_autostart);
                            sync_ui(
                                &mut tray_icon,
                                &mut last_autostart,
                                &mut last_paired,
                                &mut last_status_text,
                                &mut last_update_status,
                            );
                        }
                        WindowAction::OpenLogs => open_logs_folder(),
                        WindowAction::MinimizeToTray => win.hide(),
                        WindowAction::Quit => {
                            should_quit = true;
                        }
                    }
                }
            }

            while let Ok(event) = menu_rx.try_recv() {
                if event.id == show_window_id {
                    sync_ui(
                        &mut tray_icon,
                        &mut last_autostart,
                        &mut last_paired,
                        &mut last_status_text,
                        &mut last_update_status,
                    );
                    if let Some(ref win) = status_window {
                        win.show();
                    }
                } else if event.id == primary_id {
                    open_primary_url();
                } else if update_id.as_ref().is_some_and(|id| event.id == *id) {
                    trigger_update_check(true, &update_state, &rt, &status_window);
                    sync_ui(
                        &mut tray_icon,
                        &mut last_autostart,
                        &mut last_paired,
                        &mut last_status_text,
                        &mut last_update_status,
                    );
                } else if autostart_id.as_ref().is_some_and(|id| event.id == *id) {
                    toggle_autostart(&mut last_autostart);
                    sync_ui(
                        &mut tray_icon,
                        &mut last_autostart,
                        &mut last_paired,
                        &mut last_status_text,
                        &mut last_update_status,
                    );
                } else if event.id == quit_id {
                    should_quit = true;
                }
            }

            if should_quit {
                rt.block_on(async {
                    state.worker.force_kill().await;
                });
                if let Some(ref win) = status_window {
                    win.destroy();
                }
                PostQuitMessage(0);
                break;
            }
        }
    }
}

#[cfg(not(windows))]
pub fn run_tray_loop(
    _state: AppState,
    _port: u16,
    _rt: Handle,
    _dev_mode: bool,
    _show_window_initially: bool,
) {
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works_for_updates() {
        assert!(is_newer_semver("1.1.0", "1.0.0"));
        assert!(is_newer_semver("v1.2.0", "1.1.9"));
        assert!(!is_newer_semver("1.1.0", "1.1.0"));
        assert!(!is_newer_semver("1.0.9", "1.1.0"));
    }

    #[test]
    fn build_connect_url_formats_pair_and_open_urls() {
        assert_eq!(
            build_connect_url(17845, None, false),
            "https://preseter.ru/app/accelerator?agent_port=17845"
        );
        assert_eq!(
            build_connect_url(17845, Some("abc"), false),
            "https://preseter.ru/app/accelerator?agent_pair=abc&agent_port=17845"
        );
        assert_eq!(
            build_connect_url(17845, Some("abc"), true),
            "http://localhost:5173/app/accelerator?agent_pair=abc&agent_port=17845"
        );
    }
}
