//! GPU & Render and Hardware Decode & Encode tabs.

use iced::Element;
use iced::widget::{Column, button, container, row, text};
use iced::{Alignment, Length};

use crate::fonts;
use crate::settings_modal::layout;
use crate::settings_modal::{SettingsField, SettingsMessage, SettingsModalState};
use crate::style;
use crate::theme::ThemeTokens;
use kerframe_core::{
    GpuAdapterPolicy, HwDecodeBackend, HwDecodePolicy, PreviewScale, ZeroCopyPolicy,
};

fn adapter_label<'a>(policy: &'a GpuAdapterPolicy, state: &'a SettingsModalState) -> String {
    match policy {
        GpuAdapterPolicy::AutoHighPerformance => "Auto (High Performance)".to_owned(),
        GpuAdapterPolicy::SoftwareFallback => "Software Fallback".to_owned(),
        GpuAdapterPolicy::AdapterId {
            vendor_id,
            device_id,
            name,
        } => {
            if let Some(gpu) = &state.gpu_diagnostics
                && gpu.vendor == *vendor_id
                && gpu.device == *device_id
            {
                format!("AdapterId ({vendor_id:04x}:{device_id:04x} {})", gpu.name)
            } else if name.is_empty() {
                format!("AdapterId ({vendor_id:04x}:{device_id:04x})")
            } else {
                format!("AdapterId ({vendor_id:04x}:{device_id:04x} {name})")
            }
        }
    }
}

fn adapter_options(state: &SettingsModalState) -> Vec<String> {
    let mut options = vec![
        "Auto (High Performance)".to_owned(),
        "Software Fallback".to_owned(),
    ];
    if let Some(gpu) = &state.gpu_diagnostics {
        let label = format!(
            "AdapterId ({:04x}:{:04x} {})",
            gpu.vendor, gpu.device, gpu.name
        );
        if !options.contains(&label) {
            options.push(label);
        }
    }
    let selected = adapter_label(&state.draft.hardware.gpu_adapter, state);
    if !options.contains(&selected) {
        options.push(selected);
    }
    options
}

fn hw_policy_label(policy: HwDecodePolicy) -> &'static str {
    match policy {
        HwDecodePolicy::Auto => "Auto",
        HwDecodePolicy::CpuOnly => "CPU Only",
        HwDecodePolicy::Backend(HwDecodeBackend::D3d12va) => "D3D12VA",
        HwDecodePolicy::Backend(HwDecodeBackend::D3d11va) => "D3D11VA",
        HwDecodePolicy::Backend(HwDecodeBackend::Cuda) => "CUDA",
        HwDecodePolicy::Backend(HwDecodeBackend::VideoToolbox) => "VideoToolbox",
        HwDecodePolicy::Backend(HwDecodeBackend::Vulkan) => "Vulkan",
        HwDecodePolicy::Backend(HwDecodeBackend::Vaapi) => "VAAPI",
    }
}

fn parse_hw_policy(label: &str) -> HwDecodePolicy {
    match label {
        "CPU Only" => HwDecodePolicy::CpuOnly,
        "D3D12VA" => HwDecodePolicy::Backend(HwDecodeBackend::D3d12va),
        "D3D11VA" => HwDecodePolicy::Backend(HwDecodeBackend::D3d11va),
        "CUDA" => HwDecodePolicy::Backend(HwDecodeBackend::Cuda),
        "VideoToolbox" => HwDecodePolicy::Backend(HwDecodeBackend::VideoToolbox),
        "Vulkan" => HwDecodePolicy::Backend(HwDecodeBackend::Vulkan),
        "VAAPI" => HwDecodePolicy::Backend(HwDecodeBackend::Vaapi),
        _ => HwDecodePolicy::Auto,
    }
}

const HW_POLICY_LABELS: &[&str] = &[
    "Auto",
    "CPU Only",
    "D3D12VA",
    "D3D11VA",
    "CUDA",
    "VideoToolbox",
    "Vulkan",
    "VAAPI",
];

pub(super) fn gpu_render_view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let settings = &state.draft;

    let adapter_info = if let Some(gpu) = &state.gpu_diagnostics {
        format!(
            "{} · Vendor {:#06x} · Device {:#06x} · Backend {} · {}\nTEXTURE_FORMAT_16BIT_NORM: {} · NV12 storage: {} · P010 storage: {}",
            gpu.name,
            gpu.vendor,
            gpu.device,
            gpu.backend,
            gpu.device_type,
            yes_no(gpu.texture_format_16bit_norm),
            yes_no(gpu.nv12_storage_supported),
            yes_no(gpu.p010_storage_supported),
        )
    } else {
        "GPU adapter context is not initialized yet.".to_owned()
    };
    let zero_copy = match settings.hardware.zero_copy_policy {
        ZeroCopyPolicy::Auto => "Auto (zero-copy with RAM fallback)",
        ZeroCopyPolicy::ForceZeroCopy => "Force Zero-Copy (no HW fallback)",
        ZeroCopyPolicy::ForceRamStaging => "Force RAM Staging",
    };
    let vram = format!(
        "VRAM budget: adaptive / managed by ResourceBroker; explicit limit in Cache & Storage.\nZero-copy status: {zero_copy}."
    );
    let adapter_card = layout::card(
        tokens,
        "GPU Adapter",
        "Read-only runtime adapter summary; presentation uses FIFO (vsync).",
        Column::new()
            .spacing(6.0 * s)
            .push(
                text(adapter_info)
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST_MONO)
                    .color(tokens.ui.text_primary.to_iced()),
            )
            .push(
                text(vram)
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST)
                    .color(tokens.ui.text_secondary.to_iced()),
            )
            .push(layout::row(
                tokens,
                "Present mode",
                "Surface presentation mode is fixed to FIFO; read-only.",
                container(
                    text("FIFO")
                        .size(style::FONT_CONTROL * s)
                        .font(fonts::GEIST_MONO)
                        .color(tokens.ui.text_primary.to_iced()),
                )
                .padding([4.0 * s, 10.0 * s])
                .style(|_| style::card_surface(tokens))
                .into(),
            ))
            .into(),
    );

    let options = adapter_options(state);
    let selected = adapter_label(&settings.hardware.gpu_adapter, state);
    let gpu_controls = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "GPU adapter",
            "Adapter selection is resolved before DeviceFactory; change requires a window restart.",
            layout::pick(
                tokens,
                options,
                Some(selected.clone()),
                move |choice: String| {
                    let policy = if choice == "Auto (High Performance)" {
                        GpuAdapterPolicy::AutoHighPerformance
                    } else if choice == "Software Fallback" {
                        GpuAdapterPolicy::SoftwareFallback
                    } else if choice == selected {
                        state.draft.hardware.gpu_adapter.clone()
                    } else if let Some(gpu) = &state.gpu_diagnostics {
                        GpuAdapterPolicy::AdapterId {
                            vendor_id: gpu.vendor,
                            device_id: gpu.device,
                            name: gpu.name.clone(),
                        }
                    } else {
                        GpuAdapterPolicy::AutoHighPerformance
                    };
                    SettingsMessage::SetGpuAdapter(policy)
                },
                320.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Zero-copy policy",
            "Auto prefers zero-copy with RAM fallback; Force modes restrict HW paths. Restart recommended.",
            layout::pick(
                tokens,
                vec!["Auto", "Force Zero-Copy", "Force RAM Staging"],
                Some(match settings.hardware.zero_copy_policy {
                    ZeroCopyPolicy::Auto => "Auto",
                    ZeroCopyPolicy::ForceZeroCopy => "Force Zero-Copy",
                    ZeroCopyPolicy::ForceRamStaging => "Force RAM Staging",
                }),
                |label: &'static str| {
                    SettingsMessage::SetZeroCopyPolicy(match label {
                        "Force Zero-Copy" => ZeroCopyPolicy::ForceZeroCopy,
                        "Force RAM Staging" => ZeroCopyPolicy::ForceRamStaging,
                        _ => ZeroCopyPolicy::Auto,
                    })
                },
                190.0,
            ),
        ))
        .into();

    let pipeline_status = state.pipeline_status.clone().unwrap_or_else(|| {
        "Pipeline cache is shared by preview, export and MCP renders.".to_owned()
    });
    let scrub_controls = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Dynamic scrub downscale",
            "Lower preview resolution during rapid seek gestures, then restore exact after debounce.",
            layout::toggle(
                tokens,
                settings.hardware.scrub_downscale_enabled,
                SettingsMessage::SetScrubDownscale(!settings.hardware.scrub_downscale_enabled),
            ),
        ))
        .push(layout::row(
            tokens,
            "Scrub debounce (ms)",
            "Exact-frame debounce window, range 16–1000 ms.",
            layout::text_field(
                state,
                tokens,
                SettingsField::ScrubDebounce,
                "60",
                140.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Minimum scrub scale",
            "Effective preview never drops below this scale while scrubbing.",
            layout::pick(
                tokens,
                vec!["Full", "1/2", "1/4", "1/8"],
                Some(match settings.hardware.scrub_min_scale {
                    PreviewScale::Full => "Full",
                    PreviewScale::Half => "1/2",
                    PreviewScale::Quarter => "1/4",
                    PreviewScale::Eighth => "1/8",
                }),
                |label: &'static str| {
                    SettingsMessage::SetScrubMinScale(match label {
                        "Full" => PreviewScale::Full,
                        "1/2" => PreviewScale::Half,
                        "1/4" => PreviewScale::Quarter,
                        _ => PreviewScale::Eighth,
                    })
                },
                140.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Pipeline cache",
            "Drops compiled shader/pipeline objects and transient GPU caches without touching the project.",
            row![
                button(
                    text("Reset Pipeline Cache")
                        .size(style::FONT_CONTROL * s)
                        .font(fonts::GEIST),
                )
                .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                .padding([0.0, 8.0 * s])
                .on_press(SettingsMessage::ResetPipelineCache)
                .style(move |_, status| style::button_secondary(tokens, status)),
                text(pipeline_status)
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST)
                    .color(tokens.ui.text_secondary.to_iced()),
            ]
            .spacing(8.0 * s)
            .align_y(Alignment::Center)
            .into(),
        ))
        .into();

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(adapter_card)
        .push(layout::card(
            tokens,
            "Device Policy",
            "Adapter and zero-copy policy changes show a restart banner and persist immediately.",
            gpu_controls,
        ))
        .push(layout::card(
            tokens,
            "Render & Scrub",
            "Scrub settings are pushed to the live PreviewController immediately.",
            scrub_controls,
        ))
        .into()
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

pub(super) fn hardware_view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let settings = &state.draft;
    let decode = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Hardware decode",
            "Auto, a specific backend, or CPU-only for new decode sessions.",
            layout::pick(
                tokens,
                HW_POLICY_LABELS.to_vec(),
                Some(hw_policy_label(settings.hardware.hw_decode)),
                |label: &'static str| SettingsMessage::SetHwDecode(parse_hw_policy(label)),
                190.0,
            ),
        ))
        .into();

    let mut codec_rows = Column::new().spacing(8.0 * s);
    for codec in ["h264", "hevc", "av1"] {
        let current = settings.hardware.hw_decode_by_codec.get(codec).copied();
        let selected = current.map_or("Inherit", hw_policy_label);
        let codec_owned = codec.to_owned();
        let mut options = vec!["Inherit"];
        options.extend_from_slice(HW_POLICY_LABELS);
        codec_rows = codec_rows.push(layout::row(
            tokens,
            match codec {
                "h264" => "H.264",
                "hevc" => "HEVC / H.265",
                _ => "AV1",
            },
            "Per-codec override of the hardware decode policy.",
            layout::pick(
                tokens,
                options,
                Some(selected),
                move |label: &'static str| SettingsMessage::SetHwDecodeByCodec {
                    codec: codec_owned.clone(),
                    policy: (label != "Inherit").then(|| parse_hw_policy(label)),
                },
                190.0,
            ),
        ));
    }

    let resources = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Hardware decode sessions",
            "Auto or a manual concurrency limit (>= 1).",
            layout::text_field(
                state,
                tokens,
                SettingsField::HwDecodeSessions,
                "auto",
                140.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "CPU decode threads",
            "Auto or a manual thread count (>= 1).",
            layout::text_field(
                state,
                tokens,
                SettingsField::CpuDecodeThreads,
                "auto",
                140.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "CPU export threads",
            "Auto or a manual export worker limit (>= 1).",
            layout::text_field(
                state,
                tokens,
                SettingsField::CpuExportThreads,
                "auto",
                140.0,
            ),
        ))
        .into();

    let mut probes = Column::new().spacing(4.0 * s).width(Length::Fill);
    if state.codec_probes.is_empty() {
        probes = probes.push(
            text(if state.probes_running {
                "Running codec probes…"
            } else {
                "No codec probe results yet. Run probes to validate HW/software encoders."
            })
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST)
            .color(tokens.ui.text_secondary.to_iced()),
        );
    } else {
        probes = probes.push(
            text("Encoder · Codec · Kind · Available · Measured · Reason")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(tokens.ui.text_secondary.to_iced()),
        );
        for encoder in &state.codec_probes {
            let measured = encoder
                .measured_ms
                .map_or_else(|| "—".to_owned(), |ms| format!("{ms:.1} ms"));
            let reason = encoder.reason.clone().unwrap_or_else(|| "—".to_owned());
            let status = if encoder.available { "yes" } else { "no" };
            probes = probes.push(
                text(format!(
                    "{} · {} · {:?} · {} · {} · {}",
                    encoder.id, encoder.codec, encoder.kind, status, measured, reason
                ))
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(
                    if encoder.available {
                        tokens.ui.text_primary
                    } else {
                        tokens.ui.text_muted
                    }
                    .to_iced(),
                ),
            );
        }
    }
    let probe_status = state.probes_status.clone().unwrap_or_default();
    let probes_card = Column::new()
        .spacing(8.0 * s)
        .push(probes)
        .push(layout::row(
            tokens,
            "Re-run Codec Probes",
            "Deletes encoder_cache.json and probes encoders in an isolated self-spawned worker.",
            row![
                button(
                    text(if state.probes_running {
                        "Probing…"
                    } else {
                        "Re-run Codec Probes"
                    })
                    .size(style::FONT_CONTROL * s)
                    .font(fonts::GEIST),
                )
                .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                .padding([0.0, 8.0 * s])
                .on_press(SettingsMessage::RerunCodecProbes)
                .style(move |_, status| style::button_secondary(tokens, status)),
                text(probe_status)
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST)
                    .color(tokens.ui.text_secondary.to_iced()),
            ]
            .spacing(8.0 * s)
            .align_y(Alignment::Center)
            .into(),
        ))
        .into();

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(layout::card(
            tokens,
            "Hardware Decode",
            "Policies apply to new decode sessions through ResourceBroker and MediaScheduler.",
            decode,
        ))
        .push(layout::card(
            tokens,
            "Per-Codec Overrides",
            "Overrides hw_decode for h264, hevc and av1; unsupported keys are rejected.",
            codec_rows.into(),
        ))
        .push(layout::card(
            tokens,
            "Session & Thread Limits",
            "Limits apply to new work without restarting the project.",
            resources,
        ))
        .push(layout::card(
            tokens,
            "Encoder Probes",
            "Results come from the isolated self-spawn probe worker and are cached on disk.",
            probes_card,
        ))
        .into()
}
