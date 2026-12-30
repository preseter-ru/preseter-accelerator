#![cfg(windows)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Mutex};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    AlphaBlend, BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreatePen, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse,
    EndPaint, FillRect, GetStockObject, InvalidateRect, LineTo, MoveToEx, RoundRect, SelectObject,
    SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FF_SWISS,
    FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, HBITMAP, HBRUSH, HDC, HFONT, HPEN, NULL_BRUSH, NULL_PEN,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
    FindWindowW, GetClientRect, GetWindowLongPtrW, IsIconic, LoadCursorW, PostMessageW,
    RegisterClassExW, SendMessageW, SetCursor, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, SystemParametersInfoW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HICON,
    IDC_ARROW, IDC_HAND, ICON_BIG, ICON_SMALL, LR_DEFAULTCOLOR, SPI_GETWORKAREA, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_APP,
    WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETICON, WNDCLASSEXW, WS_CAPTION,
    WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

const WM_MOUSELEAVE: u32 = 0x02A3;

pub const WINDOW_CLASS_NAME: PCWSTR = w!("PreseterAcceleratorStatusWindow");
pub const WM_APP_SHOW_WINDOW: u32 = WM_APP + 1;
pub const WM_APP_UPDATE_RESULT: u32 = WM_APP + 2;

const CLIENT_W: i32 = 420;
const CLIENT_H_EXE: i32 = 374;
const CLIENT_H_MSIX: i32 = 330;

fn client_height(is_msix: bool) -> i32 {
    if is_msix {
        CLIENT_H_MSIX
    } else {
        CLIENT_H_EXE
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available { version: String, url: String },
    Error,
    ManagedByStore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowSnapshot {
    pub version: String,
    pub is_msix: bool,
    pub paired: bool,
    pub recently_active: bool,
    pub is_processing: bool,
    pub worker_active: bool,
    pub device_label: String,
    pub mode_label: String,
    pub autostart: bool,
    pub update: UpdateStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    PrimaryAction,
    CheckOrDownloadUpdate,
    ToggleAutostart,
    OpenLogs,
    MinimizeToTray,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitTarget {
    PrimaryBtn,
    UpdateBtn,
    AutostartRow,
    LogsLink,
    TrayBtn,
    QuitBtn,
}

#[derive(Clone, Copy)]
struct Palette {
    bg: COLORREF,
    card: COLORREF,
    card_border: COLORREF,
    divider: COLORREF,
    text_primary: COLORREF,
    text_muted: COLORREF,
    accent: COLORREF,
    accent_hover: COLORREF,
    accent_press: COLORREF,
    accent_text: COLORREF,
    btn_bg: COLORREF,
    btn_hover: COLORREF,
    btn_press: COLORREF,
    btn_border: COLORREF,
    btn_disabled_text: COLORREF,
    status_green: COLORREF,
    status_amber: COLORREF,
    status_accent: COLORREF,
    danger_hover: COLORREF,
    checkbox_border: COLORREF,
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

impl Palette {
    /// Brand Tactile Daylight light theme matching preseter.ru (#F2F3F6 / #FFFFFF / #5B4BFF).
    fn light() -> Self {
        Self {
            bg: rgb(0xF2, 0xF3, 0xF6),
            card: rgb(0xFF, 0xFF, 0xFF),
            card_border: rgb(0xE2, 0xE4, 0xEA),
            divider: rgb(0xEC, 0xEE, 0xF3),
            text_primary: rgb(0x11, 0x13, 0x18),
            text_muted: rgb(0x63, 0x69, 0x78),
            accent: rgb(0x5B, 0x4B, 0xFF),
            accent_hover: rgb(0x4D, 0x3D, 0xF2),
            accent_press: rgb(0x3F, 0x2F, 0xDC),
            accent_text: rgb(0xFF, 0xFF, 0xFF),
            btn_bg: rgb(0xFF, 0xFF, 0xFF),
            btn_hover: rgb(0xF7, 0xF8, 0xFB),
            btn_press: rgb(0xEC, 0xEE, 0xF4),
            btn_border: rgb(0xD7, 0xDA, 0xE3),
            btn_disabled_text: rgb(0x9C, 0xA2, 0xB0),
            status_green: rgb(0x05, 0x96, 0x69),
            status_amber: rgb(0xD9, 0x77, 0x06),
            status_accent: rgb(0x5B, 0x4B, 0xFF),
            danger_hover: rgb(0xDC, 0x26, 0x26),
            checkbox_border: rgb(0xBD, 0xC2, 0xCE),
        }
    }
}

struct LayoutRects {
    primary_btn: RECT,
    update_btn: Option<RECT>,
    autostart_row: RECT,
    logs_link: RECT,
    tray_btn: RECT,
    quit_btn: RECT,
}

struct WindowInner {
    snapshot: WindowSnapshot,
    pending_actions: Arc<Mutex<Vec<WindowAction>>>,
    hover: Option<HitTarget>,
    pressed: Option<HitTarget>,
    tracking_mouse: bool,
    dpi: u32,
    logo_bmp: HBITMAP,
    logo_size: i32,
    icon_big: HICON,
    icon_small: HICON,
}

impl WindowInner {
    fn destroy_gdi_assets(&mut self) {
        unsafe {
            if !self.logo_bmp.is_invalid() {
                let _ = DeleteObject(self.logo_bmp);
                self.logo_bmp = HBITMAP::default();
            }
            if !self.icon_big.is_invalid() {
                let _ = DestroyIcon(self.icon_big);
                self.icon_big = HICON::default();
            }
            if !self.icon_small.is_invalid() {
                let _ = DestroyIcon(self.icon_small);
                self.icon_small = HICON::default();
            }
        }
    }

    fn ensure_logo_bitmap(&mut self, size: i32) {
        if !self.logo_bmp.is_invalid() && self.logo_size == size {
            return;
        }
        unsafe {
            if !self.logo_bmp.is_invalid() {
                let _ = DeleteObject(self.logo_bmp);
                self.logo_bmp = HBITMAP::default();
            }
        }
        self.logo_bmp = create_premultiplied_logo_bitmap(size);
        self.logo_size = size;
    }

    fn push_action(&self, action: WindowAction) {
        if let Ok(mut q) = self.pending_actions.lock() {
            q.push(action);
        }
    }
}

pub struct StatusWindow {
    hwnd: HWND,
    pending_actions: Arc<Mutex<Vec<WindowAction>>>,
}

impl StatusWindow {
    pub fn create(initial: WindowSnapshot, show_initially: bool) -> Option<Self> {
        enable_per_monitor_dpi();

        let pending_actions = Arc::new(Mutex::new(Vec::new()));

        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None).ok()?.into() };

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: WINDOW_CLASS_NAME,
            ..Default::default()
        };
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            let err = unsafe { windows::Win32::Foundation::GetLastError() };
            tracing::warn!("RegisterClassExW returned 0 (err={err:?})");
        }

        let title = to_wide("Ускоритель Пресетер");
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex_style = WS_EX_APPWINDOW;

        let is_msix = initial.is_msix;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: CLIENT_W,
            bottom: client_height(is_msix),
        };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, 96);
        }
        let init_w = rect.right - rect.left;
        let init_h = rect.bottom - rect.top;

        let hwnd = match unsafe {
            CreateWindowExW(
                ex_style,
                WINDOW_CLASS_NAME,
                PCWSTR(title.as_ptr()),
                style,
                0,
                0,
                init_w,
                init_h,
                None,
                None,
                hinstance,
                None,
            )
        } {
            Ok(h) => h,
            Err(err) => {
                tracing::error!("CreateWindowExW failed: {err}");
                return None;
            }
        };

        let dpi = unsafe {
            let d = GetDpiForWindow(hwnd);
            if d == 0 {
                96
            } else {
                d
            }
        };

        let (win_w, win_h) = compute_window_outer_size(dpi, is_msix, style, ex_style);
        let (x, y) = centered_work_area_pos(win_w, win_h);
        unsafe {
            let _ = SetWindowPos(hwnd, None, x, y, win_w, win_h, SWP_NOZORDER | SWP_NOACTIVATE);
        }

        apply_dwm_attributes(hwnd);

        let icon_big = create_brand_hicon(48);
        let icon_small = create_brand_hicon(20);
        unsafe {
            if !icon_big.is_invalid() {
                SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(icon_big.0 as isize));
            }
            if !icon_small.is_invalid() {
                SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(icon_small.0 as isize));
            }
        }

        let inner = Box::new(WindowInner {
            snapshot: initial,
            pending_actions: pending_actions.clone(),
            hover: None,
            pressed: None,
            tracking_mouse: false,
            dpi,
            logo_bmp: HBITMAP::default(),
            logo_size: 0,
            icon_big,
            icon_small,
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(inner) as isize);
        }

        if show_initially {
            show_and_focus_hwnd(hwnd);
        }

        Some(Self {
            hwnd,
            pending_actions,
        })
    }

    pub fn raw_hwnd_isize(&self) -> isize {
        self.hwnd.0 as isize
    }

    pub fn show(&self) {
        show_and_focus_hwnd(self.hwnd);
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        crate::worker_host::trim_host_working_set();
    }

    pub fn update_snapshot(&self, next: WindowSnapshot) {
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut WindowInner;
            if ptr.is_null() {
                return;
            }
            let inner = &mut *ptr;
            if inner.snapshot != next {
                inner.snapshot = next;
                let _ = InvalidateRect(self.hwnd, None, false);
            }
        }
    }

    pub fn drain_actions(&self) -> Vec<WindowAction> {
        if let Ok(mut q) = self.pending_actions.lock() {
            std::mem::take(&mut *q)
        } else {
            Vec::new()
        }
    }

    pub fn destroy(&self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Posts `WM_APP_SHOW_WINDOW` to an already running Preseter Accelerator instance
/// so clicking the Desktop/Start shortcut brings the existing status window to front.
pub fn notify_existing_instance_to_show() -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(WINDOW_CLASS_NAME, PCWSTR::null()) else {
            return false;
        };
        if hwnd.is_invalid() {
            return false;
        }
        let _ = PostMessageW(hwnd, WM_APP_SHOW_WINDOW, WPARAM(0), LPARAM(0));
        true
    }
}

pub fn post_update_result_message(hwnd_raw: isize, from_tray: bool) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    unsafe {
        let _ = PostMessageW(
            hwnd,
            WM_APP_UPDATE_RESULT,
            WPARAM(usize::from(from_tray)),
            LPARAM(0),
        );
    }
}

fn show_and_focus_hwnd(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn enable_per_monitor_dpi() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn compute_window_outer_size(
    dpi: u32,
    is_msix: bool,
    style: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE,
    ex_style: windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE,
) -> (i32, i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: scale_px(CLIENT_W, dpi),
        bottom: scale_px(client_height(is_msix), dpi),
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi);
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn centered_work_area_pos(win_w: i32, win_h: i32) -> (i32, i32) {
    let mut work = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok && work.right > work.left && work.bottom > work.top {
        let x = work.left + ((work.right - work.left) - win_w) / 2;
        let y = work.top + ((work.bottom - work.top) - win_h) / 2;
        (x.max(work.left), y.max(work.top))
    } else {
        (160, 120)
    }
}

fn apply_dwm_attributes(hwnd: HWND) {
    unsafe {
        let dark_val: i32 = 0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&corner) as u32,
        );
    }
}

fn scale_px(logical: i32, dpi: u32) -> i32 {
    ((logical as f32) * (dpi as f32) / 96.0).round() as i32
}

fn compute_layout(dpi: u32, is_msix: bool) -> LayoutRects {
    let s = |v: i32| scale_px(v, dpi);
    let pad = s(18);
    let content_w = s(CLIENT_W - 36);
    let y_shift = if is_msix { -44 } else { 0 };
    let primary_btn = RECT {
        left: pad,
        top: s(212),
        right: pad + content_w,
        bottom: s(250),
    };
    let update_btn = (!is_msix).then(|| RECT {
        left: pad,
        top: s(260),
        right: pad + content_w,
        bottom: s(294),
    });
    let autostart_row = RECT {
        left: pad,
        top: s(304 + y_shift),
        right: pad + content_w,
        bottom: s(328 + y_shift),
    };
    let logs_link = RECT {
        left: pad,
        top: s(341 + y_shift),
        right: pad + s(32),
        bottom: s(363 + y_shift),
    };
    let quit_w = s(58);
    let tray_w = s(64);
    let quit_btn = RECT {
        left: pad + content_w - quit_w,
        top: s(340 + y_shift),
        right: pad + content_w,
        bottom: s(364 + y_shift),
    };
    let tray_btn = RECT {
        left: quit_btn.left - s(6) - tray_w,
        top: s(340 + y_shift),
        right: quit_btn.left - s(6),
        bottom: s(364 + y_shift),
    };
    LayoutRects {
        primary_btn,
        update_btn,
        autostart_row,
        logs_link,
        tray_btn,
        quit_btn,
    }
}

fn pt_in_rect(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

fn hit_test(inner: &WindowInner, x: i32, y: i32) -> Option<HitTarget> {
    let layout = compute_layout(inner.dpi, inner.snapshot.is_msix);
    if pt_in_rect(layout.primary_btn, x, y) {
        return Some(HitTarget::PrimaryBtn);
    }
    if let Some(update_r) = layout.update_btn {
        if pt_in_rect(update_r, x, y) {
            if matches!(inner.snapshot.update, UpdateStatus::Checking) {
                return None;
            }
            return Some(HitTarget::UpdateBtn);
        }
    }
    if pt_in_rect(layout.autostart_row, x, y) {
        return Some(HitTarget::AutostartRow);
    }
    if pt_in_rect(layout.logs_link, x, y) {
        return Some(HitTarget::LogsLink);
    }
    if pt_in_rect(layout.tray_btn, x, y) {
        return Some(HitTarget::TrayBtn);
    }
    if pt_in_rect(layout.quit_btn, x, y) {
        return Some(HitTarget::QuitBtn);
    }
    None
}

fn create_brand_hicon(size: u32) -> HICON {
    const ICON_PNG: &[u8] = include_bytes!("../assets/icon-192.png");
    let Ok(img) = image::load_from_memory(ICON_PNG) else {
        return HICON::default();
    };
    let resized = img.resize_exact(size, size, image::imageops::FilterType::Lanczos3);
    let mut png_bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut png_bytes);
    if resized.write_to(&mut cursor, image::ImageFormat::Png).is_err() {
        return HICON::default();
    }
    unsafe {
        CreateIconFromResourceEx(
            &png_bytes,
            true,
            0x0003_0000,
            size as i32,
            size as i32,
            LR_DEFAULTCOLOR,
        )
        .unwrap_or_default()
    }
}

fn create_premultiplied_logo_bitmap(size: i32) -> HBITMAP {
    const ICON_PNG: &[u8] = include_bytes!("../assets/icon-192.png");
    let Ok(img) = image::load_from_memory(ICON_PNG) else {
        return HBITMAP::default();
    };
    let rgba = img
        .resize_exact(
            size as u32,
            size as u32,
            image::imageops::FilterType::Lanczos3,
        )
        .to_rgba8();

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbmp = unsafe {
        CreateDIBSection(
            HDC::default(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        )
    };
    let Ok(hbmp) = hbmp else {
        return HBITMAP::default();
    };
    if bits_ptr.is_null() {
        unsafe {
            let _ = DeleteObject(hbmp);
        }
        return HBITMAP::default();
    }

    let pixel_count = (size as usize) * (size as usize);
    let dst = unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u8, pixel_count * 4) };
    let src = rgba.as_raw();
    for i in 0..pixel_count {
        let r = src[i * 4] as u32;
        let g = src[i * 4 + 1] as u32;
        let b = src[i * 4 + 2] as u32;
        let a = src[i * 4 + 3] as u32;
        // Premultiplied BGRA for AlphaBlend(AC_SRC_ALPHA)
        dst[i * 4] = ((b * a + 127) / 255) as u8;
        dst[i * 4 + 1] = ((g * a + 127) / 255) as u8;
        dst[i * 4 + 2] = ((r * a + 127) / 255) as u8;
        dst[i * 4 + 3] = a as u8;
    }

    hbmp
}

unsafe fn make_font(dpi: u32, px_logical: i32, weight: i32) -> HFONT {
    let height = -scale_px(px_logical, dpi);
    let face = to_wide("Segoe UI");
    let mut face_buf = [0u16; 32];
    let n = face.len().min(32);
    face_buf[..n].copy_from_slice(&face[..n]);
    CreateFontW(
        height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        0,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 as u32) | (FF_SWISS.0 as u32),
        PCWSTR(face_buf.as_ptr()),
    )
}

unsafe fn draw_round_box(
    hdc: HDC,
    r: RECT,
    radius: i32,
    fill: Option<COLORREF>,
    border: Option<COLORREF>,
) {
    let brush: HBRUSH = match fill {
        Some(c) => CreateSolidBrush(c),
        None => HBRUSH(GetStockObject(NULL_BRUSH).0),
    };
    let pen: HPEN = match border {
        Some(c) => CreatePen(PS_SOLID, 1, c),
        None => HPEN(GetStockObject(NULL_PEN).0),
    };
    let old_brush = SelectObject(hdc, brush);
    let old_pen = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    if fill.is_some() {
        let _ = DeleteObject(brush);
    }
    if border.is_some() {
        let _ = DeleteObject(pen);
    }
}

unsafe fn draw_line(hdc: HDC, x1: i32, y1: i32, x2: i32, y2: i32, color: COLORREF, width: i32) {
    let pen = CreatePen(PS_SOLID, width, color);
    let old_pen = SelectObject(hdc, pen);
    let _ = MoveToEx(hdc, x1, y1, None);
    let _ = LineTo(hdc, x2, y2);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(pen);
}

unsafe fn draw_text_line(
    hdc: HDC,
    text: &str,
    mut rect: RECT,
    font: HFONT,
    color: COLORREF,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let old_font = SelectObject(hdc, font);
    SetTextColor(hdc, color);
    let mut wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
    let _ = DrawTextW(hdc, &mut wide, &mut rect, flags | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(hdc, old_font);
}

unsafe fn paint_window(hwnd: HWND, inner: &mut WindowInner) {
    let mut ps = PAINTSTRUCT::default();
    let hdc_win = BeginPaint(hwnd, &mut ps);
    if hdc_win.is_invalid() {
        return;
    }

    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let w = (client.right - client.left).max(1);
    let h = (client.bottom - client.top).max(1);

    let mem_dc = CreateCompatibleDC(hdc_win);
    let mem_bmp = CreateCompatibleBitmap(hdc_win, w, h);
    let old_bmp = SelectObject(mem_dc, mem_bmp);

    let dpi = inner.dpi;
    let s = |v: i32| scale_px(v, dpi);
    let logo_px = s(36);
    inner.ensure_logo_bitmap(logo_px);

    let pal = Palette::light();
    let snap = &inner.snapshot;
    let layout = compute_layout(dpi, snap.is_msix);

    SetBkMode(mem_dc, TRANSPARENT);

    // 1. Background
    let bg_brush = CreateSolidBrush(pal.bg);
    FillRect(mem_dc, &client, bg_brush);
    let _ = DeleteObject(bg_brush);

    // Fonts
    let font_title = make_font(dpi, 16, FW_SEMIBOLD.0 as i32);
    let font_sub = make_font(dpi, 12, FW_NORMAL.0 as i32);
    let font_status = make_font(dpi, 14, FW_SEMIBOLD.0 as i32);
    let font_row_lbl = make_font(dpi, 12, FW_NORMAL.0 as i32);
    let font_row_val = make_font(dpi, 12, FW_MEDIUM.0 as i32);
    let font_btn_primary = make_font(dpi, 13, FW_SEMIBOLD.0 as i32);
    let font_btn_sec = make_font(dpi, 12, FW_MEDIUM.0 as i32);
    let font_small = make_font(dpi, 11, FW_NORMAL.0 as i32);

    let pad = s(18);
    let content_w = s(CLIENT_W - 36);

    // 2. Header with official brand mark
    if !inner.logo_bmp.is_invalid() {
        let logo_dc = CreateCompatibleDC(mem_dc);
        let prev = SelectObject(logo_dc, inner.logo_bmp);
        let bf = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = AlphaBlend(
            mem_dc,
            pad,
            s(19),
            logo_px,
            logo_px,
            logo_dc,
            0,
            0,
            logo_px,
            logo_px,
            bf,
        );
        SelectObject(logo_dc, prev);
        let _ = DeleteDC(logo_dc);
    }

    draw_text_line(
        mem_dc,
        "Ускоритель Пресетер",
        RECT {
            left: pad + logo_px + s(12),
            top: s(17),
            right: pad + content_w,
            bottom: s(37),
        },
        font_title,
        pal.text_primary,
        DT_LEFT | DT_VCENTER,
    );

    let subtitle = if snap.is_msix {
        format!("v{} · Microsoft Store", snap.version)
    } else {
        format!("v{} · Локальный движок ИИ", snap.version)
    };
    draw_text_line(
        mem_dc,
        &subtitle,
        RECT {
            left: pad + logo_px + s(12),
            top: s(38),
            right: pad + content_w,
            bottom: s(55),
        },
        font_sub,
        pal.text_muted,
        DT_LEFT | DT_VCENTER,
    );

    // 3. Status & Hardware Card
    let card_r = RECT {
        left: pad,
        top: s(68),
        right: pad + content_w,
        bottom: s(200),
    };
    draw_round_box(mem_dc, card_r, s(12), Some(pal.card), Some(pal.card_border));

    let (status_color, status_text) = if snap.is_processing {
        (pal.status_accent, "Идёт обработка фото…")
    } else if snap.paired && snap.recently_active {
        (pal.status_green, "Подключён к preseter.ru")
    } else if snap.paired {
        (pal.status_green, "Готов к работе · привязан")
    } else {
        (pal.status_amber, "Ожидает подключения к Пресетер")
    };

    let dot_size = s(10);
    let dot_x = pad + s(14);
    let dot_y = s(86);
    {
        let dot_brush = CreateSolidBrush(status_color);
        let null_pen = HPEN(GetStockObject(NULL_PEN).0);
        let ob = SelectObject(mem_dc, dot_brush);
        let op = SelectObject(mem_dc, null_pen);
        let _ = Ellipse(mem_dc, dot_x, dot_y, dot_x + dot_size + 1, dot_y + dot_size + 1);
        SelectObject(mem_dc, ob);
        SelectObject(mem_dc, op);
        let _ = DeleteObject(dot_brush);
    }

    draw_text_line(
        mem_dc,
        status_text,
        RECT {
            left: dot_x + dot_size + s(9),
            top: s(78),
            right: card_r.right - s(14),
            bottom: s(103),
        },
        font_status,
        pal.text_primary,
        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
    );

    draw_line(
        mem_dc,
        card_r.left + s(14),
        s(110),
        card_r.right - s(14),
        s(110),
        pal.divider,
        1,
    );

    // Info rows inside card
    let row_left = card_r.left + s(14);
    let val_left = card_r.left + s(112);
    let row_right = card_r.right - s(14);

    let (upd_text, upd_color) = match &snap.update {
        UpdateStatus::Idle => (format!("Версия {}", snap.version), pal.text_primary),
        UpdateStatus::Checking => ("Проверяем…".to_string(), pal.text_muted),
        UpdateStatus::UpToDate => (
            format!("Актуальная версия (v{})", snap.version),
            pal.status_green,
        ),
        UpdateStatus::Available { version, .. } => {
            (format!("Доступно обновление v{version}"), pal.status_accent)
        }
        UpdateStatus::Error => ("Не удалось проверить".to_string(), pal.status_amber),
        UpdateStatus::ManagedByStore => ("Через Microsoft Store".to_string(), pal.text_muted),
    };

    let rows: [(&str, &str, COLORREF); 3] = [
        ("Устройство", &snap.device_label, pal.text_primary),
        ("Режим", &snap.mode_label, pal.text_primary),
        ("Обновления", &upd_text, upd_color),
    ];

    for (idx, (label, val, val_col)) in rows.iter().enumerate() {
        let top = s(118 + (idx as i32) * 25);
        let bottom = top + s(22);
        draw_text_line(
            mem_dc,
            label,
            RECT {
                left: row_left,
                top,
                right: val_left - s(6),
                bottom,
            },
            font_row_lbl,
            pal.text_muted,
            DT_LEFT | DT_VCENTER,
        );
        draw_text_line(
            mem_dc,
            val,
            RECT {
                left: val_left,
                top,
                right: row_right,
                bottom,
            },
            font_row_val,
            *val_col,
            DT_RIGHT | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

    // 4. Primary CTA button
    let primary_fill = if inner.pressed == Some(HitTarget::PrimaryBtn) {
        pal.accent_press
    } else if inner.hover == Some(HitTarget::PrimaryBtn) {
        pal.accent_hover
    } else {
        pal.accent
    };
    draw_round_box(mem_dc, layout.primary_btn, s(10), Some(primary_fill), None);
    let primary_label = if snap.paired {
        "Открыть Пресетер"
    } else {
        "Подключить Пресетер"
    };
    draw_text_line(
        mem_dc,
        primary_label,
        layout.primary_btn,
        font_btn_primary,
        pal.accent_text,
        DT_CENTER | DT_VCENTER,
    );

    // 5. Secondary full-width update button (hidden in MSIX where Microsoft Store delivers updates)
    if let Some(update_r) = layout.update_btn {
        let upd_disabled = matches!(snap.update, UpdateStatus::Checking);
        let upd_ready = matches!(snap.update, UpdateStatus::Available { .. });
        let upd_fill = if upd_disabled {
            pal.btn_bg
        } else if inner.pressed == Some(HitTarget::UpdateBtn) {
            pal.btn_press
        } else if inner.hover == Some(HitTarget::UpdateBtn) {
            pal.btn_hover
        } else {
            pal.btn_bg
        };
        let upd_border = if upd_ready {
            pal.accent
        } else {
            pal.btn_border
        };
        draw_round_box(mem_dc, update_r, s(10), Some(upd_fill), Some(upd_border));

        let upd_label = match &snap.update {
            UpdateStatus::Checking => "Проверяем обновления…".to_string(),
            UpdateStatus::Available { version, .. } => format!("Скачать обновление v{version}"),
            _ => "Проверить обновления".to_string(),
        };
        let upd_text_color = if upd_disabled {
            pal.btn_disabled_text
        } else if upd_ready {
            pal.status_accent
        } else {
            pal.text_primary
        };
        draw_text_line(
            mem_dc,
            &upd_label,
            update_r,
            font_btn_sec,
            upd_text_color,
            DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

    // 6. Autostart toggle row
    let cb_size = s(16);
    let cb_y = layout.autostart_row.top + (layout.autostart_row.bottom - layout.autostart_row.top - cb_size) / 2;
    let cb_r = RECT {
        left: layout.autostart_row.left,
        top: cb_y,
        right: layout.autostart_row.left + cb_size,
        bottom: cb_y + cb_size,
    };
    if snap.is_msix {
        draw_round_box(mem_dc, cb_r, s(4), Some(pal.btn_bg), Some(pal.checkbox_border));
        draw_text_line(
            mem_dc,
            "Автозапуск (Параметры Windows)",
            RECT {
                left: cb_r.right + s(9),
                top: layout.autostart_row.top,
                right: layout.autostart_row.right,
                bottom: layout.autostart_row.bottom,
            },
            font_row_val,
            if inner.hover == Some(HitTarget::AutostartRow) {
                pal.status_accent
            } else {
                pal.text_primary
            },
            DT_LEFT | DT_VCENTER,
        );
    } else {
        if snap.autostart {
            draw_round_box(mem_dc, cb_r, s(4), Some(pal.accent), None);
            // Crisp checkmark
            let check_pen = CreatePen(PS_SOLID, s(2).max(1), pal.accent_text);
            let old_pen = SelectObject(mem_dc, check_pen);
            let _ = MoveToEx(mem_dc, cb_r.left + s(4), cb_r.top + s(8), None);
            let _ = LineTo(mem_dc, cb_r.left + s(7), cb_r.top + s(11));
            let _ = LineTo(mem_dc, cb_r.left + s(12), cb_r.top + s(5));
            SelectObject(mem_dc, old_pen);
            let _ = DeleteObject(check_pen);
        } else {
            let cb_border = if inner.hover == Some(HitTarget::AutostartRow) {
                pal.accent
            } else {
                pal.checkbox_border
            };
            draw_round_box(mem_dc, cb_r, s(4), Some(pal.card), Some(cb_border));
        }

        draw_text_line(
            mem_dc,
            "Запускать вместе с Windows",
            RECT {
                left: cb_r.right + s(9),
                top: layout.autostart_row.top,
                right: layout.autostart_row.right,
                bottom: layout.autostart_row.bottom,
            },
            font_row_val,
            pal.text_primary,
            DT_LEFT | DT_VCENTER,
        );
    }

    // 7. Footer separator & actions
    let footer_div_y = if snap.is_msix { s(290) } else { s(334) };
    draw_line(mem_dc, pad, footer_div_y, pad + content_w, footer_div_y, pal.divider, 1);

    let logs_col = if inner.hover == Some(HitTarget::LogsLink) {
        pal.status_accent
    } else {
        pal.text_muted
    };
    draw_text_line(mem_dc, "Логи", layout.logs_link, font_small, logs_col, DT_LEFT | DT_VCENTER);
    draw_text_line(
        mem_dc,
        "· Крестик сворачивает в трей",
        RECT {
            left: layout.logs_link.right,
            top: layout.logs_link.top,
            right: layout.tray_btn.left - s(6),
            bottom: layout.logs_link.bottom,
        },
        font_small,
        pal.text_muted,
        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
    );

    // Compact ghost buttons: "В трей" and "Выход"
    if inner.hover == Some(HitTarget::TrayBtn) || inner.pressed == Some(HitTarget::TrayBtn) {
        let bg = if inner.pressed == Some(HitTarget::TrayBtn) {
            pal.btn_press
        } else {
            pal.btn_hover
        };
        draw_round_box(mem_dc, layout.tray_btn, s(7), Some(bg), Some(pal.btn_border));
    }
    draw_text_line(
        mem_dc,
        "В трей",
        layout.tray_btn,
        font_btn_sec,
        pal.text_primary,
        DT_CENTER | DT_VCENTER,
    );

    if inner.hover == Some(HitTarget::QuitBtn) || inner.pressed == Some(HitTarget::QuitBtn) {
        let bg = if inner.pressed == Some(HitTarget::QuitBtn) {
            pal.btn_press
        } else {
            pal.btn_hover
        };
        draw_round_box(mem_dc, layout.quit_btn, s(7), Some(bg), Some(pal.btn_border));
    }
    let quit_col = if inner.hover == Some(HitTarget::QuitBtn) || inner.pressed == Some(HitTarget::QuitBtn) {
        pal.danger_hover
    } else {
        pal.text_muted
    };
    draw_text_line(
        mem_dc,
        "Выход",
        layout.quit_btn,
        font_btn_sec,
        quit_col,
        DT_CENTER | DT_VCENTER,
    );

    // Blit offscreen buffer to window
    let _ = BitBlt(hdc_win, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);

    // Clean up GDI resources
    let _ = DeleteObject(font_title);
    let _ = DeleteObject(font_sub);
    let _ = DeleteObject(font_status);
    let _ = DeleteObject(font_row_lbl);
    let _ = DeleteObject(font_row_val);
    let _ = DeleteObject(font_btn_primary);
    let _ = DeleteObject(font_btn_sec);
    let _ = DeleteObject(font_small);
    SelectObject(mem_dc, old_bmp);
    let _ = DeleteObject(mem_bmp);
    let _ = DeleteDC(mem_dc);

    let _ = EndPaint(hwnd, &ps);
}

fn mouse_xy(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as u32;
    let x = (raw & 0xFFFF) as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowInner;

    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_CLOSE => {
            // Standard background-agent UX: X hides to system tray instead of exiting
            let _ = ShowWindow(hwnd, SW_HIDE);
            crate::worker_host::trim_host_working_set();
            return LRESULT(0);
        }
        WM_APP_SHOW_WINDOW => {
            show_and_focus_hwnd(hwnd);
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            // Escape hides the status window back to tray
            if wparam.0 == 0x1B {
                let _ = ShowWindow(hwnd, SW_HIDE);
                crate::worker_host::trim_host_working_set();
                return LRESULT(0);
            }
        }
        WM_DPICHANGED => {
            if !ptr.is_null() {
                let inner = &mut *ptr;
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if new_dpi >= 72 {
                    inner.dpi = new_dpi;
                    let suggested = *(lparam.0 as *const RECT);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            if !ptr.is_null() {
                let inner = &*ptr;
                if (lparam.0 & 0xFFFF) == 1 {
                    let cursor_id = if inner.hover.is_some() {
                        IDC_HAND
                    } else {
                        IDC_ARROW
                    };
                    if let Ok(cur) = LoadCursorW(None, cursor_id) {
                        SetCursor(cur);
                        return LRESULT(1);
                    }
                }
            }
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let inner = &mut *ptr;
                if !inner.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    inner.tracking_mouse = true;
                }
                let (x, y) = mouse_xy(lparam);
                let next_hover = hit_test(inner, x, y);
                if inner.hover != next_hover {
                    inner.hover = next_hover;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            if !ptr.is_null() {
                let inner = &mut *ptr;
                inner.tracking_mouse = false;
                if inner.hover.is_some() || inner.pressed.is_some() {
                    inner.hover = None;
                    inner.pressed = None;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let inner = &mut *ptr;
                let (x, y) = mouse_xy(lparam);
                let target = hit_test(inner, x, y);
                if inner.pressed != target {
                    inner.pressed = target;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            if !ptr.is_null() {
                let inner = &mut *ptr;
                let (x, y) = mouse_xy(lparam);
                let target = hit_test(inner, x, y);
                let was_pressed = inner.pressed.take();
                let _ = InvalidateRect(hwnd, None, false);
                if was_pressed.is_some() && was_pressed == target {
                    match target.unwrap() {
                        HitTarget::PrimaryBtn => inner.push_action(WindowAction::PrimaryAction),
                        HitTarget::UpdateBtn => inner.push_action(WindowAction::CheckOrDownloadUpdate),
                        HitTarget::AutostartRow => inner.push_action(WindowAction::ToggleAutostart),
                        HitTarget::LogsLink => inner.push_action(WindowAction::OpenLogs),
                        HitTarget::TrayBtn => inner.push_action(WindowAction::MinimizeToTray),
                        HitTarget::QuitBtn => inner.push_action(WindowAction::Quit),
                    }
                }
            }
            return LRESULT(0);
        }
        WM_PAINT => {
            if !ptr.is_null() {
                let inner = &mut *ptr;
                paint_window(hwnd, inner);
                return LRESULT(0);
            }
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                let inner = &mut *ptr;
                inner.destroy_gdi_assets();
            }
        }
        WM_NCDESTROY => {
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = Box::from_raw(ptr);
            }
        }
        _ => {}
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}
