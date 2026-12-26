use crate::config::{save_config, set_windows_autostart};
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

fn is_newer_semver(candidate: &str, current: &str) -> bool {
    let parse = |s: &str| -> [u32; 3] {
        let mut out = [0u32; 3];
        for (i, part) in s.trim_start_matches('v').split('.').take(3).enumerate() {
            out[i] = part.parse::<u32>().unwrap_or(0);
        }
        out
    };
    parse(candidate) > parse(current)
}

async fn fetch_available_update() -> Option<(String, String)> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .user_agent(format!("PreseterAccelerator/{APP_VERSION}"))
        .build()
        .ok()?;
    let resp = client.get(LATEST_MANIFEST_URL).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let manifest: LatestReleaseManifest = resp.json().await.ok()?;
    if is_newer_semver(&manifest.version, APP_VERSION) {
        let url = match manifest.download_url {
            Some(ref u) if u.starts_with("https://") => u.clone(),
            Some(ref u) if u.starts_with('/') => format!("https://preseter.ru{u}"),
            _ => "https://preseter.ru/app/accelerator?update=1".to_string(),
        };
        return Some((manifest.version, url));
    }
    None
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
fn build_brand_tray_icon() -> Option<tray_icon::Icon> {
    const ICON_PNG: &[u8] = include_bytes!("../assets/icon-192.png");
    let img = image::load_from_memory(ICON_PNG).ok()?;
    let resized = img
        .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    tray_icon::Icon::from_rgba(resized.into_raw(), 32, 32).ok()
}

#[cfg(windows)]
pub fn run_tray_loop(state: AppState, port: u16, rt: Handle, dev_mode: bool) {
    use std::time::Duration;
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::TrayIconBuilder;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, PostQuitMessage, SetTimer, TranslateMessage, MSG, WM_TIMER,
    };

    let (autostart_initial, paired_initial) = rt.block_on(async {
        let cfg = state.config.read().await;
        (cfg.settings.autostart, cfg.agent_token.is_some())
    });

    let initial_status_text = if paired_initial {
        format!("v{APP_VERSION} · привязан к preseter.ru")
    } else {
        format!("v{APP_VERSION} · ожидает подключения")
    };

    let status_item = MenuItem::new(initial_status_text, false, None);
    let open_item = MenuItem::new("Открыть Ускоритель в Пресетер", true, None);
    let pair_item = MenuItem::new("Подключить браузер", true, None);
    let update_item = MenuItem::new("Проверить обновления", true, None);
    let autostart_item = CheckMenuItem::new(
        "Запускать вместе с Windows",
        true,
        autostart_initial,
        None,
    );
    let quit_item = MenuItem::new("Выход", true, None);

    let menu = Menu::new();
    let _ = menu.append(&status_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&open_item);
    let _ = menu.append(&pair_item);
    let _ = menu.append(&update_item);
    let _ = menu.append(&autostart_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&quit_item);

    let available_update: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    {
        let update_slot = available_update.clone();
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            loop {
                if let Some(found) = fetch_available_update().await {
                    if let Ok(mut guard) = update_slot.lock() {
                        *guard = Some(found);
                    }
                }
                tokio::time::sleep(Duration::from_secs(12 * 3600)).await;
            }
        });
    }

    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Ускоритель Пресетер");
    if let Some(icon) = build_brand_tray_icon() {
        builder = builder.with_icon(icon);
    }
    let tray_icon = match builder.build() {
        Ok(icon) => icon,
        Err(_) => {
            // If tray icon cannot be created (e.g. non-interactive session), keep HTTP server alive
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    };

    let open_id = open_item.id().clone();
    let pair_id = pair_item.id().clone();
    let update_id = update_item.id().clone();
    let autostart_id = autostart_item.id().clone();
    let quit_id = quit_item.id().clone();

    let menu_rx = MenuEvent::receiver();

    let mut last_autostart = autostart_initial;
    let mut last_status_text = String::new();
    let mut last_update_ver: Option<String> = None;

    // Native Win32 message loop — 0% CPU in idle, syncs menu state with website settings every 1.5s
    unsafe {
        let _timer = SetTimer(None, 0, 1500, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);

            if msg.message == WM_TIMER {
                let (cur_autostart, cur_paired, recently_active, is_processing) =
                    rt.block_on(async {
                        let cfg = state.config.read().await;
                        let seen = *state.last_client_seen.read().await;
                        let recent = seen
                            .map(|t| t.elapsed() < Duration::from_secs(120))
                            .unwrap_or(false);
                        let (_w_active, processing, _) = state.worker.status().await;
                        (cfg.settings.autostart, cfg.agent_token.is_some(), recent, processing)
                    });

                if cur_autostart != last_autostart {
                    last_autostart = cur_autostart;
                    autostart_item.set_checked(cur_autostart);
                }

                let next_status = if is_processing {
                    format!("v{APP_VERSION} · подключён · идёт обработка")
                } else if cur_paired && recently_active {
                    format!("v{APP_VERSION} · подключён к preseter.ru")
                } else if cur_paired {
                    format!("v{APP_VERSION} · готов (привязан к preseter.ru)")
                } else {
                    format!("v{APP_VERSION} · не подключён")
                };

                if let Ok(guard) = available_update.lock() {
                    let cur_ver = guard.as_ref().map(|(v, _)| v.clone());
                    if cur_ver != last_update_ver {
                        last_update_ver = cur_ver.clone();
                        if let Some(ver) = cur_ver {
                            update_item.set_text(&format!("Доступно обновление v{ver} — скачать"));
                        } else {
                            update_item.set_text("Проверить обновления");
                        }
                    }
                }

                if next_status != last_status_text {
                    last_status_text = next_status.clone();
                    status_item.set_text(&next_status);
                    let _ = tray_icon.set_tooltip(Some(format!(
                        "Ускоритель Пресетер — {next_status}"
                    )));
                }
            }

            while let Ok(event) = menu_rx.try_recv() {
                if event.id == open_id {
                    let url = build_connect_url(port, None, dev_mode);
                    open_url_in_browser(&url);
                } else if event.id == pair_id {
                    let code = rt.block_on(async { state.pairing_code.read().await.clone() });
                    let url = build_connect_url(port, Some(&code), dev_mode);
                    open_url_in_browser(&url);
                } else if event.id == update_id {
                    let existing = available_update.lock().ok().and_then(|g| g.clone());
                    if let Some((_, url)) = existing {
                        open_url_in_browser(&url);
                    } else {
                        let found = rt.block_on(fetch_available_update());
                        if let Some((ver, url)) = found {
                            if let Ok(mut guard) = available_update.lock() {
                                *guard = Some((ver.clone(), url.clone()));
                            }
                            last_update_ver = Some(ver.clone());
                            update_item.set_text(&format!("Доступно обновление v{ver} — скачать"));
                            open_url_in_browser(&url);
                        } else {
                            let url = build_connect_url(port, None, dev_mode);
                            open_url_in_browser(&url);
                        }
                    }
                } else if event.id == autostart_id {
                    let next_val = rt.block_on(async {
                        let mut cfg = state.config.write().await;
                        cfg.settings.autostart = !cfg.settings.autostart;
                        let enabled = cfg.settings.autostart;
                        let _ = set_windows_autostart(enabled);
                        save_config(&cfg);
                        enabled
                    });
                    last_autostart = next_val;
                    autostart_item.set_checked(next_val);
                } else if event.id == quit_id {
                    rt.block_on(async {
                        state.worker.force_kill().await;
                    });
                    PostQuitMessage(0);
                    break;
                }
            }
        }
    }
}

#[cfg(not(windows))]
pub fn run_tray_loop(_state: AppState, _port: u16, _rt: Handle, _dev_mode: bool) {
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
