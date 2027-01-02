//! Shared GPU pipeline infrastructure: validation scopes, lazy pipelines, layout/pipeline builders,
//! keep-alive arena and texture/buffer helpers.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::ThreadId;

use kerframe_core::BlendMode;

use crate::color::{AVCHROMA_LOC_LEFT_OFFSET, TransferKind, YuvConversion};
use crate::error::RenderError;
use crate::pipeline::shaders::{P010Params, YuvParams};

pub(super) fn draw_fullscreen_triangle(pass: &mut wgpu::RenderPass<'_>, group: &wgpu::BindGroup) {
    pass.set_bind_group(0, group, &[]);
    pass.draw(0..3, 0..1);
}

/// Serializes validation error scopes on one device across threads.
///
/// `wgpu::Device` error scopes form a single LIFO stack shared by every thread; concurrent
/// scopes from another thread could pop ours or route unrelated validation errors into a
/// cached lazy-pipeline failure. The lock is reentrant for the owning thread so nested scopes
/// (a lazy pipeline compiled inside a render validation scope) stay strictly LIFO.
struct ValidationScopeLock {
    state: Mutex<ValidationScopeState>,
    released: Condvar,
}

struct ValidationScopeState {
    owner: Option<ThreadId>,
    depth: usize,
    waiters: usize,
}

impl ValidationScopeLock {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(ValidationScopeState {
                owner: None,
                depth: 0,
                waiters: 0,
            }),
            released: Condvar::new(),
        }
    }

    fn acquire(&self) -> ValidationScopeGuard<'_> {
        let thread = std::thread::current().id();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            match state.owner {
                None => {
                    state.owner = Some(thread);
                    state.depth = 1;
                    break;
                }
                Some(owner) if owner == thread => {
                    state.depth += 1;
                    break;
                }
                Some(_) => {
                    state.waiters += 1;
                    state = self
                        .released
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.waiters = state.waiters.saturating_sub(1);
                }
            }
        }
        ValidationScopeGuard { lock: self }
    }

    #[cfg(test)]
    fn waiters(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .waiters
    }
}

struct ValidationScopeGuard<'a> {
    lock: &'a ValidationScopeLock,
}

impl Drop for ValidationScopeGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .lock
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.depth = state.depth.saturating_sub(1);
        if state.depth == 0 {
            state.owner = None;
            self.lock.released.notify_one();
        }
    }
}

/// One `wgpu` validation scope; always pops exactly once, including on unwind.
struct ErrorScopeGuard<'a> {
    device: &'a wgpu::Device,
    active: bool,
}

impl<'a> ErrorScopeGuard<'a> {
    fn push(validation: &'a DeviceValidation, active: bool) -> Self {
        let device = &validation.device;
        if active {
            device.push_error_scope(wgpu::ErrorFilter::Validation);
        }
        Self { device, active }
    }

    fn pop(&mut self) -> Option<wgpu::Error> {
        if !self.active {
            return None;
        }
        self.active = false;
        pollster::block_on(self.device.pop_error_scope())
    }
}

impl Drop for ErrorScopeGuard<'_> {
    fn drop(&mut self) {
        let _ = self.pop();
    }
}

/// Per-device validation scope lock shared by every [`GpuResources`]/[`crate::Compositor`]
/// created on that device (including clones and direct headless calls).
pub(crate) struct DeviceValidation {
    device: wgpu::Device,
    identity: usize,
    shared_with_ui: AtomicBool,
    lock: ValidationScopeLock,
}

/// Native identity of a `wgpu::Device`: the address of its HAL device. `wgpu::Device`'s own
/// equality compares the per-`Instance` `DeviceId`, which collides across independent native
/// instances, so the weak registry keys by the HAL allocation instead.
#[expect(
    unsafe_code,
    reason = "wgpu 27 exposes native device identity only through a borrowed wgpu::hal guard"
)]
fn hal_device_address(device: &wgpu::Device) -> Option<usize> {
    macro_rules! try_api {
        ($api:ty) => {{
            // SAFETY: `as_hal` returns `None` for a different backend; the guard is dropped
            // immediately and the HAL device is only borrowed to read its address.
            if let Some(hal_device) = unsafe { device.as_hal::<$api>() } {
                let address = std::ptr::from_ref(&*hal_device).cast::<()>() as usize;
                return Some(address);
            }
        }};
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    try_api!(wgpu::hal::api::Metal);
    #[cfg(target_os = "windows")]
    try_api!(wgpu::hal::api::Dx12);
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        try_api!(wgpu::hal::api::Vulkan);
        try_api!(wgpu::hal::api::Gles);
    }
    None
}

struct DeviceValidationEntry {
    identity: usize,
    validation: Weak<DeviceValidation>,
}

static DEVICE_VALIDATIONS: OnceLock<Mutex<Vec<DeviceValidationEntry>>> = OnceLock::new();

pub(crate) fn device_validation_for(
    device: &wgpu::Device,
) -> Result<Arc<DeviceValidation>, RenderError> {
    let identity = hal_device_address(device).ok_or_else(|| {
        RenderError::InvalidConfig(
            "wgpu device has no native HAL identity; unsupported backend".to_owned(),
        )
    })?;
    let registry = DEVICE_VALIDATIONS.get_or_init(|| Mutex::new(Vec::new()));
    let mut registry = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    registry.retain(|entry| entry.validation.strong_count() > 0);
    for entry in registry.iter() {
        if entry.identity == identity
            && let Some(existing) = entry.validation.upgrade()
        {
            return Ok(existing);
        }
    }
    let validation = Arc::new(DeviceValidation {
        device: device.clone(),
        identity,
        shared_with_ui: AtomicBool::new(false),
        lock: ValidationScopeLock::new(),
    });
    registry.push(DeviceValidationEntry {
        identity,
        validation: Arc::downgrade(&validation),
    });
    Ok(validation)
}

impl DeviceValidation {
    /// Called before handing the device to iced. Its submissions cannot participate in
    /// our scope lock, so validation errors must go to the device callback.
    pub(crate) fn share_with_ui(&self) {
        self.shared_with_ui.store(true, Ordering::Release);
    }

    fn shared_with_ui(&self) -> bool {
        self.shared_with_ui.load(Ordering::Acquire)
    }

    fn is_same_device(&self, device: &wgpu::Device) -> bool {
        hal_device_address(device) == Some(self.identity)
    }

    /// Returns `InvalidConfig` when the caller passed a different `wgpu::Device` than the one
    /// this compositor and its validation scope were created on.
    pub(crate) fn ensure_device(&self, device: &wgpu::Device) -> Result<(), RenderError> {
        if self.is_same_device(device) {
            Ok(())
        } else {
            Err(RenderError::InvalidConfig(
                "wgpu device does not match this compositor's device".to_owned(),
            ))
        }
    }

    /// Runs `f` inside a `wgpu` validation error scope serialized against every lazy pipeline
    /// compilation on this device, converting validation errors into [`RenderError::Validation`].
    pub(crate) fn with_validation_scope<T>(
        &self,
        f: impl FnOnce(&wgpu::Device) -> Result<T, RenderError>,
    ) -> Result<T, RenderError> {
        self.with_scope("kerframe-render validation scope", f)
    }

    fn with_scope<T>(
        &self,
        context: &str,
        f: impl FnOnce(&wgpu::Device) -> Result<T, RenderError>,
    ) -> Result<T, RenderError> {
        // Acquire the device lock before any error scope or lazy initialization can block.
        // A device shared with iced never opens error scopes, so its submissions need no
        // serialization and must not contend on the scope stack lock.
        let shared = self.shared_with_ui();
        let lock = (!shared).then(|| self.lock.acquire());
        let mut scope = ErrorScopeGuard::push(self, !shared);
        let result = f(&self.device);
        // Pop the scope before releasing the lock so the next thread pushes onto a balanced stack.
        let scope_error = scope.pop();
        drop(lock);
        match (result, scope_error) {
            (Err(error), Some(scope_error)) => {
                tracing::warn!(
                    %scope_error,
                    context,
                    "wgpu validation error also reported while returning the operation error"
                );
                Err(error)
            }
            (Err(error), None) => Err(error),
            (Ok(_), Some(scope_error)) => Err(RenderError::Validation(scope_error.to_string())),
            (Ok(value), None) => Ok(value),
        }
    }
}

/// Runs `f` on `device` inside a validation scope serialized with every other scope on that
/// device. Foreign `wgpu` calls from `iced` are outside this lock's guarantees.
pub(crate) fn with_device_validation_scope<T>(
    device: &wgpu::Device,
    f: impl FnOnce(&wgpu::Device) -> Result<T, RenderError>,
) -> Result<T, RenderError> {
    device_validation_for(device)?.with_scope("kerframe-render", f)
}

/// Lazily built GPU object cached on first use; validation failures are cached and returned as
/// [`RenderError::Validation`].
pub(crate) struct Lazy<T> {
    cell: OnceLock<Result<T, String>>,
}

impl<T> Lazy<T> {
    pub(crate) fn new() -> Self {
        Self {
            cell: OnceLock::new(),
        }
    }

    /// Returns an already initialized result without locking, building, formatting labels or
    /// touching shader modules.
    pub(crate) fn get_cached(&self) -> Option<Result<&T, RenderError>> {
        self.cell.get().map(|result| {
            result
                .as_ref()
                .map_err(|message| RenderError::Validation(message.clone()))
        })
    }

    /// Fast path is lock-free. On a cold miss, acquire the device's validation lock before
    /// `get_or_init` so an initialized `OnceLock` never waits for a lock held by another thread
    /// that is itself waiting for this `OnceLock`.
    pub(crate) fn get(
        &self,
        validation: &DeviceValidation,
        label: &str,
        build: impl FnOnce() -> T,
    ) -> Result<&T, RenderError> {
        if let Some(cached) = self.get_cached() {
            return cached;
        }
        let shared = validation.shared_with_ui();
        let lock = (!shared).then(|| validation.lock.acquire());
        let result = self.cell.get_or_init(|| {
            let mut scope = ErrorScopeGuard::push(validation, !shared);
            let built = build();
            let scope_error = scope.pop();
            match scope_error {
                Some(error) => Err(format!("{label}: {error}")),
                None => Ok(built),
            }
        });
        drop(lock);
        result
            .as_ref()
            .map_err(|message| RenderError::Validation(message.clone()))
    }
}

impl<T> Lazy<Option<T>> {
    /// Optional resource variant: unsupported or validation-failing builds cache `Ok(None)`
    /// instead of an error, so probes and surface fallbacks stay cold-path only.
    pub(crate) fn get_optional(
        &self,
        validation: &DeviceValidation,
        label: &str,
        build: impl FnOnce() -> Option<T>,
    ) -> Option<&T> {
        if let Some(cached) = self.get_cached() {
            return cached.ok()?.as_ref();
        }
        let shared = validation.shared_with_ui();
        let lock = (!shared).then(|| validation.lock.acquire());
        let result = self.cell.get_or_init(|| {
            let mut scope = ErrorScopeGuard::push(validation, !shared);
            let built = build();
            let scope_error = scope.pop();
            match (built, scope_error) {
                (Some(value), None) => Ok(Some(value)),
                (Some(_), Some(scope_error)) | (None, Some(scope_error)) => {
                    tracing::debug!(
                        %scope_error,
                        label,
                        "optional GPU pipeline unavailable; caching disabled fallback"
                    );
                    Ok(None)
                }
                (None, None) => Ok(None),
            }
        });
        drop(lock);
        result.as_ref().ok()?.as_ref()
    }
}

pub(crate) fn shader_module(
    device: &wgpu::Device,
    label: &str,
    source: &'static str,
) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(source)),
    })
}

pub(crate) fn texture_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    filterable: bool,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

pub(crate) fn uint_texture_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Uint,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

pub(crate) fn uniform_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(crate) fn storage_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    read_only: bool,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(crate) fn storage_texture_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    format: wgpu::TextureFormat,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format,
            view_dimension: wgpu::TextureViewDimension::D2,
        },
        count: None,
    }
}

/// Optional Tier-1 direct HW storage-texture output layout + pipeline pair (`plane_y`, `plane_uv`).
pub(crate) struct SurfaceOutputPipeline {
    pub layout: wgpu::BindGroupLayout,
    pub pipeline: wgpu::ComputePipeline,
}

pub(crate) fn try_build_surface_pipeline(
    validation: &DeviceValidation,
    label: &str,
    y_format: wgpu::TextureFormat,
    uv_format: wgpu::TextureFormat,
    source: &'static str,
    entry_point: &str,
) -> Option<SurfaceOutputPipeline> {
    // Pipeline creation validation needs an error scope to cache fallback accurately. Tier-1
    // surface output only runs on isolated export/headless devices, never the UI device.
    if validation.shared_with_ui() {
        return None;
    }
    if !validation
        .device
        .features()
        .contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
    {
        return None;
    }
    let shader = shader_module(&validation.device, label, source);
    let layout = validation
        .device
        .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(label),
            entries: &[
                texture_entry(0, wgpu::ShaderStages::COMPUTE, true),
                uniform_entry(1, wgpu::ShaderStages::COMPUTE),
                storage_texture_entry(2, wgpu::ShaderStages::COMPUTE, y_format),
                storage_texture_entry(3, wgpu::ShaderStages::COMPUTE, uv_format),
            ],
        });
    let pipeline = build_compute_pipeline(&validation.device, label, &layout, &shader, entry_point);
    Some(SurfaceOutputPipeline { layout, pipeline })
}

pub(crate) fn sampler_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

pub(crate) fn blend_component(
    src_factor: wgpu::BlendFactor,
    dst_factor: wgpu::BlendFactor,
) -> wgpu::BlendComponent {
    wgpu::BlendComponent {
        src_factor,
        dst_factor,
        operation: wgpu::BlendOperation::Add,
    }
}

/// Fixed-function premultiplied blend state for each mode.
///
/// Multiply's state is the opaque-backdrop fast path (`Da == 1`): color
/// `S * Dst + D * (1 - Sa)`, alpha `Sa * 1 + Da * (1 - Sa) = 1`. It must only be selected when
/// the accumulated backdrop is guaranteed opaque; arbitrary `Da < 1` uses the W3C
/// `BACKDROP_MULTIPLY` layer pipeline instead.
pub(crate) fn blend_state(mode: BlendMode) -> wgpu::BlendState {
    use wgpu::BlendFactor::{Dst, One, OneMinusSrc, OneMinusSrcAlpha};
    let alpha = blend_component(One, OneMinusSrcAlpha);
    let color = match mode {
        BlendMode::Normal => blend_component(One, OneMinusSrcAlpha),
        BlendMode::Add => blend_component(One, One),
        BlendMode::Screen => blend_component(One, OneMinusSrc),
        BlendMode::Multiply => blend_component(Dst, OneMinusSrcAlpha),
    };
    wgpu::BlendState { color, alpha }
}

pub(crate) fn build_fullscreen_pipeline(
    device: &wgpu::Device,
    label: &str,
    bind_group_layout: &wgpu::BindGroupLayout,
    shader: &wgpu::ShaderModule,
    entry_points: (&str, &str),
    target_format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    constants: &[(&str, f64)],
) -> wgpu::RenderPipeline {
    build_render_pipeline(
        device,
        label,
        bind_group_layout,
        shader,
        entry_points,
        target_format,
        blend,
        wgpu::PrimitiveTopology::TriangleList,
        constants,
    )
}

pub(crate) fn build_render_pipeline(
    device: &wgpu::Device,
    label: &str,
    bind_group_layout: &wgpu::BindGroupLayout,
    shader: &wgpu::ShaderModule,
    (vs_entry, fs_entry): (&str, &str),
    target_format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    topology: wgpu::PrimitiveTopology,
    constants: &[(&str, f64)],
) -> wgpu::RenderPipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[bind_group_layout],
        push_constant_ranges: &[],
    });
    let vertex_options = wgpu::PipelineCompilationOptions {
        constants,
        ..wgpu::PipelineCompilationOptions::default()
    };
    let fragment_options = wgpu::PipelineCompilationOptions {
        constants,
        ..wgpu::PipelineCompilationOptions::default()
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vs_entry),
            compilation_options: vertex_options,
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology,
            ..wgpu::PrimitiveState::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs_entry),
            compilation_options: fragment_options,
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview: None,
        cache: None,
    })
}

pub(crate) fn build_compute_pipeline(
    device: &wgpu::Device,
    label: &str,
    bind_group_layout: &wgpu::BindGroupLayout,
    shader: &wgpu::ShaderModule,
    entry_point: &str,
) -> wgpu::ComputePipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[bind_group_layout],
        push_constant_ranges: &[],
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: Some(&pipeline_layout),
        module: shader,
        entry_point: Some(entry_point),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    })
}

pub(crate) fn dummy_texture_view(
    device: &wgpu::Device,
    label: &str,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::TextureView {
    let texture = create_texture(device, label, 1, 1, format, usage);
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

/// Keeps transient textures, uniform buffers and bind groups alive until after queue submission.
///
/// Resources are created per frame/layer and referenced by recorded command buffers; retaining
/// them in this arena until `queue.submit` guarantees the handles outlive GPU execution.
#[derive(Default)]
pub(crate) struct KeepAlive {
    textures: Vec<wgpu::Texture>,
    buffers: Vec<wgpu::Buffer>,
    bind_groups: Vec<wgpu::BindGroup>,
}

impl KeepAlive {
    /// Stores a texture and returns a default 2D view for it.
    pub(crate) fn store_texture(&mut self, texture: wgpu::Texture) -> wgpu::TextureView {
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.textures.push(texture);
        view
    }

    /// Retains a texture handle (for example a cached layer texture) until after submission.
    pub(crate) fn retain_texture(&mut self, texture: wgpu::Texture) {
        self.textures.push(texture);
    }

    /// Retains a uniform/storage buffer.
    pub(crate) fn store_buffer(&mut self, buffer: wgpu::Buffer) {
        self.buffers.push(buffer);
    }

    /// Retains a bind group.
    pub(crate) fn store_bind_group(&mut self, bind_group: wgpu::BindGroup) {
        self.bind_groups.push(bind_group);
    }
}

/// Maximum valid full mip-chain length for a `width x height` texture (`floor(log2(max))+1`).
pub(crate) fn max_mip_level_count(width: u32, height: u32) -> u32 {
    let max_dim = width.max(height).max(1);
    u32::BITS - max_dim.leading_zeros()
}

/// Creates a 2D texture with a single mip level and one sample.
pub(crate) fn create_texture(
    device: &wgpu::Device,
    label: &str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    create_texture_with_mips(device, label, width, height, format, usage, 1)
}

/// Creates a 2D texture with `mip_level_count` mip levels (clamped to the full chain).
pub(crate) fn create_texture_with_mips(
    device: &wgpu::Device,
    label: &str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    mip_level_count: u32,
) -> wgpu::Texture {
    let mip_level_count = mip_level_count.clamp(1, max_mip_level_count(width, height));
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

/// Creates a uniform buffer initialized with one `Pod` value.
pub(crate) fn uniform_buffer<T: bytemuck::Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    value: &T,
) -> wgpu::Buffer {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size_of::<T>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buffer, 0, bytemuck::bytes_of(value));
    buffer
}

/// Creates one read-only storage buffer containing all `values` of a frame (single
/// `queue.write_buffer` upload). An empty slice still produces a valid non-zero-sized buffer.
pub(crate) fn storage_buffer<T: bytemuck::Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    values: &[T],
) -> wgpu::Buffer {
    let stride = size_of::<T>().max(1);
    let count = values.len().max(1);
    let size = (stride as u64).saturating_mul(count as u64);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    if !values.is_empty() {
        queue.write_buffer(&buffer, 0, bytemuck::cast_slice(values));
    }
    buffer
}

/// Builds the uniform payload for `input_yuv8.wgsl`.
///
/// Format selection is specialized through `override FORMAT_KIND`; this uniforms only the
/// folded raw -> R'G'B' affine rows, the chroma siting offset and the transfer kind.
pub(crate) fn yuv_params(conversion: YuvConversion, transfer: TransferKind) -> YuvParams {
    let affine = conversion.affine(1.0);
    YuvParams {
        row0: affine.row_r,
        row1: affine.row_g,
        row2: affine.row_b,
        row3: [
            AVCHROMA_LOC_LEFT_OFFSET[0],
            AVCHROMA_LOC_LEFT_OFFSET[1],
            0.0,
            0.0,
        ],
        row4: [transfer.as_u32(), 0, 0, 0],
    }
}

/// Builds the uniform payload for `input_p010.wgsl` (unorm path, `raw_scale =
/// P010_UNORM_RAW_SCALE`) and `input_p010_u32.wgsl` (fallback path, `raw_scale = 1.0`).
pub(crate) fn p010_params(
    conversion: YuvConversion,
    raw_scale: f32,
    transfer: TransferKind,
) -> P010Params {
    let affine = conversion.affine(raw_scale);
    P010Params {
        row0: affine.row_r,
        row1: affine.row_g,
        row2: affine.row_b,
        row3: [
            AVCHROMA_LOC_LEFT_OFFSET[0],
            AVCHROMA_LOC_LEFT_OFFSET[1],
            0.0,
            0.0,
        ],
        row4: [transfer.as_u32(), 0, 0, 0],
    }
}

impl DeviceValidation {
    pub(crate) fn build_fullscreen_pipeline(
        &self,
        label: &str,
        bind_group_layout: &wgpu::BindGroupLayout,
        shader: &wgpu::ShaderModule,
        entry_points: (&str, &str),
        target_format: wgpu::TextureFormat,
        blend: Option<wgpu::BlendState>,
        constants: &[(&str, f64)],
    ) -> wgpu::RenderPipeline {
        build_fullscreen_pipeline(
            &self.device,
            label,
            bind_group_layout,
            shader,
            entry_points,
            target_format,
            blend,
            constants,
        )
    }

    pub(crate) fn build_render_pipeline(
        &self,
        label: &str,
        bind_group_layout: &wgpu::BindGroupLayout,
        shader: &wgpu::ShaderModule,
        entry_points: (&str, &str),
        target_format: wgpu::TextureFormat,
        blend: Option<wgpu::BlendState>,
        topology: wgpu::PrimitiveTopology,
        constants: &[(&str, f64)],
    ) -> wgpu::RenderPipeline {
        build_render_pipeline(
            &self.device,
            label,
            bind_group_layout,
            shader,
            entry_points,
            target_format,
            blend,
            topology,
            constants,
        )
    }

    pub(crate) fn build_compute_pipeline(
        &self,
        label: &str,
        bind_group_layout: &wgpu::BindGroupLayout,
        shader: &wgpu::ShaderModule,
        entry_point: &str,
    ) -> wgpu::ComputePipeline {
        build_compute_pipeline(&self.device, label, bind_group_layout, shader, entry_point)
    }

    pub(crate) fn create_bind_group_layout(
        &self,
        descriptor: &wgpu::BindGroupLayoutDescriptor<'_>,
    ) -> wgpu::BindGroupLayout {
        self.device.create_bind_group_layout(descriptor)
    }

    pub(crate) fn has_feature(&self, feature: wgpu::Features) -> bool {
        self.device.features().contains(feature)
    }

    pub(crate) fn lazy_shader<'a>(
        &self,
        cell: &'a Lazy<wgpu::ShaderModule>,
        label: &str,
        source: &'static str,
    ) -> Result<&'a wgpu::ShaderModule, RenderError> {
        cell.get(self, label, || shader_module(&self.device, label, source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RenderDevice;
    use crate::pipeline::shaders::{
        INPUT_P010_U32_WGSL, INPUT_P010_WGSL, INPUT_RGBA_WGSL, INPUT_YUV8_WGSL, LAYER_WGSL,
        MIPGEN_WGSL, OUTPUT_ATOMIC_WGSL, OUTPUT_PREVIEW_WGSL, OUTPUT_SURFACE_NV12_WGSL,
        OUTPUT_SURFACE_P010_WGSL, OUTPUT_WGSL,
    };
    use crate::test_support::wait_until;

    fn validation_for_test(device: &wgpu::Device) -> Arc<DeviceValidation> {
        device_validation_for(device)
            .unwrap_or_else(|error| panic!("native validation scope required: {error}"))
    }

    #[test]
    fn shared_device_leaves_ui_validation_errors_to_the_caller() -> Result<(), RenderError> {
        let gpu = RenderDevice::new_headless()?;
        let device = &gpu.device;
        let validation = device_validation_for(device)?;
        validation.share_with_ui();
        let other = device_validation_for(&device.clone())?;
        let lazy = Lazy::new();

        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let result = other.with_validation_scope(|device| {
            lazy.get(&other, "lazy", || {
                let _ = shader_module(device, "foreign invalid shader", "invalid wgsl");
            })
            .copied()
        });
        let error = pollster::block_on(device.pop_error_scope());

        assert!(error.is_some());
        result
    }

    #[test]
    fn shared_device_disables_tier1_surface_pipeline_compilation() {
        let Ok(gpu) = RenderDevice::new_headless() else {
            return;
        };
        let validation = validation_for_test(&gpu.device);
        validation.share_with_ui();
        assert!(
            try_build_surface_pipeline(
                &validation,
                "shared-nv12",
                wgpu::TextureFormat::R8Unorm,
                wgpu::TextureFormat::Rg8Unorm,
                OUTPUT_SURFACE_NV12_WGSL,
                "cs_nv12_storage",
            )
            .is_none()
        );
    }

    #[test]
    fn shared_device_bypasses_validation_lock_for_scopes_and_lazy() {
        let Ok(gpu) = RenderDevice::new_headless() else {
            return;
        };
        let validation = validation_for_test(&gpu.device);
        validation.share_with_ui();
        let guard = validation.lock.acquire();
        let lazy = Lazy::<u32>::new();
        let worker_validation = Arc::clone(&validation);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let scope = worker_validation
                .with_scope("shared", |_| Ok(3))
                .map_err(|error| error.to_string());
            let value = lazy
                .get(&worker_validation, "shared-lazy", || 7)
                .copied()
                .map_err(|error| error.to_string());
            let _ = tx.send((scope, value));
        });
        let outcome = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(guard);
        worker.join().expect("shared lazy worker joins");
        let (scope, value) = outcome.expect("shared device must bypass the scope lock");
        assert_eq!(scope.ok(), Some(3));
        assert_eq!(value.ok(), Some(7));
    }

    #[test]
    fn all_shaders_parse_with_naga() {
        for (name, source) in [
            ("input_yuv8", INPUT_YUV8_WGSL),
            ("input_p010", INPUT_P010_WGSL),
            ("input_p010_u32", INPUT_P010_U32_WGSL),
            ("input_rgba", INPUT_RGBA_WGSL),
            ("layer", LAYER_WGSL),
            ("mipgen", MIPGEN_WGSL),
            ("output", OUTPUT_WGSL),
            ("output_preview", OUTPUT_PREVIEW_WGSL),
            ("output_atomic", OUTPUT_ATOMIC_WGSL),
            ("output_surface_nv12", OUTPUT_SURFACE_NV12_WGSL),
            ("output_surface_p010", OUTPUT_SURFACE_P010_WGSL),
        ] {
            let module = wgpu::naga::front::wgsl::parse_str(source)
                .unwrap_or_else(|error| panic!("{name} failed to parse: {error}"));
            wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|error| panic!("{name} failed validation: {error}"));
        }
    }

    #[test]
    fn blend_states_match_premultiplied_formulas() {
        let normal = blend_state(BlendMode::Normal);
        assert_eq!(normal.color.src_factor, wgpu::BlendFactor::One);
        assert_eq!(normal.color.dst_factor, wgpu::BlendFactor::OneMinusSrcAlpha);
        assert_eq!(normal.alpha.dst_factor, wgpu::BlendFactor::OneMinusSrcAlpha);

        let add = blend_state(BlendMode::Add);
        assert_eq!(add.color.src_factor, wgpu::BlendFactor::One);
        assert_eq!(add.color.dst_factor, wgpu::BlendFactor::One);

        let screen = blend_state(BlendMode::Screen);
        assert_eq!(screen.color.dst_factor, wgpu::BlendFactor::OneMinusSrc);

        // Multiply fast path is the W3C formula specialized to an opaque backdrop (Da == 1):
        // color = S*D + D*(1-Sa), alpha = Sa + 1*(1-Sa) = 1.
        let multiply = blend_state(BlendMode::Multiply);
        assert_eq!(multiply.color.src_factor, wgpu::BlendFactor::Dst);
        assert_eq!(
            multiply.color.dst_factor,
            wgpu::BlendFactor::OneMinusSrcAlpha
        );
        assert_eq!(multiply.alpha.src_factor, wgpu::BlendFactor::One);
        assert_eq!(
            multiply.alpha.dst_factor,
            wgpu::BlendFactor::OneMinusSrcAlpha
        );
    }

    #[test]
    fn validation_scope_lock_is_reentrant_and_excludes_other_threads() {
        let lock = Arc::new(ValidationScopeLock::new());
        let outer = lock.acquire();
        let inner = lock.acquire();
        drop(inner);

        let (tx, rx) = std::sync::mpsc::channel();
        let other = Arc::clone(&lock);
        let handle = std::thread::spawn(move || {
            let _guard = other.acquire();
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(50))
                .is_err()
        );
        drop(outer);
        rx.recv_timeout(std::time::Duration::from_secs(1))
            .expect("contending thread acquires after release");
        handle.join().expect("lock thread joins");
    }

    #[test]
    fn lazy_get_cached_returns_initialized_value() {
        let lazy = Lazy::<u32>::new();
        assert!(lazy.get_cached().is_none());
        lazy.cell.set(Ok(7)).expect("empty cell accepts value");
        assert_eq!(*lazy.get_cached().expect("cached").expect("ok"), 7);
    }

    #[test]
    fn mip_level_count_covers_full_chain_to_one_by_one() {
        assert_eq!(max_mip_level_count(1, 1), 1);
        assert_eq!(max_mip_level_count(2, 2), 2);
        assert_eq!(max_mip_level_count(4, 1), 3);
        assert_eq!(max_mip_level_count(256, 256), 9);
        assert_eq!(max_mip_level_count(1920, 1080), 11);
        assert_eq!(max_mip_level_count(0, 0), 1);
    }

    #[test]
    fn device_validation_registry_shares_lock_and_uses_weak_entries() {
        let Ok(device) = RenderDevice::new_headless() else {
            return;
        };
        let cloned_device = device.device.clone();
        let first = validation_for_test(&device.device);
        let second = validation_for_test(&cloned_device);
        assert!(
            Arc::ptr_eq(&first, &second),
            "device clones must share one validation lock"
        );
        let weak = Arc::downgrade(&first);
        drop(first);
        drop(second);
        assert!(
            weak.upgrade().is_none(),
            "registry must not keep the validation object alive"
        );
        assert!(validation_for_test(&device.device).lock.waiters() == 0);
    }

    #[test]
    fn independent_devices_do_not_share_validation_scope() {
        let (Ok(first_device), Ok(second_device)) =
            (RenderDevice::new_headless(), RenderDevice::new_headless())
        else {
            return;
        };
        let first = validation_for_test(&first_device.device);
        let second = validation_for_test(&second_device.device);
        assert!(
            !Arc::ptr_eq(&first, &second),
            "separate native devices with colliding per-instance DeviceIds must not share a lock"
        );
    }

    #[test]
    fn destroyed_device_keeps_identity_and_does_not_alias_new_device() {
        let first = RenderDevice::new_headless().expect("first native device");
        let identity = hal_device_address(&first.device).expect("native HAL identity");
        let first_validation = validation_for_test(&first.device);
        let cloned = first.device.clone();

        first.begin_shutdown();
        first.device.destroy();
        assert_eq!(hal_device_address(&first.device), Some(identity));
        assert_eq!(hal_device_address(&cloned), Some(identity));
        assert!(Arc::ptr_eq(
            &first_validation,
            &validation_for_test(&cloned)
        ));

        let second = RenderDevice::new_headless().expect("second native device");
        let second_identity =
            hal_device_address(&second.device).expect("second native HAL identity");
        assert_ne!(
            second_identity, identity,
            "a new device must not reuse a destroyed device's HAL identity while a clone is alive"
        );
        let second_validation = validation_for_test(&second.device);
        assert!(!Arc::ptr_eq(&first_validation, &second_validation));
    }

    #[test]
    fn cold_lazy_with_held_scope_does_not_deadlock() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        let Ok(device) = RenderDevice::new_headless() else {
            return;
        };
        let validation = validation_for_test(&device.device);
        let lazy = Arc::new(Lazy::<u32>::new());
        let builds = Arc::new(AtomicUsize::new(0));

        let (outer_started_tx, outer_started_rx) = mpsc::channel();
        let (allow_lazy_tx, allow_lazy_rx) = mpsc::channel();
        let (outer_done_tx, outer_done_rx) = mpsc::channel();
        let validation_for_outer = Arc::clone(&validation);
        let lazy_for_outer = Arc::clone(&lazy);
        let builds_for_outer = Arc::clone(&builds);
        let outer = std::thread::spawn(move || {
            let result = validation_for_outer.with_scope("outer-test", |_| {
                let _ = outer_started_tx.send(());
                if allow_lazy_rx.recv_timeout(Duration::from_secs(2)).is_err() {
                    return Err(RenderError::InvalidConfig(
                        "outer test gate timed out".to_owned(),
                    ));
                }
                lazy_for_outer
                    .get(&validation_for_outer, "cold-lazy", || {
                        builds_for_outer.fetch_add(1, Ordering::AcqRel);
                        11
                    })
                    .copied()
            });
            let _ = outer_done_tx.send(result.map_err(|error| error.to_string()));
        });
        outer_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("outer validation scope starts");

        let (contender_tx, contender_rx) = mpsc::channel();
        let validation_for_contender = Arc::clone(&validation);
        let lazy_for_contender = Arc::clone(&lazy);
        let builds_for_contender = Arc::clone(&builds);
        let contender = std::thread::spawn(move || {
            let result = lazy_for_contender
                .get(&validation_for_contender, "cold-lazy", || {
                    builds_for_contender.fetch_add(1, Ordering::AcqRel);
                    22
                })
                .copied()
                .map_err(|error| error.to_string());
            let _ = contender_tx.send(result);
        });

        assert!(
            wait_until(|| validation.lock.waiters() > 0, Duration::from_secs(2)),
            "cold Lazy contender did not block on the device validation lock"
        );

        allow_lazy_tx
            .send(())
            .expect("release outer lazy initialization");
        let outer_result = outer_done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("outer Lazy.get deadlocked while holding the validation scope");
        assert_eq!(outer_result.expect("outer lazy value"), 11);

        let contender_result = contender_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("contending Lazy.get did not finish after lock release");
        assert_eq!(contender_result.expect("contender lazy value"), 11);
        outer.join().expect("outer thread joins");
        contender.join().expect("contender thread joins");
        assert_eq!(builds.load(Ordering::Acquire), 1);
    }

    #[test]
    fn panic_unwinds_scope_and_allows_lazy_retry() {
        let Ok(device) = RenderDevice::new_headless() else {
            return;
        };
        let validation = validation_for_test(&device.device);

        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = validation.with_scope("panic-scope", |_| -> Result<(), RenderError> {
                panic!("simulated scope panic");
            });
        }));
        assert!(caught.is_err());

        let lazy = Lazy::<u32>::new();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = lazy.get(&validation, "panic-lazy", || -> u32 {
                panic!("simulated lazy panic");
            });
        }));
        assert!(caught.is_err());

        assert_eq!(
            *lazy
                .get(&validation, "retry", || 7)
                .expect("lazy retries after panic"),
            7
        );
        assert_eq!(
            validation
                .with_scope("after-panic", |_| Ok(9))
                .expect("validation scope works after unwind"),
            9
        );
        assert_eq!(validation.lock.waiters(), 0);
    }

    #[test]
    fn optional_lazy_caches_none_on_validation_error() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let Ok(device) = RenderDevice::new_headless() else {
            return;
        };
        let validation = validation_for_test(&device.device);
        let lazy = Lazy::<Option<u32>>::new();
        let builds = AtomicUsize::new(0);

        let first = lazy.get_optional(&validation, "optional-probe", || {
            builds.fetch_add(1, Ordering::AcqRel);
            let _invalid = validation
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("kerframe-invalid-optional-probe"),
                    source: wgpu::ShaderSource::Wgsl(Cow::Borrowed("not valid wgsl")),
                });
            Some(123)
        });
        assert!(first.is_none(), "unsupported optional pipeline falls back");
        let second = lazy.get_optional(&validation, "optional-probe", || {
            panic!("cached optional None must not rebuild");
        });
        assert!(second.is_none());
        assert_eq!(builds.load(Ordering::Acquire), 1);
        assert_eq!(
            validation
                .with_scope("after-optional", |_| Ok(5))
                .expect("scope after optional fallback works"),
            5
        );
    }
}
