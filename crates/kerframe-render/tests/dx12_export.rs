#![cfg(windows)]

use kerframe_render::RenderDevice;

#[test]
#[expect(
    unsafe_code,
    reason = "query the live DX12 device through the wgpu HAL guard"
)]
fn export_preserves_a_live_non_debug_dx12_device() -> Result<(), Box<dyn std::error::Error>> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        flags: wgpu::InstanceFlags::empty(),
        ..Default::default()
    });
    let adapter =
        pollster::block_on(instance.request_adapter(&Default::default())).or_else(|_| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                force_fallback_adapter: true,
                ..Default::default()
            }))
        })?;
    let (device, _queue) = pollster::block_on(adapter.request_device(&Default::default()))?;

    let export = RenderDevice::new_headless()?;

    if wgpu::Backends::from_env().is_none() {
        assert_eq!(export.info.backend, wgpu::Backend::Dx12);
    }
    // SAFETY: the instance exposes only DX12 and the guard stays bound to the live device.
    let hal = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }.ok_or("missing DX12 device")?;
    // SAFETY: this read-only query borrows the native device within the HAL guard's lifetime.
    unsafe { hal.raw_device().GetDeviceRemovedReason() }?;
    Ok(())
}
