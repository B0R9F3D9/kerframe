use crate::error::RenderError;

pub(crate) fn validate_dimensions(
    width: u32,
    height: u32,
    context: &str,
) -> Result<(), RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidConfig(format!(
            "{context} dimensions must be positive, got {width}x{height}"
        )));
    }
    Ok(())
}

pub(crate) fn validate_even_dimensions(
    width: u32,
    height: u32,
    context: &str,
) -> Result<(), RenderError> {
    validate_dimensions(width, height, context)?;
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(RenderError::OddDimensions { width, height });
    }
    Ok(())
}

pub(crate) fn validate_texture_size(
    width: u32,
    height: u32,
    limits: &wgpu::Limits,
    context: &str,
) -> Result<(), RenderError> {
    let max_dim = limits.max_texture_dimension_2d;
    if width > max_dim || height > max_dim {
        return Err(RenderError::InvalidConfig(format!(
            "{context} dimensions {width}x{height} exceed device max_texture_dimension_2d {max_dim}"
        )));
    }
    Ok(())
}

pub(crate) fn validate_buffer_size(
    bytes: u64,
    limits: &wgpu::Limits,
    context: std::fmt::Arguments<'_>,
) -> Result<(), RenderError> {
    if bytes > limits.max_buffer_size {
        return Err(RenderError::InvalidConfig(format!(
            "{context} requires {bytes} bytes, exceeding device max_buffer_size {}",
            limits.max_buffer_size
        )));
    }
    if bytes > u64::from(limits.max_storage_buffer_binding_size) {
        return Err(RenderError::InvalidConfig(format!(
            "{context} requires {bytes} bytes, exceeding device max_storage_buffer_binding_size {}",
            limits.max_storage_buffer_binding_size
        )));
    }
    Ok(())
}
