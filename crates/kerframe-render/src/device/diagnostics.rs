use serde::Serialize;

/// Detailed `wgpu` adapter properties and required limits.
#[derive(Debug, Clone, Serialize)]
pub struct GpuDiagnosticDetails {
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub device_type: String,
    pub backend: String,
    pub driver: String,
    pub driver_info: String,
    pub max_texture_dimension_2d: u32,
    pub max_buffer_size: u64,
    pub max_storage_buffer_binding_size: u32,
    pub texture_format_16bit_norm: bool,
    pub nv12_storage_supported: bool,
    pub p010_storage_supported: bool,
}

pub(super) fn gpu_details(
    device: &wgpu::Device,
    info: &wgpu::AdapterInfo,
    nv12_storage_supported: bool,
    p010_storage_supported: bool,
) -> GpuDiagnosticDetails {
    let limits = device.limits();
    let features = device.features();
    GpuDiagnosticDetails {
        name: info.name.clone(),
        vendor: info.vendor,
        device: info.device,
        device_type: format!("{:?}", info.device_type),
        backend: format!("{:?}", info.backend),
        driver: info.driver.clone(),
        driver_info: info.driver_info.clone(),
        max_texture_dimension_2d: limits.max_texture_dimension_2d,
        max_buffer_size: limits.max_buffer_size,
        max_storage_buffer_binding_size: limits.max_storage_buffer_binding_size,
        texture_format_16bit_norm: features.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
        nv12_storage_supported,
        p010_storage_supported,
    }
}

impl super::RenderDevice {
    pub fn diagnostics(&self) -> GpuDiagnosticDetails {
        gpu_details(
            &self.device,
            &self.info,
            self.nv12_storage_supported,
            self.p010_storage_supported,
        )
    }
}
