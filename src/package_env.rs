use std::path::PathBuf;
use std::sync::OnceLock;

static PACKAGED_MSIX: OnceLock<bool> = OnceLock::new();

/// Detects whether the current process is running inside a Windows MSIX / AppX package
/// (e.g. installed from Microsoft Store) using `GetCurrentPackageFullName` dynamically.
///
/// Inside an MSIX package:
/// - Updates are delivered automatically by Microsoft Store (no external `.exe` updater).
/// - Autostart is managed by Windows `StartupTask` (`AppxManifest.xml`), not `HKCU\Run`.
pub fn is_packaged_msix() -> bool {
    *PACKAGED_MSIX.get_or_init(detect_packaged_msix)
}

/// Returns `true` if this MSIX-packaged instance was launched automatically by Windows `StartupTask`.
/// On unpackaged `.exe` builds always returns `false` (those use `--autostart`).
pub fn is_msix_startup_activation() -> bool {
    if !is_packaged_msix() {
        return false;
    }
    detect_msix_startup_activation()
}

/// Returns the real physical `LocalCache` folder path for MSIX packages so both our child worker
/// and external Explorer ("Логи") can access config/models/logs without virtualization mismatch.
pub fn msix_local_cache_dir() -> Option<PathBuf> {
    if !is_packaged_msix() {
        return None;
    }
    detect_msix_local_cache_dir()
}

#[cfg(windows)]
fn detect_packaged_msix() -> bool {
    use windows::core::s;
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

    type GetCurrentPackageFullNameFn = unsafe extern "system" fn(*mut u32, *mut u16) -> i32;

    unsafe {
        let Ok(kernel32) = GetModuleHandleA(s!("kernel32.dll")) else {
            return false;
        };
        let Some(proc_addr) = GetProcAddress(kernel32, s!("GetCurrentPackageFullName")) else {
            return false;
        };
        let func: GetCurrentPackageFullNameFn = std::mem::transmute(proc_addr);
        let mut len: u32 = 0;
        let rc = func(&mut len, std::ptr::null_mut());
        rc == ERROR_INSUFFICIENT_BUFFER.0 as i32 || rc == ERROR_SUCCESS.0 as i32
    }
}

#[cfg(not(windows))]
fn detect_packaged_msix() -> bool {
    false
}

#[cfg(windows)]
fn detect_msix_startup_activation() -> bool {
    use windows::ApplicationModel::Activation::ActivationKind;
    use windows::ApplicationModel::AppInstance;

    AppInstance::GetActivatedEventArgs()
        .and_then(|args| args.Kind())
        .map(|kind| kind == ActivationKind::StartupTask)
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn detect_msix_startup_activation() -> bool {
    false
}

#[cfg(windows)]
fn detect_msix_local_cache_dir() -> Option<PathBuf> {
    use windows::Storage::ApplicationData;

    let path = ApplicationData::Current()
        .ok()?
        .LocalCacheFolder()
        .ok()?
        .Path()
        .ok()?
        .to_string_lossy();
    if path.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(path))
}

#[cfg(not(windows))]
fn detect_msix_local_cache_dir() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpackaged_test_runner_is_not_msix() {
        assert!(!is_packaged_msix());
        assert!(!is_msix_startup_activation());
        assert!(msix_local_cache_dir().is_none());
    }
}
