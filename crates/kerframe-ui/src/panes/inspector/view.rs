//! Inspector panel and selection-header rendering.

use super::{
    Alignment, ClipContent, Element, Fill, InspectorHost, InspectorTab, Length, Message, PanelKind,
    UiLayout, container, fonts, scrollable, style, tabs, text,
};
use iced::widget::column;

pub(crate) fn inspector_selection_header(host: &impl InspectorHost) -> Element<'_, Message> {
    let s = host.insp_tokens().ui_scale;
    let project = host.insp_snapshot().project();
    let Some(clip_id) = host.insp_primary_selected_clip() else {
        return text("No clip selected")
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST)
            .color(host.insp_tokens().ui.text_muted.to_iced())
            .into();
    };
    let Some((track, _, clip)) = project.find_clip(&clip_id) else {
        return text("Clip not found")
            .size(style::FONT_HUD * s)
            .color(host.insp_tokens().ui.text_muted.to_iced())
            .into();
    };
    let label = match &clip.content {
        ClipContent::Media { asset_id } => project
            .find_asset(asset_id)
            .map(|asset| {
                std::path::Path::new(&asset.relative_path)
                    .file_name()
                    .or_else(|| std::path::Path::new(&asset.fallback_absolute_path).file_name())
                    .map_or_else(
                        || asset_id.to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    )
            })
            .unwrap_or_else(|| asset_id.to_string()),
        ClipContent::Text(data) => {
            let snippet: String = data.text.chars().take(24).collect();
            if data.text.chars().count() > 24 {
                format!("{snippet}…")
            } else if snippet.is_empty() {
                "Text clip".to_owned()
            } else {
                snippet
            }
        }
        ClipContent::Adjustment => "Adjustment".to_owned(),
        ClipContent::Compound { compound_id } => {
            format!("Compound {compound_id}")
        }
    };
    let track_index = project
        .timeline
        .tracks
        .iter()
        .filter(|candidate| candidate.kind == track.kind)
        .position(|candidate| candidate.id == track.id)
        .map_or(0, |index| index + 1);
    let prefix = match track.kind {
        kerframe_core::TrackKind::Video => "V",
        kerframe_core::TrackKind::Audio => "A",
        kerframe_core::TrackKind::OverlayText => "T",
    };
    let multi = host.insp_selected_clip_count();
    let badge = if multi > 1 {
        format!("{multi} selected · editing primary")
    } else {
        String::new()
    };
    let mut row = iced::widget::row![
        container(
            text(label)
                .size(style::FONT_CONTROL * s)
                .font(fonts::GEIST)
                .wrapping(text::Wrapping::None)
                .color(host.insp_tokens().ui.text_primary.to_iced())
        )
        .width(Fill)
        .clip(true),
        text(format!("{prefix}{track_index}"))
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST_MONO)
            .color(host.insp_tokens().ui.text_secondary.to_iced()),
    ]
    .spacing(6. * s)
    .align_y(Alignment::Center)
    .height(Length::Fixed(18. * s));
    if !badge.is_empty() {
        row = row.push(
            iced::widget::tooltip(
                text(format!("{multi} sel"))
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST_MONO)
                    .color(host.insp_tokens().ui.warning.to_iced()),
                text(badge).size(style::FONT_HUD * s),
                iced::widget::tooltip::Position::Bottom,
            )
            .style(move |_| style::tooltip_box(host.insp_tokens())),
        );
    }
    row.into()
}

pub(crate) fn reset_inspector_editing(host: &mut impl InspectorHost) {
    host.insp_inspector_mut().clear_editing();
}

pub(crate) fn inspector_panel<'a>(
    host: &'a impl InspectorHost,
    layout: &UiLayout,
) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    let tabs: [(&str, InspectorTab); 5] = [
        ("Video", InspectorTab::Video),
        ("Color", InspectorTab::Color),
        ("Audio", InspectorTab::Audio),
        ("Effects", InspectorTab::Effects),
        ("Info", InspectorTab::FileInfo),
    ];
    let mut tab_row = iced::widget::row![]
        .spacing(2.0 * s)
        .align_y(Alignment::Center);
    for (label, tab) in tabs {
        tab_row = tab_row.push(host.insp_tab(
            label,
            layout.active_inspector_tab == tab,
            Message::SetInspectorTab(tab),
        ));
    }
    let header = host.insp_panel_header(PanelKind::Inspector, tab_row.into());
    let detail: Element<'a, Message> = match layout.active_inspector_tab {
        InspectorTab::Video => tabs::video::inspector_video_tab(host),
        InspectorTab::Color => tabs::color::inspector_color_tab(host),
        InspectorTab::Audio => tabs::audio::inspector_audio_tab(host),
        InspectorTab::Effects => tabs::effects::inspector_effects_tab(host),
        InspectorTab::FileInfo => tabs::file_info::inspector_file_info_tab(host),
    };
    let body = scrollable(
        container(detail)
            .padding(iced::Padding::from(8. * s).right(12. * s))
            .width(Fill),
    )
    .direction(scrollable::Direction::Vertical(
        scrollable::Scrollbar::new()
            .width(5. * s)
            .scroller_width(5. * s)
            .margin(2. * s),
    ))
    .width(Fill)
    .height(Fill)
    .style(|theme, status| {
        let t = host.insp_tokens();
        let mut bar = style::thin_scrollbar(t, theme, status);
        let alpha = match status {
            scrollable::Status::Dragged { .. } => 0.85,
            scrollable::Status::Hovered { .. } => 0.55,
            _ => 0.15,
        };
        bar.vertical_rail.scroller.background =
            t.ui.text_secondary.to_iced().scale_alpha(alpha).into();
        bar
    });
    container(
        column![
            header,
            container(inspector_selection_header(host))
                .padding([4. * s, 8. * s])
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(host.insp_tokens().ui.bg_panel.to_iced().into()),
                    ..Default::default()
                }),
            container(iced::widget::Space::new())
                .width(Fill)
                .height(host.insp_tokens().metrics.border_width)
                .style(|_| container::Style {
                    background: Some(host.insp_tokens().ui.border_subtle.to_iced().into()),
                    ..Default::default()
                }),
            container(body)
                .padding(iced::Padding::default().top(4. * s))
                .height(Fill)
        ]
        .height(Fill),
    )
    .width(Fill)
    .height(Fill)
    .clip(true)
    .style(|_| style::panel_container(host.insp_tokens()))
    .into()
}
