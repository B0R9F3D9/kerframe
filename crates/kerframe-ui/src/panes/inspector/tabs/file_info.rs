//! File Info inspector tab: asset metadata, stream details, cache state and project summary.

use super::super::InspectorHost;
use std::path::{Path, PathBuf};

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Element, Fill, Length};
use kerframe_core::{
    Asset, AssetId, AssetMetadata, AssetStatus, ClipContent, PixelFormat, Project,
};

use super::super::model::HexColorTarget;
use super::super::{
    clip_type_label, color_matrix, color_primaries, color_range, transfer_function,
};
use crate::protocol::Message;
use kerframe_design::widgets::elided::{ElidedText, TooltipConfig};
use kerframe_design::{fonts, style};

use super::{hex_color_row, info_row};
pub(crate) fn inspector_file_info_tab<'a>(host: &'a impl InspectorHost) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    let project = host.insp_snapshot().project();
    let selected_clip = host
        .insp_primary_selected_clip()
        .and_then(|id| project.find_clip(&id).map(|found| (id, found)));
    if let Some((clip_id, (track, _, clip))) = selected_clip {
        if let ClipContent::Media { asset_id } = &clip.content {
            if let Some(asset) = project.assets.get(asset_id) {
                return asset_info(host, asset_id, asset, s);
            }
            return column![
                info_row(host, "Asset", asset_id.to_string(), None),
                info_row(
                    host,
                    "Status",
                    "Missing from project",
                    Some(host.insp_tokens().ui.danger.to_iced())
                ),
            ]
            .spacing(3. * s)
            .width(Fill)
            .into();
        }
        let mut rows: Vec<Element<'a, Message>> = vec![
            info_row(host, "Clip", clip_id.to_string(), None),
            info_row(host, "Track", track.name.clone(), None),
            info_row(host, "Type", clip_type_label(clip), None),
            info_row(
                host,
                "Start",
                format!("{:.3} s", clip.timeline_start as f64 / 1e6),
                None,
            ),
            info_row(
                host,
                "End",
                format!("{:.3} s", clip.timeline_end() as f64 / 1e6),
                None,
            ),
            info_row(
                host,
                "Duration",
                format!("{:.3} s", clip.duration as f64 / 1e6),
                None,
            ),
            info_row(
                host,
                "Source In",
                format!("{:.3} s", clip.source_in as f64 / 1e6),
                None,
            ),
        ];
        if let Some(data) = clip.text() {
            rows.push(info_row(host, "Text", data.text.clone(), None));
            rows.push(info_row(
                host,
                "Font size",
                format!("{:.3}", data.style.font_size),
                None,
            ));
            rows.push(hex_color_row(
                host,
                "Text Color",
                HexColorTarget::Text(clip_id),
                data.style.color,
            ));
        }
        return column(rows).spacing(3. * s).width(Fill).into();
    }
    if host.insp_layout().active_left_tab == crate::LeftTab::Media
        && let Some(asset_id) = host.insp_asset_selection()
        && let Some(asset) = project.assets.get(asset_id)
    {
        return asset_info(host, asset_id, asset, s);
    }
    project_info(host, project, s)
}

fn project_info<'a>(
    host: &'a impl InspectorHost,
    project: &Project,
    s: f32,
) -> Element<'a, Message> {
    let c = &project.canvas;
    let rows: Vec<Element<'a, Message>> = vec![
        section_label(host, "Project", s),
        info_row(host, "Name", project.metadata.name.clone(), None),
        info_row(
            host,
            "Resolution",
            format!("{}×{}", c.width, c.height),
            None,
        ),
        info_row(
            host,
            "Frame rate",
            format!("{} fps", crate::format::fps(c.fps)),
            None,
        ),
        info_row(
            host,
            "Audio",
            crate::format::sample_rate_khz(c.sample_rate),
            None,
        ),
        info_row(host, "Color space", format!("{:?}", c.color_space), None),
        info_row(host, "Assets", project.assets.len().to_string(), None),
        info_row(
            host,
            "Tracks",
            project.timeline.tracks.len().to_string(),
            None,
        ),
        info_row(host, "Bins", project.bins.len().to_string(), None),
        info_row(
            host,
            "Path",
            host.insp_project_path()
                .as_ref()
                .map_or_else(|| "Unsaved".to_owned(), |path| path.display().to_string()),
            None,
        ),
    ];
    column(rows).spacing(3. * s).width(Fill).into()
}
fn asset_info<'a>(
    host: &'a impl InspectorHost,
    asset_id: &'a AssetId,
    asset: &'a Asset,
    s: f32,
) -> Element<'a, Message> {
    let metadata = &asset.metadata;
    let path = asset_display_path(host, asset);
    let name = Path::new(&asset.relative_path)
        .file_name()
        .or_else(|| Path::new(&asset.fallback_absolute_path).file_name())
        .map_or_else(
            || asset_id.to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
    let online = asset.status == AssetStatus::Online;
    let status_color = if online {
        host.insp_tokens().ui.success.to_iced()
    } else {
        host.insp_tokens().ui.danger.to_iced()
    };
    let mut rows: Vec<Element<'a, Message>> = vec![
        section_label(host, "Asset", s),
        info_row(host, "Name", name, None),
        row![
            info_row(
                host,
                "Status",
                if online { "Online" } else { "Missing Media" },
                Some(status_color),
            ),
            if !online {
                host.insp_compact_button("Relink", false, Message::RelinkMissingMedia)
            } else {
                container(text("")).into()
            },
        ]
        .spacing(4. * s)
        .align_y(Alignment::Center)
        .into(),
        path_row(host, "Path", path.display().to_string(), path.clone(), s),
        info_row(
            host,
            "Kind",
            match asset.kind {
                kerframe_core::AssetKind::Video => "Video",
                kerframe_core::AssetKind::Audio => "Audio",
                kerframe_core::AssetKind::Image => "Image",
                kerframe_core::AssetKind::ImageSequence => "Image Sequence",
                kerframe_core::AssetKind::Lut => "LUT",
            },
            None,
        ),
        info_row(
            host,
            "Duration",
            format!("{:.3} s", metadata.duration_us as f64 / 1e6),
            None,
        ),
    ];
    let has_video = metadata.width > 0
        || metadata.height > 0
        || metadata.video_codec.is_some()
        || metadata.pixel_format != PixelFormat::Unknown;
    if has_video {
        rows.extend(asset_video_format_rows(host, metadata, s));
        rows.extend(asset_color_rows(host, metadata));
    }
    rows.extend(asset_audio_rows(host, metadata, s));
    rows.extend(asset_cache_rows(host, asset_id, asset, s));
    column(rows).spacing(3. * s).width(Fill).into()
}

fn asset_video_format_rows<'a>(
    host: &'a impl InspectorHost,
    metadata: &AssetMetadata,
    s: f32,
) -> Vec<Element<'a, Message>> {
    let mut rows = vec![
        section_label(host, "Video", s),
        info_row(
            host,
            "Resolution",
            format!("{}×{}", metadata.width, metadata.height),
            None,
        ),
    ];
    if metadata.sar.num != metadata.sar.den {
        rows.push(info_row(
            host,
            "SAR",
            format!("{}:{}", metadata.sar.num, metadata.sar.den),
            None,
        ));
    }
    rows.push(info_row(
        host,
        "Frame rate",
        metadata
            .fps
            .map_or_else(|| "—".to_owned(), crate::format::fps),
        None,
    ));
    rows.push(info_row(
        host,
        "Scan",
        if metadata.is_vfr { "VFR" } else { "CFR" },
        None,
    ));
    rows.push(info_row(
        host,
        "Codec",
        metadata
            .video_codec
            .clone()
            .unwrap_or_else(|| "—".to_owned()),
        None,
    ));
    rows.push(info_row(
        host,
        "Pixel",
        metadata.pixel_format.as_str().to_owned(),
        None,
    ));
    rows.push(info_row(
        host,
        "Bit depth",
        if metadata.color.bit_depth == 0 {
            "—".to_owned()
        } else {
            format!("{}-bit", metadata.color.bit_depth)
        },
        None,
    ));
    rows.push(info_row(
        host,
        "Alpha",
        if metadata.has_alpha || metadata.pixel_format.is_alpha() {
            "Yes"
        } else {
            "No"
        },
        None,
    ));
    rows.push(info_row(
        host,
        "Rotation",
        format!("{}°", metadata.rotation_deg),
        None,
    ));
    rows
}

fn asset_color_rows<'a>(
    host: &'a impl InspectorHost,
    metadata: &AssetMetadata,
) -> Vec<Element<'a, Message>> {
    vec![
        section_label(host, "Color", host.insp_tokens().ui_scale),
        info_row(host, "Primaries", color_primaries(metadata.color), None),
        info_row(host, "Transfer", transfer_function(metadata.color), None),
        info_row(host, "Matrix", color_matrix(metadata.color), None),
        info_row(host, "Range", color_range(metadata.color), None),
    ]
}

fn asset_audio_rows<'a>(
    host: &'a impl InspectorHost,
    metadata: &AssetMetadata,
    s: f32,
) -> Vec<Element<'a, Message>> {
    let mut rows = vec![section_label(host, "Audio Streams", s)];
    if metadata.audio_streams.is_empty() {
        rows.push(info_row(host, "Streams", "None", None));
    }
    for stream in &metadata.audio_streams {
        rows.push(info_row(
            host,
            format!("#{}", stream.stream_index),
            format!(
                "{} | {} kHz | {} ch | {}",
                if stream.codec.is_empty() {
                    "—"
                } else {
                    stream.codec.as_str()
                }
                .to_ascii_uppercase(),
                f64::from(stream.sample_rate) / 1000.,
                stream.channels,
                stream.language.as_deref().unwrap_or("—")
            ),
            None,
        ));
    }
    rows
}

fn asset_cache_rows<'a>(
    host: &'a impl InspectorHost,
    asset_id: &AssetId,
    asset: &Asset,
    s: f32,
) -> Vec<Element<'a, Message>> {
    let metadata = &asset.metadata;
    let cache = host.insp_asset_cache_status(asset_id);
    vec![
        section_label(host, "Cache", s),
        info_row(
            host,
            ".peaks",
            if cache.peaks_pending {
                "pending"
            } else if cache.peaks_cached {
                "cached"
            } else {
                "on demand"
            },
            None,
        ),
        info_row(
            host,
            ".tpack",
            if cache.thumbnails_pending {
                "pending"
            } else if cache.thumbnails_cached {
                "cached"
            } else {
                "on demand"
            },
            None,
        ),
        info_row(
            host,
            ".conform",
            if metadata.audio_streams.is_empty() {
                "n/a"
            } else {
                "on demand"
            },
            None,
        ),
        info_row(
            host,
            "Proxy",
            if host.insp_proxy_assets().contains(asset_id) {
                "active"
            } else {
                "none"
            },
            None,
        ),
    ]
}

fn path_row<'a>(
    host: &'a impl InspectorHost,
    key: &'a str,
    full: String,
    path: PathBuf,
    s: f32,
) -> Element<'a, Message> {
    let tooltip = TooltipConfig::new(
        fonts::GEIST_MONO,
        style::FONT_HUD * s,
        host.insp_tokens().ui.text_primary.to_iced(),
        style::tooltip_box(host.insp_tokens()),
        4.0 * s,
        4.0 * s,
    );
    row![
        text(key)
            .size(style::FONT_HUD * s)
            .width(Length::Fixed(84. * s))
            .wrapping(text::Wrapping::None)
            .color(host.insp_tokens().ui.text_muted.to_iced()),
        container(
            ElidedText::new(
                full,
                style::FONT_HUD * s,
                fonts::GEIST_MONO,
                host.insp_tokens().ui.text_primary.to_iced(),
            )
            .with_tooltip(tooltip)
        )
        .width(Fill)
        .clip(true),
        button(
            text("Reveal")
                .size(style::FONT_HUD * s)
                .color(host.insp_tokens().ui.text_secondary.to_iced()),
        )
        .height(Length::Fixed(18. * s))
        .padding([0., 4. * s])
        .on_press(Message::InspectorReveal(path))
        .style(move |_, status| style::button_ghost(host.insp_tokens(), status)),
    ]
    .spacing(4. * s)
    .align_y(Alignment::Center)
    .height(Length::Fixed(18. * s))
    .into()
}
fn section_label(
    host: &impl InspectorHost,
    label: impl Into<String>,
    s: f32,
) -> Element<'static, Message> {
    let label: String = label.into();
    text(label)
        .size(style::FONT_HUD * s)
        .font(fonts::GEIST_MONO)
        .color(host.insp_tokens().ui.text_muted.to_iced())
        .into()
}
fn asset_display_path(host: &impl InspectorHost, asset: &Asset) -> PathBuf {
    let relative = Path::new(&asset.relative_path);
    if relative.is_absolute() {
        return relative.to_path_buf();
    }
    if let Some(dir) = host.insp_project_dir() {
        return dir.join(relative);
    }
    if !asset.fallback_absolute_path.is_empty() {
        return PathBuf::from(&asset.fallback_absolute_path);
    }
    relative.to_path_buf()
}
