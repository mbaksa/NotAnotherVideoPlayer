//! The GPUs a video can be decoded on, and the hardware decoding interfaces
//! each offers, for the user's choice (Preferences → Video). Linux lists
//! its DRM render nodes, Windows its DXGI adapters; macOS has VideoToolbox,
//! which picks the GPU itself.

use super::av::ff;
use serde::{Deserialize, Serialize};

/// Where thumbnails (playlist pictures, filmstrips) are decoded. A GPU of
/// their own lets one card play while another makes thumbnails.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThumbnailDecoding {
    /// Where playback decodes.
    #[default]
    Playback,
    /// Always on the CPU.
    Software,
    /// On this GPU ([`Gpu::id`]), with its best interface.
    Gpu(String),
}

/// A hardware decoding interface (an FFmpeg device type).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HwApi {
    Vaapi,
    Cuda,
    Vdpau,
    D3d11va,
    Dxva2,
    VideoToolbox,
}

impl HwApi {
    pub fn label(self) -> &'static str {
        match self {
            Self::Vaapi => "VA-API",
            Self::Cuda => "NVDEC (CUDA)",
            Self::Vdpau => "VDPAU",
            Self::D3d11va => "Direct3D 11",
            Self::Dxva2 => "DXVA2",
            Self::VideoToolbox => "VideoToolbox",
        }
    }

    pub(crate) fn device_type(self) -> ff::AVHWDeviceType {
        use ff::AVHWDeviceType::*;
        match self {
            Self::Vaapi => AV_HWDEVICE_TYPE_VAAPI,
            Self::Cuda => AV_HWDEVICE_TYPE_CUDA,
            Self::Vdpau => AV_HWDEVICE_TYPE_VDPAU,
            Self::D3d11va => AV_HWDEVICE_TYPE_D3D11VA,
            Self::Dxva2 => AV_HWDEVICE_TYPE_DXVA2,
            Self::VideoToolbox => AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
        }
    }

    pub(crate) fn of(ty: ff::AVHWDeviceType) -> Option<Self> {
        Self::platform().iter().copied().find(|api| api.device_type() == ty)
    }

    /// This platform's interfaces, in the order tried when none is chosen
    /// (Linux puts NVDEC first on NVIDIA, see `decoder::hw_device_types`).
    pub fn platform() -> &'static [HwApi] {
        #[cfg(target_os = "linux")]
        {
            &[Self::Vaapi, Self::Cuda, Self::Vdpau]
        }
        #[cfg(target_os = "windows")]
        {
            &[Self::D3d11va, Self::Dxva2, Self::Cuda]
        }
        #[cfg(target_os = "macos")]
        {
            &[Self::VideoToolbox]
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
        {
            &[]
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Apple,
    Other(u32),
}

// macOS lists no GPUs (VideoToolbox picks its own).
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
impl Vendor {
    fn of(id: u32) -> Self {
        match id {
            0x10de => Self::Nvidia,
            0x1002 | 0x1022 => Self::Amd,
            0x8086 => Self::Intel,
            0x106b => Self::Apple,
            other => Self::Other(other),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Nvidia => "NVIDIA",
            Self::Amd => "AMD",
            Self::Intel => "Intel",
            Self::Apple => "Apple",
            Self::Other(_) => "GPU",
        }
    }
}

/// A GPU, and how each interface opens it.
#[derive(Clone, Debug, PartialEq)]
pub struct Gpu {
    /// Stays the same across restarts (what the settings keep): the PCI
    /// address on Linux, vendor:device and position among the same on Windows.
    pub id: String,
    pub name: String,
    pub vendor: Vendor,
    /// The interfaces it can be opened with, and FFmpeg's device string for each.
    pub devices: Vec<(HwApi, String)>,
}

impl Gpu {
    pub fn device(&self, api: HwApi) -> Option<&str> {
        self.devices.iter().find(|(a, _)| *a == api).map(|(_, d)| d.as_str())
    }

    /// The interface to decode on this GPU with when none is chosen: NVDEC
    /// on NVIDIA under Linux (its VA-API goes through a wrapper without a
    /// scaler), otherwise the platform's first.
    pub fn preferred_api(&self) -> Option<HwApi> {
        if cfg!(target_os = "linux") && self.vendor == Vendor::Nvidia && self.device(HwApi::Cuda).is_some() {
            return Some(HwApi::Cuda);
        }
        HwApi::platform().iter().copied().find(|a| self.device(*a).is_some())
    }
}

/// The GPUs there are, read once.
pub fn list() -> &'static [Gpu] {
    static GPUS: std::sync::OnceLock<Vec<Gpu>> = std::sync::OnceLock::new();
    GPUS.get_or_init(|| {
        let gpus = read();
        for gpu in &gpus {
            log::debug!("gpu {}: {} {:?}", gpu.id, gpu.name, gpu.devices);
        }
        gpus
    })
}

#[cfg(target_os = "linux")]
fn read() -> Vec<Gpu> {
    use std::path::Path;
    let hex = |path: &Path| {
        std::fs::read_to_string(path).ok().and_then(|v| u32::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok())
    };
    let mut nodes: Vec<(String, String, u32, u32, String)> = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else { return Vec::new() };
    for entry in entries.flatten() {
        let node = entry.file_name().to_string_lossy().into_owned();
        if !node.starts_with("renderD") {
            continue;
        }
        let device = entry.path().join("device");
        let (Some(vendor), Some(id)) = (hex(&device.join("vendor")), hex(&device.join("device"))) else { continue };
        let slot = std::fs::canonicalize(&device)
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| node.clone());
        let driver = std::fs::read_link(device.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        nodes.push((slot, node, vendor, id, driver));
    }
    // PCI order: CUDA counts NVIDIA GPUs in it too (`CUDA_DEVICE_ORDER`,
    // set in `main::gpu_env`).
    nodes.sort();
    let mut cuda = 0;
    nodes
        .into_iter()
        .map(|(slot, node, vendor_id, id, driver)| {
            let vendor = Vendor::of(vendor_id);
            let mut devices = vec![(HwApi::Vaapi, format!("/dev/dri/{node}"))];
            if vendor == Vendor::Nvidia && driver == "nvidia" {
                devices.push((HwApi::Cuda, cuda.to_string()));
                cuda += 1;
            }
            let name = pci_name(vendor_id, id).unwrap_or_else(|| format!("{} GPU ({driver})", vendor.name()));
            Gpu { id: slot, name, vendor, devices }
        })
        .collect()
}

/// The GPU's name from the PCI ID database, if it is installed.
#[cfg(target_os = "linux")]
fn pci_name(vendor: u32, device: u32) -> Option<String> {
    let text = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids", "/run/host/usr/share/hwdata/pci.ids"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())?;
    let (vendor_hex, device_hex) = (format!("{vendor:04x}"), format!("{device:04x}"));
    let mut vendor_name = None;
    for line in text.lines() {
        if let Some(name) = vendor_name {
            if !line.starts_with('\t') && !line.starts_with('#') && !line.is_empty() {
                return None;
            }
            if let Some(rest) = line.strip_prefix('\t')
                && !rest.starts_with('\t')
                && let Some(model) = rest.strip_prefix(&device_hex)
            {
                let model = model.trim();
                // "GA104 [GeForce RTX 3070]": the marketing name.
                let model = match (model.find('['), model.rfind(']')) {
                    (Some(a), Some(b)) if b > a => &model[a + 1..b],
                    _ => model,
                };
                let short: &str = name;
                let short = short.split_whitespace().next().unwrap_or(short);
                if model.to_lowercase().starts_with(&short.to_lowercase()) {
                    return Some(model.to_owned());
                }
                return Some(format!("{short} {model}"));
            }
        } else if let Some(name) = line.strip_prefix(&vendor_hex) {
            vendor_name = Some(name.trim());
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn read() -> Vec<Gpu> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return Vec::new() };
    let mut gpus = Vec::new();
    let mut cuda = 0;
    let mut seen: Vec<(u32, u32)> = Vec::new();
    for index in 0u32.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else { break };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
        if desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..len]);
        let vendor = Vendor::of(desc.VendorId);
        let same = seen.iter().filter(|&&s| s == (desc.VendorId, desc.DeviceId)).count();
        seen.push((desc.VendorId, desc.DeviceId));
        // FFmpeg opens D3D11 and DXVA2 devices by adapter index.
        let mut devices = vec![(HwApi::D3d11va, index.to_string()), (HwApi::Dxva2, index.to_string())];
        if vendor == Vendor::Nvidia {
            devices.push((HwApi::Cuda, cuda.to_string()));
            cuda += 1;
        }
        gpus.push(Gpu { id: format!("{:04x}:{:04x}:{same}", desc.VendorId, desc.DeviceId), name, vendor, devices });
    }
    gpus
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn read() -> Vec<Gpu> {
    Vec::new()
}
