//! Serializable user settings section for hardware, memory, decoder and cache policies.
//!
//! `HardwareSettings` lives in `kerframe-core` so GUI, headless CLI and MCP share the same
//! types and validation rules for `settings.json.hardware` (`DESIGN_SYSTEM.md` 3).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Adapter selection policy passed to `vendor/iced_wgpu` before `DeviceFactory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GpuAdapterPolicy {
    #[default]
    AutoHighPerformance,
    AdapterId {
        vendor_id: u32,
        device_id: u32,
        #[serde(default)]
        name: String,
    },
    SoftwareFallback,
}

/// Hardware decode backend constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HwDecodeBackend {
    #[serde(rename = "d3d12va", alias = "d3d12_va")]
    D3d12va,
    #[serde(rename = "d3d11va", alias = "d3d11_va")]
    D3d11va,
    #[serde(rename = "cuda")]
    Cuda,
    #[serde(rename = "videotoolbox", alias = "video_toolbox")]
    VideoToolbox,
    #[serde(rename = "vulkan")]
    Vulkan,
    #[serde(rename = "vaapi", alias = "va_api")]
    Vaapi,
}

impl HwDecodeBackend {
    /// Compatibility alias for the documented `D3D12VA` spelling.
    pub const D3D12VA: Self = Self::D3d12va;
    /// Compatibility alias for the documented `D3D11VA` spelling.
    pub const D3D11VA: Self = Self::D3d11va;
    /// Compatibility alias for the documented `CUDA` spelling.
    pub const CUDA: Self = Self::Cuda;
    /// Compatibility alias for the documented `VAAPI` spelling.
    pub const VAAPI: Self = Self::Vaapi;
}

/// Policy for selecting hardware or CPU decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HwDecodePolicy {
    #[default]
    Auto,
    Backend(HwDecodeBackend),
    CpuOnly,
}

/// User limit for concurrent hardware decoder sessions (`Auto` uses broker heuristics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionLimit {
    #[default]
    Auto,
    #[serde(alias = "manual", alias = "n")]
    Limit(u32),
}

/// User limit for CPU decoder threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThreadLimit {
    #[default]
    Auto,
    Manual(u16),
}

/// User limit for a VRAM/RAM policy in mebibytes (`Auto` uses adaptive budgets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLimit {
    #[default]
    Auto,
    #[serde(rename = "mib", alias = "mi_b")]
    MiB(u64),
}

impl MemoryLimit {
    /// Returns the explicit mebibyte count, or `None` for adaptive mode.
    #[must_use]
    pub const fn mib(self) -> Option<u64> {
        match self {
            Self::Auto => None,
            Self::MiB(value) => Some(value),
        }
    }
}

/// Per-category L3 cache quotas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct L3Quotas {
    pub audio_conform: MemoryLimit,
    pub proxies: MemoryLimit,
    pub thumbnails: MemoryLimit,
}

/// Automatic proxy generation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutoProxyPolicy {
    #[default]
    Off,
    #[serde(rename = "above_4k", alias = "above4k", alias = "above4_k")]
    Above4K,
    HeavyLongGop,
    Always,
}

/// All-Intra proxy codec family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyCodec {
    #[default]
    #[serde(rename = "prores_proxy", alias = "pro_res_proxy")]
    ProResProxy,
    #[serde(rename = "dnxhr_lb")]
    DnxhrLb,
    #[serde(rename = "h264_all_intra")]
    H264AllIntra,
}

/// Proxy downscale factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyScale {
    #[default]
    Half,
    Quarter,
}

/// Persistent `settings.json.hardware` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HardwareSettings {
    pub gpu_adapter: GpuAdapterPolicy,
    pub hw_decode: HwDecodePolicy,
    pub hw_decode_sessions: SessionLimit,
    pub cpu_decode_threads: ThreadLimit,
    pub cpu_export_threads: ThreadLimit,
    pub l1_vram_limit: MemoryLimit,
    pub l2_ram_limit: MemoryLimit,
    /// None lets each machine resolve its own platform cache directory at runtime.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l3_cache_dir: Option<PathBuf>,
    pub l3_total_limit: MemoryLimit,
    pub l3_quotas: L3Quotas,
    pub auto_proxy_policy: AutoProxyPolicy,
    pub proxy_codec: ProxyCodec,
    pub proxy_scale: ProxyScale,
}

impl HardwareSettings {
    /// Validates explicit hardware, thread, and cache limits.
    pub fn validate(&self) -> Result<(), CoreError> {
        if matches!(self.hw_decode_sessions, SessionLimit::Limit(0)) {
            return Err(CoreError::validation(
                "hardware.hw_decode_sessions limit must be >= 1",
            ));
        }
        if matches!(self.cpu_decode_threads, ThreadLimit::Manual(0)) {
            return Err(CoreError::validation(
                "hardware.cpu_decode_threads must be >= 1",
            ));
        }
        if matches!(self.cpu_export_threads, ThreadLimit::Manual(0)) {
            return Err(CoreError::validation(
                "hardware.cpu_export_threads must be >= 1",
            ));
        }
        if self.l1_vram_limit.mib() == Some(0) {
            return Err(CoreError::validation(
                "hardware.l1_vram_limit MiB must be positive",
            ));
        }
        if self.l2_ram_limit.mib() == Some(0) {
            return Err(CoreError::validation(
                "hardware.l2_ram_limit MiB must be positive",
            ));
        }
        if self
            .l3_cache_dir
            .as_deref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(CoreError::validation(
                "hardware.l3_cache_dir must not be empty",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AutoProxyPolicy, HardwareSettings, HwDecodeBackend, HwDecodePolicy, L3Quotas, MemoryLimit,
        ProxyCodec, ProxyScale, SessionLimit, ThreadLimit,
    };

    #[test]
    fn defaults_and_roundtrip_match_settings_contract() {
        let settings = HardwareSettings::default();
        assert_eq!(settings.hw_decode, HwDecodePolicy::Auto);
        assert_eq!(settings.hw_decode_sessions, SessionLimit::Auto);
        assert_eq!(settings.cpu_decode_threads, ThreadLimit::Auto);
        assert_eq!(settings.l1_vram_limit, MemoryLimit::Auto);
        assert_eq!(settings.l3_quotas, L3Quotas::default());
        assert_eq!(settings.auto_proxy_policy, AutoProxyPolicy::Off);
        assert_eq!(settings.proxy_codec, ProxyCodec::ProResProxy);
        assert_eq!(settings.proxy_scale, ProxyScale::Half);
        assert_eq!(settings.l3_cache_dir, None);
        let json = serde_json::to_string(&settings).unwrap();
        let parsed: HardwareSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, settings);
        let from_empty: HardwareSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(from_empty, settings);
    }

    #[test]
    fn rejects_invalid_zero_limits_and_accepts_special_l3_zero() {
        let settings = HardwareSettings {
            hw_decode: HwDecodePolicy::Backend(HwDecodeBackend::Cuda),
            hw_decode_sessions: SessionLimit::Limit(4),
            cpu_decode_threads: ThreadLimit::Manual(4),
            l1_vram_limit: MemoryLimit::MiB(512),
            l2_ram_limit: MemoryLimit::MiB(1024),
            l3_total_limit: MemoryLimit::MiB(0),
            l3_quotas: L3Quotas {
                audio_conform: MemoryLimit::MiB(0),
                proxies: MemoryLimit::MiB(0),
                thumbnails: MemoryLimit::MiB(0),
            },
            ..HardwareSettings::default()
        };
        assert!(settings.validate().is_ok());

        let mut bad = settings.clone();
        bad.hw_decode_sessions = SessionLimit::Limit(0);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.cpu_decode_threads = ThreadLimit::Manual(0);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.l1_vram_limit = MemoryLimit::MiB(0);
        assert!(bad.validate().is_err());
        let mut bad = settings.clone();
        bad.l2_ram_limit = MemoryLimit::MiB(0);
        assert!(bad.validate().is_err());
        let mut bad = settings;
        bad.l3_cache_dir = Some(std::path::PathBuf::new());
        assert!(bad.validate().is_err());
    }
}
