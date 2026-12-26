use crate::protocol::GpuInfo;
use sha2::{Digest, Sha256};
use sysinfo::System;

pub struct HostHardwareInfo {
    pub os: String,
    pub arch: String,
    pub cpu_model: String,
    pub cpu_cores: usize,
    pub total_ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub preferred_gpu_index: u32,
    pub available_providers: Vec<String>,
    pub hardware_fingerprint: String,
}

/// Picks the best GPU adapter index (exact DXGI ordinal) for DirectML:
/// prefers discrete GPUs (non-integrated, >512 MB dedicated VRAM) with the highest VRAM,
/// falling back to the GPU with the most dedicated/shared memory.
pub fn pick_preferred_gpu_index(gpus: &[GpuInfo]) -> u32 {
    gpus.iter()
        .max_by_key(|g| {
            let is_discrete = !g.is_integrated.unwrap_or(false) && g.vram_mb > 512;
            (
                is_discrete as u8,
                g.vram_mb,
                g.shared_vram_mb.unwrap_or(0),
            )
        })
        .map(|g| g.index)
        .unwrap_or(0)
}

fn compute_hardware_fingerprint(
    cpu_model: &str,
    total_ram_mb: u64,
    gpus: &[GpuInfo],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(cpu_model.trim().to_ascii_lowercase().as_bytes());
    hasher.update(b"|");
    // Bucket RAM to nearest GB so minor BIOS reporting drift does not invalidate calibration
    hasher.update((total_ram_mb / 1024).to_string().as_bytes());
    for g in gpus {
        hasher.update(b"|");
        hasher.update(g.name.trim().to_ascii_lowercase().as_bytes());
        hasher.update(b":");
        hasher.update(g.vendor.as_deref().unwrap_or("").as_bytes());
        hasher.update(b":");
        hasher.update((g.vram_mb / 256).to_string().as_bytes());
    }
    let hex_digest = hex::encode(hasher.finalize());
    hex_digest[..16].to_string()
}

pub fn probe_hardware() -> HostHardwareInfo {
    let mut sys = System::new();
    sys.refresh_cpu_list(sysinfo::CpuRefreshKind::everything());
    sys.refresh_memory();

    let cpu_model = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown CPU".to_string());
    let cpu_cores = sys.cpus().len().max(1);
    let total_ram_mb = sys.total_memory() / (1024 * 1024);

    let gpus = enumerate_gpus();
    let preferred_gpu_index = pick_preferred_gpu_index(&gpus);

    let mut available_providers = Vec::new();
    #[cfg(target_os = "windows")]
    {
        if !gpus.is_empty() {
            available_providers.push("directml".to_string());
        }
    }
    #[cfg(target_os = "macos")]
    {
        available_providers.push("coreml".to_string());
    }
    available_providers.push("cpu".to_string());

    let hardware_fingerprint = compute_hardware_fingerprint(&cpu_model, total_ram_mb, &gpus);

    HostHardwareInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpu_model,
        cpu_cores,
        total_ram_mb,
        gpus,
        preferred_gpu_index,
        available_providers,
        hardware_fingerprint,
    }
}

#[cfg(target_os = "windows")]
fn enumerate_gpus() -> Vec<GpuInfo> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
    };

    let mut result = Vec::new();
    let factory: IDXGIFactory1 = match unsafe { CreateDXGIFactory1() } {
        Ok(f) => f,
        Err(_) => return result,
    };

    let mut idx: u32 = 0;
    loop {
        let adapter = match unsafe { factory.EnumAdapters1(idx) } {
            Ok(a) => a,
            Err(_) => break,
        };
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            let is_software = (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
            if !is_software {
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end])
                    .trim()
                    .to_string();
                let vram_mb = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
                let shared_vram_mb = (desc.SharedSystemMemory as u64) / (1024 * 1024);
                let is_integrated = vram_mb <= 512 && shared_vram_mb > vram_mb;
                let vendor = match desc.VendorId {
                    0x10DE => Some("NVIDIA".to_string()),
                    0x1002 => Some("AMD".to_string()),
                    0x8086 => Some("Intel".to_string()),
                    _ => None,
                };
                if !name.is_empty() {
                    result.push(GpuInfo {
                        // Exact DXGI adapter ordinal so DirectML device_id always targets this GPU
                        index: idx,
                        name,
                        vram_mb,
                        shared_vram_mb: if shared_vram_mb > 0 { Some(shared_vram_mb) } else { None },
                        is_integrated: Some(is_integrated),
                        vendor,
                    });
                }
            }
        }
        idx += 1;
    }

    result
}

#[cfg(not(target_os = "windows"))]
fn enumerate_gpus() -> Vec<GpuInfo> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_discrete_gpu_on_dual_gpu_laptop() {
        let gpus = vec![
            GpuInfo {
                index: 0,
                name: "Intel(R) UHD Graphics".into(),
                vram_mb: 128,
                shared_vram_mb: Some(8000),
                is_integrated: Some(true),
                vendor: Some("Intel".into()),
            },
            GpuInfo {
                index: 1,
                name: "NVIDIA GeForce RTX 4060 Laptop GPU".into(),
                vram_mb: 8192,
                shared_vram_mb: Some(8000),
                is_integrated: Some(false),
                vendor: Some("NVIDIA".into()),
            },
        ];
        assert_eq!(pick_preferred_gpu_index(&gpus), 1);
    }

    #[test]
    fn falls_back_to_igpu_when_only_integrated_present() {
        let gpus = vec![GpuInfo {
            index: 0,
            name: "Intel(R) UHD Graphics 730".into(),
            vram_mb: 128,
            shared_vram_mb: Some(8192),
            is_integrated: Some(true),
            vendor: Some("Intel".into()),
        }];
        assert_eq!(pick_preferred_gpu_index(&gpus), 0);
    }

    #[test]
    fn hardware_fingerprint_stable_across_small_ram_jitter() {
        let gpus = vec![GpuInfo {
            index: 0,
            name: "NVIDIA GeForce RTX 3060".into(),
            vram_mb: 12113,
            shared_vram_mb: None,
            is_integrated: Some(false),
            vendor: Some("NVIDIA".into()),
        }];
        let fp1 = compute_hardware_fingerprint("AMD Ryzen 5 7500F", 32768, &gpus);
        let fp2 = compute_hardware_fingerprint("  amd ryzen 5 7500f  ", 32900, &gpus);
        assert_eq!(fp1, fp2);
        assert_eq!(fp1.len(), 16);
    }
}
