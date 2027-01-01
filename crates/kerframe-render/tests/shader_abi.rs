//! Validate host buffer layouts against reachable WGSL resources.
use std::mem::{align_of, offset_of, size_of};

use kerframe_render::shaders::*;
use naga::proc::Layouter;
use naga::valid::{Capabilities, ValidationFlags, Validator};
use naga::{AddressSpace, Scalar, ShaderStage, TypeInner, VectorSize};

struct Layout {
    size: usize,
    alignment: usize,
    fields: Vec<(usize, Scalar)>,
}

trait Row {
    const SCALAR: Scalar;
}

impl Row for RowF32 {
    const SCALAR: Scalar = Scalar::F32;
}

impl Row for RowU32 {
    const SCALAR: Scalar = Scalar::U32;
}

fn scalar<T: Row>(_: T) -> Scalar {
    T::SCALAR
}

macro_rules! layout {
    ($ty:ty, $($field:ident),+) => {{
        let host = <$ty as bytemuck::Zeroable>::zeroed();
        Layout {
            size: size_of::<$ty>(),
            alignment: align_of::<$ty>(),
            fields: vec![$((offset_of!($ty, $field), scalar(host.$field))),+],
        }
    }};
}

fn check_shader(
    src: &str,
    expected: Option<(u32, &Layout)>,
    bindings: &[u32],
) -> Result<(), String> {
    let module = naga::front::wgsl::parse_str(src).map_err(|e| e.emit_to_string(src))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .map_err(|e| e.emit_to_string(src))?;
    let mut layouts = Layouter::default();
    layouts.update(module.to_ctx()).map_err(|e| e.to_string())?;
    let mut found = false;
    for (_, global) in module.global_variables.iter() {
        let Some(binding) = global.binding else {
            continue;
        };
        let Some((index, host)) = expected else {
            continue;
        };
        if binding.binding != index || binding.group != 0 {
            continue;
        }
        let ty = match module.types[global.ty].inner {
            TypeInner::Array { base, stride, .. }
                if matches!(global.space, AddressSpace::Storage { .. })
                    && stride as usize == host.size =>
            {
                base
            }
            TypeInner::Struct { .. } if global.space == AddressSpace::Uniform => global.ty,
            _ => return Err("buffer type or array stride".into()),
        };
        let TypeInner::Struct { ref members, .. } = module.types[ty].inner else {
            return Err("struct".into());
        };
        let layout = layouts[ty];
        if layout.size as usize != host.size
            || layout.alignment * 1 != host.alignment as u32
            || members.len() != host.fields.len()
        {
            return Err("struct size or alignment".into());
        }
        for (member, &(offset, scalar)) in members.iter().zip(&host.fields) {
            if member.offset as usize != offset
                || module.types[member.ty].inner
                    != (TypeInner::Vector {
                        size: VectorSize::Quad,
                        scalar,
                    })
            {
                return Err(format!("field at offset {offset}"));
            }
        }
        found = true;
    }
    if expected.is_some() && !found {
        return Err("missing parameter buffer".into());
    }

    for (index, entry) in module.entry_points.iter().enumerate() {
        let usage = info.get_entry_point(index);
        let mut actual = Vec::new();
        for (handle, global) in module.global_variables.iter() {
            if let Some(binding) = global.binding
                && !usage[handle].is_empty()
            {
                if binding.group != 0 {
                    return Err("unexpected group".into());
                }
                actual.push(binding.binding);
            }
        }
        actual.sort_unstable();
        let wanted = match entry.stage {
            ShaderStage::Vertex if expected.is_some_and(|(b, _)| b == 0) => &[0][..],
            ShaderStage::Vertex => &[],
            _ => bindings,
        };
        if actual != wanted {
            return Err(format!(
                "bindings for {}: {actual:?} expected {wanted:?}",
                entry.name
            ));
        }
    }
    Ok(())
}

#[test]
fn production_shaders_match_host_layout_and_entry_point_bindings() -> Result<(), String> {
    let yuv = layout!(YuvParams, row0, row1, row2, row3, row4);
    let p010 = layout!(P010Params, row0, row1, row2, row3, row4);
    let output = layout!(OutputParams, row0, row1, row2, row3);
    let layer = layout!(
        LayerUniforms,
        row0,
        row1,
        row2,
        row3,
        row4,
        row5,
        row6,
        row7,
        row8,
        row9,
        row10
    );

    check_shader(INPUT_YUV8_WGSL, Some((4, &yuv)), &[0, 1, 2, 3, 4, 5])?;
    check_shader(INPUT_P010_WGSL, Some((2, &p010)), &[0, 1, 2, 3])?;
    check_shader(INPUT_P010_U32_WGSL, Some((2, &p010)), &[0, 1, 2])?;
    check_shader(LAYER_WGSL, Some((0, &layer)), &[0, 1, 2, 3])?;
    for src in [OUTPUT_WGSL, OUTPUT_ATOMIC_WGSL] {
        check_shader(src, Some((1, &output)), &[0, 1, 2])?;
    }
    for src in [OUTPUT_SURFACE_NV12_WGSL, OUTPUT_SURFACE_P010_WGSL] {
        check_shader(src, Some((1, &output)), &[0, 1, 2, 3])?;
    }
    check_shader(INPUT_RGBA_WGSL, None, &[0])?;
    check_shader(OUTPUT_PREVIEW_WGSL, None, &[0])?;
    check_shader(MIPGEN_WGSL, None, &[0, 1])
}

#[test]
fn valid_wgsl_with_wrong_scalar_or_missing_resource_is_rejected() {
    let host = layout!(P010Params, row0, row1, row2, row3, row4);
    let wrong = INPUT_P010_WGSL
        .replace("row4: vec4<u32>", "row4: vec4<f32>")
        .replace("params.row4.x", "u32(params.row4.x)");
    let missing = "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }";

    assert_eq!(
        check_shader(&wrong, Some((2, &host)), &[0, 1, 2, 3]),
        Err("field at offset 64".into())
    );
    assert!(
        check_shader(missing, None, &[0]).is_err_and(|e| e.starts_with("bindings for fs_main"))
    );
}

fn check_entry_points(src: &str, expected: &[(&str, ShaderStage, [u32; 3])]) -> Result<(), String> {
    let module = naga::front::wgsl::parse_str(src).map_err(|e| e.emit_to_string(src))?;
    if module.entry_points.len() != expected.len() {
        return Err("entry point count".into());
    }

    for &(name, stage, size) in expected {
        let entry = module
            .entry_points
            .iter()
            .find(|entry| entry.name == name && entry.stage == stage)
            .ok_or_else(|| format!("missing {stage:?} entry {name}"))?;
        if stage == ShaderStage::Compute && entry.workgroup_size != size {
            return Err(format!("workgroup size for {name}"));
        }
    }

    Ok(())
}

#[test]
fn pipeline_entry_names_and_dispatch_sizes_match_wgsl() -> Result<(), String> {
    let graphics = [
        ("vs_main", ShaderStage::Vertex, [0; 3]),
        ("fs_main", ShaderStage::Fragment, [0; 3]),
    ];
    for shader in [
        INPUT_RGBA_WGSL,
        INPUT_YUV8_WGSL,
        INPUT_P010_WGSL,
        INPUT_P010_U32_WGSL,
        LAYER_WGSL,
        MIPGEN_WGSL,
        OUTPUT_PREVIEW_WGSL,
    ] {
        check_entry_points(shader, &graphics)?;
    }
    let compute = ShaderStage::Compute;
    let packed = [16, 4, 1];
    let atomic = [8, 8, 1];
    check_entry_points(
        OUTPUT_WGSL,
        &[
            ("cs_rgba8", compute, [32, 4, 1]),
            ("cs_nv12", compute, packed),
            ("cs_yuv420p10", compute, packed),
            ("cs_p010le", compute, packed),
            ("cs_yuv420p", compute, packed),
        ],
    )?;
    check_entry_points(
        OUTPUT_ATOMIC_WGSL,
        &[
            ("cs_nv12", compute, atomic),
            ("cs_yuv420p10", compute, atomic),
            ("cs_p010le", compute, atomic),
            ("cs_yuv420p", compute, atomic),
            ("cs_yuv422p10", compute, atomic),
        ],
    )?;
    check_entry_points(
        OUTPUT_SURFACE_NV12_WGSL,
        &[("cs_nv12_storage", compute, packed)],
    )?;
    check_entry_points(
        OUTPUT_SURFACE_P010_WGSL,
        &[("cs_p010_storage", compute, packed)],
    )?;

    let renamed = INPUT_RGBA_WGSL.replace("fs_main", "other_fragment");
    assert!(check_entry_points(&renamed, &graphics).is_err());
    let wrong = OUTPUT_SURFACE_NV12_WGSL.replace("workgroup_size(16, 4)", "workgroup_size(8, 8)");
    assert!(check_entry_points(&wrong, &[("cs_nv12_storage", compute, packed)]).is_err());
    Ok(())
}
