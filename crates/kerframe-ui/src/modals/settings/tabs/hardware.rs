use super::super::widgets::loading;
use super::{
    F, Fill, M, Page, View, action, choices, container, divider, fonts, input, pick, reset, row,
    segments, style, text, toggle, unit,
};
use iced::Length::FillPortion;
use kerframe_core::export::{EncoderInfo, EncoderKind};
use kerframe_core::settings::{
    GpuAdapterPolicy as Adapter, HwDecodeBackend as Backend, HwDecodePolicy as Policy,
    PreviewScale as Scale, ZeroCopyPolicy as Zero,
};
use kerframe_design::icons::Icon;

pub(crate) fn gpu(p: &mut Page<'_>) {
    let adapters = gpu_adapters(p);
    gpu_device_policy(p, adapters);
    gpu_preview_policy(p);
    gpu_maintenance(p);
}

fn gpu_adapters(p: &mut Page<'_>) -> Vec<String> {
    let (a, t) = (p.a, p.t);
    let s = t.ui_scale;
    p.group("Active GPU");
    let mut adapters = vec![
        "Auto (High Performance)".to_owned(),
        "Software Fallback".into(),
    ];
    if let Some(g) = &a.gpu_diagnostics {
        adapters.push(g.name.clone());
        if p.matches(&g.name, &g.backend, "graphics card nv12 p010 16-bit") {
            let mut features = row![].spacing(18. * s);
            for (name, on) in [
                ("16-bit Norm", g.texture_format_16bit_norm),
                ("NV12 Storage", g.nv12_storage_supported),
                ("P010 Storage", g.p010_storage_supported),
            ] {
                features = features.push(
                    row![
                        (if on { Icon::CircleCheck } else { Icon::CircleX })
                            .view(13. * s)
                            .color(if on { t.ui.success } else { t.ui.text_muted }.to_iced()),
                        text(name).size(12. * s)
                    ]
                    .align_y(iced::Center)
                    .spacing(4. * s),
                );
            }
            p.push(
                container(
                    iced::widget::column![
                        row![
                            text(&g.name).width(Fill).size(15. * s),
                            text(format!(
                                "{}   |   {}",
                                g.backend,
                                g.device_type.trim_end_matches("Gpu")
                            ))
                            .size(12. * s)
                        ],
                        features
                            .push(
                                text(match a.boot_hardware.zero_copy_policy {
                                    Zero::Auto => "Zero-copy (Auto)",
                                    Zero::ForceZeroCopy => "Zero-copy (Forced)",
                                    Zero::ForceRamStaging => "RAM staging",
                                })
                                .size(12. * s)
                                .color(t.ui.text_secondary.to_iced())
                            )
                            .wrap()
                    ]
                    .spacing(10. * s),
                )
                .padding(12. * s)
                .width(Fill)
                .style(|_| style::card_surface(t))
                .into(),
            );
        }
    }
    adapters
}

fn gpu_device_policy(p: &mut Page<'_>, mut adapters: Vec<String>) {
    let (a, t) = (p.a, p.t);
    let h = &a.draft.hardware;
    let d = p.defaults.hardware.clone();
    p.group("Device Policy");
    let selected = match &h.gpu_adapter {
        Adapter::AutoHighPerformance => adapters[0].clone(),
        Adapter::SoftwareFallback => adapters[1].clone(),
        Adapter::AdapterId { name, .. } => name.clone(),
    };
    if !adapters.contains(&selected) {
        adapters.push(selected.clone());
    }
    p.row(
        "GPU adapter",
        "Choose the graphics device for editing and playback.",
        "graphics",
        (h.gpu_adapter != d.gpu_adapter).then_some(M::SetGpuAdapter(d.gpu_adapter)),
        pick(
            t,
            adapters,
            selected,
            move |v| {
                M::SetGpuAdapter(match v.as_str() {
                    "Auto (High Performance)" => Adapter::AutoHighPerformance,
                    "Software Fallback" => Adapter::SoftwareFallback,
                    _ => a
                        .gpu_diagnostics
                        .as_ref()
                        .filter(|g| g.name == v)
                        .map_or_else(
                            || h.gpu_adapter.clone(),
                            |g| Adapter::AdapterId {
                                vendor_id: g.vendor,
                                device_id: g.device,
                                name: v,
                            },
                        ),
                })
            },
            240.,
        ),
    );
    p.row(
        "Zero-copy policy",
        "Choose how decoded frames reach the GPU.",
        "ram staging",
        reset(h.zero_copy_policy, d.zero_copy_policy, M::SetZeroCopyPolicy),
        choices(
            t,
            vec![
                ("Auto (Recommended)", Zero::Auto),
                ("Force Zero-Copy", Zero::ForceZeroCopy),
                ("Force RAM Staging", Zero::ForceRamStaging),
            ],
            h.zero_copy_policy,
            M::SetZeroCopyPolicy,
        ),
    );
}

fn gpu_preview_policy(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let s = t.ui_scale;
    let h = &a.draft.hardware;
    let d = p.defaults.hardware.clone();
    p.group("Preview & Scrubbing");
    let on = h.scrub_downscale_enabled;
    p.row(
        "Dynamic scrub downscale",
        "Lower preview resolution while dragging the playhead.",
        "",
        reset(on, d.scrub_downscale_enabled, M::SetScrubDownscale),
        toggle(t, on, M::SetScrubDownscale),
    );
    let disabled = || {
        text("Downscale off")
            .size(12. * s)
            .color(t.ui.text_muted.to_iced())
            .into()
    };
    p.field(
        "Scrub settle delay",
        "Wait 16–1000 ms before restoring full quality.",
        "debounce",
        F::ScrubDebounce,
        if on {
            unit(a, t, F::ScrubDebounce, "ms")
        } else {
            disabled()
        },
    );
    p.row(
        "Minimum scrub resolution",
        "Limit how far the preview can scale down.",
        "",
        reset(h.scrub_min_scale, d.scrub_min_scale, M::SetScrubMinScale),
        if on {
            segments(
                t,
                [
                    ("Full", Scale::Full),
                    ("1/2", Scale::Half),
                    ("1/4", Scale::Quarter),
                    ("1/8", Scale::Eighth),
                ],
                h.scrub_min_scale,
                M::SetScrubMinScale,
            )
        } else {
            disabled()
        },
    );
}

fn gpu_maintenance(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    p.group("Maintenance");
    p.row(
        "Shader & pipeline cache",
        a.pipeline_status
            .as_deref()
            .unwrap_or("Rebuild cached graphics pipelines on next use."),
        "reset",
        None,
        action(t, "Reset Cache", Some(M::ResetPipelineCache), false),
    );
}

pub(crate) fn decode(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let h = &a.draft.hardware;
    let s = t.ui_scale;
    p.group("Decoding");
    let options = vec![
        ("Auto", Policy::Auto),
        #[cfg(target_os = "windows")]
        ("D3D12VA", Policy::Backend(Backend::D3d12va)),
        #[cfg(target_os = "windows")]
        ("D3D11VA", Policy::Backend(Backend::D3d11va)),
        #[cfg(target_os = "macos")]
        ("VideoToolbox", Policy::Backend(Backend::VideoToolbox)),
        #[cfg(target_os = "linux")]
        ("VAAPI", Policy::Backend(Backend::Vaapi)),
        #[cfg(not(target_os = "macos"))]
        ("CUDA", Policy::Backend(Backend::Cuda)),
        ("Vulkan", Policy::Backend(Backend::Vulkan)),
        ("CPU Only", Policy::CpuOnly),
    ];
    p.row(
        "Hardware decoding",
        "Choose how to decode source video.",
        "gpu cuda vaapi",
        reset(h.hw_decode, p.defaults.hardware.hw_decode, M::SetHwDecode),
        choices(t, options.clone(), h.hw_decode, M::SetHwDecode),
    );
    for (codec, title) in [("h264", "H.264"), ("hevc", "HEVC (H.265)"), ("av1", "AV1")] {
        let current = h.hw_decode_by_codec.get(codec).copied();
        let mut list = vec![("Inherit", None)];
        list.extend(options.iter().map(|(k, v)| (*k, Some(*v))));
        let set = move |policy| M::SetHwDecodeByCodec {
            codec: codec.into(),
            policy,
        };
        p.row(
            title,
            "",
            "codec override",
            current.map(|_| set(None)),
            choices(t, list, current, set),
        );
    }
    for (f, name, desc) in [
        (
            F::HwDecodeSessions,
            "Max HW decode sessions",
            "Limit simultaneous hardware decoders.",
        ),
        (
            F::CpuDecodeThreads,
            "CPU decode threads",
            "Limit CPU use while reading video.",
        ),
        (
            F::CpuExportThreads,
            "CPU export threads",
            "Limit CPU use while exporting.",
        ),
    ] {
        if f == F::CpuDecodeThreads {
            p.group("CPU Threading");
        }
        let manual = a.text(f) != "auto";
        let mode = if f == F::HwDecodeSessions {
            "Custom"
        } else {
            "Manual"
        };
        let mut control = row![pick(
            t,
            vec!["Auto", mode],
            if manual { mode } else { "Auto" },
            move |v| M::TextChanged(f, if v == "Auto" { "auto" } else { "1" }.into()),
            110.
        )]
        .spacing(8. * s);
        if manual {
            control = control.push(input(a, t, f, "", 80.));
        }
        p.field(name, desc, "", f, control.into());
    }
    encoders(p);
}
fn codec_label(codec: &str) -> &str {
    match codec {
        "h264" | "avc" => "H.264",
        "hevc" | "h265" => "HEVC",
        "av1" => "AV1",
        "prores" => "ProRes",
        "dnxhr" | "dnxhd" => "DNxHR",
        "vp9" => "VP9",
        _ => codec,
    }
}
fn encoders(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let s = t.ui_scale;
    p.group("Detected Encoders");
    let run = if a.probes_running {
        super::super::widgets::busy(t, a, "Probing…")
    } else {
        action(t, "Re-run Probes", Some(M::RerunCodecProbes), false)
    };
    p.row(
        "Encoder availability",
        a.probes_status
            .as_deref()
            .unwrap_or("Check video encoders on this computer."),
        "probes",
        None,
        run,
    );
    let mut list: Vec<_> = a.codec_probes.iter().collect();
    list.sort_by_key(|e| {
        (
            e.kind != EncoderKind::Hardware,
            codec_label(&e.codec),
            e.id.as_str(),
        )
    });
    let mut first = true;
    for e in list {
        let codec = codec_label(&e.codec);
        let kind = if e.kind == EncoderKind::Hardware {
            "Hardware"
        } else {
            "Software"
        };
        if !p.matches(&e.id, codec, kind) {
            continue;
        }
        if first {
            first = false;
            let heading =
                |name: &'static str| text(name).size(11. * s).color(t.ui.text_muted.to_iced());
            p.push(
                row![
                    heading("Encoder").width(FillPortion(3)),
                    heading("Codec").width(FillPortion(2)),
                    heading("Type").width(FillPortion(2)),
                    heading("Status")
                        .width(FillPortion(3))
                        .align_x(iced::alignment::Horizontal::Right)
                ]
                .width(Fill)
                .padding([9. * s, 6. * s])
                .into(),
            );
            p.push(divider(t, false));
        }
        encoder_row(p, e, s);
    }
    if a.probes_running && a.codec_probes.is_empty() && p.query.is_empty() {
        p.push(super::super::widgets::busy(t, a, "Loading…"));
    }
}

fn encoder_row(p: &mut Page<'_>, e: &EncoderInfo, s: f32) {
    let e = e.clone();
    let (a, t) = (p.a, p.t);
    let codec = codec_label(&e.codec).to_owned();
    let kind = if e.kind == EncoderKind::Hardware {
        "Hardware"
    } else {
        "Software"
    };
    let (icon, status, color) = if a.probes_running {
        (loading(a), "Loading…".to_owned(), t.ui.text_secondary)
    } else if e.available {
        (
            Icon::CircleCheck,
            e.measured_ms.map_or_else(
                || "Available".into(),
                |ms| format!("Available | {ms:.1} ms"),
            ),
            t.ui.success,
        )
    } else {
        (Icon::CircleX, "Unavailable".into(), t.ui.danger)
    };
    let status = row![
        icon.view(13. * s).color(color.to_iced()),
        text(status).size(12. * s).color(color.to_iced())
    ]
    .align_y(iced::Center)
    .spacing(4. * s);

    let badge: View<'_> = if !a.probes_running
        && !e.available
        && let Some(reason) = &e.reason
    {
        iced::widget::tooltip(
            status,
            text(reason.clone()).width(340. * s).size(11.5 * s),
            iced::widget::tooltip::Position::Top,
        )
        .style(move |_| style::tooltip_box(t))
        .into()
    } else {
        status.into()
    };
    let line = row![
        text(e.id.clone())
            .font(fonts::GEIST_MONO)
            .size(12. * s)
            .width(FillPortion(3)),
        text(codec).size(12. * s).width(FillPortion(2)),
        text(kind).size(12. * s).width(FillPortion(2)),
        container(badge).align_right(FillPortion(3))
    ]
    .width(Fill)
    .align_y(iced::Alignment::Center)
    .padding([8. * s, 6. * s]);
    let hovered = a.hovered_encoder.as_ref() == Some(&e.id);
    let line = container(line).style(move |_| container::Style {
        background: hovered.then(|| t.ui.bg_hover.to_iced().into()),
        ..Default::default()
    });
    p.push(
        iced::widget::mouse_area(line)
            .on_enter(M::HoverEncoder(Some(e.id)))
            .on_exit(M::HoverEncoder(None))
            .into(),
    );
    p.push(divider(t, false));
}
