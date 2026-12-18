//! Native `iced` application shell wiring themes, fonts, timeline, player and meters.

use std::cell::RefCell;
use std::sync::Arc;

use iced::widget::{canvas, column, shader};
use iced::{Element, Fill, Length, Subscription, Task, Theme};
use kerframe_core::{Project, ProjectSnapshot};

use crate::fonts;
use crate::macos;
use crate::player::{MetersProgram, PlayerProgram};
use crate::settings::Settings;
use crate::theme::{
    DEFAULT_THEME_ID, ThemeOverrides, ThemeRegistry, ThemeTokens, fallback_shadcn_zinc, iced_theme,
};
use crate::timeline::{TimelineProgram, TimelineViewport};

const MAX_COLOR_SPACE_ATTEMPTS: u8 = 16;

#[derive(Clone, Debug)]
pub enum Message {
    WindowOpened(iced::window::Id),
    Frame,
    ColorSpaceChecked {
        window: iced::window::Id,
        applied: bool,
    },
}

struct TimelineKey {
    revision: u64,
    viewport: TimelineViewport,
    tokens: ThemeTokens,
}

pub struct App {
    snapshot: Arc<ProjectSnapshot>,
    tokens: ThemeTokens,
    settings: Settings,
    timeline_cache: canvas::Cache,
    timeline_key: RefCell<Option<TimelineKey>>,
    window: Option<iced::window::Id>,
    srgb_configured: bool,
    color_space_attempts: u8,
}

fn resolve_theme(registry: &ThemeRegistry, settings: &Settings) -> ThemeTokens {
    match registry.resolve(&settings.theme, &settings.theme_overrides) {
        Ok(tokens) => tokens,
        Err(error) => {
            tracing::warn!(
                theme = %settings.theme,
                %error,
                "invalid theme override; loading selected theme without overrides"
            );
            registry
                .resolve(&settings.theme, &ThemeOverrides::default())
                .unwrap_or_else(|fallback_error| {
                    tracing::warn!(
                        theme = %settings.theme,
                        %fallback_error,
                        "selected theme unavailable; falling back to default"
                    );
                    registry
                        .resolve(DEFAULT_THEME_ID, &ThemeOverrides::default())
                        .unwrap_or_else(|_| fallback_shadcn_zinc())
                })
        }
    }
}

impl App {
    /// Boots state from `settings.json`, user themes and a blank project canvas.
    #[must_use]
    pub fn boot() -> Self {
        let settings = Settings::load_or_default();
        let mut registry = ThemeRegistry::builtin();
        if let Some(dir) = crate::theme::user_themes_dir() {
            registry.load_user_dir(&dir);
        }
        Self::from_settings(settings, registry)
    }

    /// Deterministic constructor from explicit settings and a prepared theme registry.
    #[must_use]
    pub fn from_settings(settings: Settings, registry: ThemeRegistry) -> Self {
        let tokens = resolve_theme(&registry, &settings);
        let project = Project::new(kerframe_core::CanvasSettings::default());
        Self {
            snapshot: Arc::new(ProjectSnapshot::new(0, project)),
            tokens,
            settings,
            timeline_cache: canvas::Cache::new(),
            timeline_key: RefCell::new(None),
            window: None,
            srgb_configured: !cfg!(target_os = "macos"),
            color_space_attempts: 0,
        }
    }

    /// Returns the resolved theme tokens (exposed for HUD and tests).
    #[must_use]
    pub fn tokens(&self) -> &ThemeTokens {
        &self.tokens
    }

    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowOpened(window) => {
                self.window = Some(window);
                self.color_space_attempts = 0;
                if !cfg!(target_os = "macos") {
                    self.srgb_configured = true;
                    return Task::none();
                }
                self.srgb_configured = false;
                self.color_space_attempts = 1;
                macos::configure_window_task(window)
                    .map(move |applied| Message::ColorSpaceChecked { window, applied })
            }
            Message::Frame => {
                if !cfg!(target_os = "macos") || self.srgb_configured {
                    return Task::none();
                }
                if self.color_space_attempts >= MAX_COLOR_SPACE_ATTEMPTS {
                    return Task::none();
                }
                self.color_space_attempts = self.color_space_attempts.saturating_add(1);
                match self.window {
                    Some(window) => macos::configure_window_task(window)
                        .map(move |applied| Message::ColorSpaceChecked { window, applied }),
                    None => Task::none(),
                }
            }
            Message::ColorSpaceChecked { window, applied } => {
                if self.window == Some(window) && applied {
                    self.srgb_configured = true;
                } else if self.window == Some(window)
                    && self.color_space_attempts >= MAX_COLOR_SPACE_ATTEMPTS
                {
                    tracing::warn!(
                        "could not configure CAMetalLayer sRGB before first-present budget"
                    );
                }
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self) -> Element<'a, Message> {
        let viewport = TimelineViewport::new(0, 10_000_000, 1.0).unwrap_or(TimelineViewport {
            start_us: 0,
            end_us: 10_000_000,
            width: 1.0,
            track_height: 56.0,
        });
        let cache_changed = {
            let mut key = self.timeline_key.borrow_mut();
            let changed = key.as_ref().is_none_or(|previous| {
                previous.revision != self.snapshot.revision()
                    || previous.viewport != viewport
                    || previous.tokens != self.tokens
            });
            if changed {
                *key = Some(TimelineKey {
                    revision: self.snapshot.revision(),
                    viewport,
                    tokens: self.tokens.clone(),
                });
            }
            changed
        };
        if cache_changed {
            self.timeline_cache.clear();
        }
        let timeline = TimelineProgram::new(
            Arc::clone(&self.snapshot),
            self.tokens.clone(),
            viewport,
            Arc::new(|| 0),
            Arc::new(|| false),
            &self.timeline_cache,
        );
        let player = PlayerProgram::new(
            None,
            self.tokens
                .viewport_background(self.settings.lock_viewport_neutral)
                .to_iced(),
        );
        let meters = MetersProgram::new(self.tokens.clone(), Arc::new(|| None), Arc::new(|| false));
        let timeline_widget = canvas(timeline).width(Fill).height(Fill);
        let player_widget = shader(player).width(Fill).height(Fill);
        let meters_widget = canvas(meters)
            .width(Length::Fixed(220.0))
            .height(Length::Fixed(48.0));
        column![player_widget, meters_widget, timeline_widget]
            .spacing(self.tokens.metrics.panel_gap)
            .padding(self.tokens.metrics.panel_gap)
            .into()
    }

    fn theme(&self) -> Theme {
        iced_theme(&self.tokens)
    }

    fn subscription(&self) -> Subscription<Message> {
        let window_open = iced::window::open_events().map(Message::WindowOpened);
        let color_space = if cfg!(target_os = "macos")
            && !self.srgb_configured
            && self.color_space_attempts < MAX_COLOR_SPACE_ATTEMPTS
        {
            iced::window::frames().map(|_| Message::Frame)
        } else {
            Subscription::none()
        };
        Subscription::batch([window_open, color_space])
    }
}

/// Runs the native Kerframe editor window on the `iced_wgpu` backend.
pub fn run() -> iced::Result {
    let mut application = iced::application(
        || (App::boot(), Task::none()),
        |state: &mut App, message: Message| state.update(message),
        App::view,
    )
    .theme(|state: &App| state.theme())
    .subscription(|state: &App| state.subscription())
    .title("Kerframe");
    for bytes in fonts::EMBEDDED_FONTS {
        application = application.font(bytes);
    }
    application.run()
}

#[cfg(test)]
mod tests {
    use iced::widget::canvas;
    use kerframe_core::ClipId;

    use super::{App, resolve_theme};
    use crate::settings::Settings;
    use crate::theme::{HexColor, ThemeOverrides, ThemeRegistry};
    use crate::timeline::{TimelineProgram, TimelineViewport};

    #[test]
    fn app_from_default_settings_is_deterministic() {
        let app = App::from_settings(Settings::default(), ThemeRegistry::builtin());
        assert_eq!(app.settings().schema_version, 1);
        assert_eq!(app.tokens().id, "shadcn-zinc");
    }

    #[test]
    fn app_loads_theme_from_settings_file_in_tempdir() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        let settings = Settings {
            theme: "catppuccin-latte".to_owned(),
            lock_viewport_neutral: false,
            ..Settings::default()
        };
        settings.save_to(&path)?;
        let loaded = Settings::load_from(&path)?;
        let app = App::from_settings(loaded, ThemeRegistry::builtin());
        assert_eq!(app.tokens().id, "catppuccin-latte");
        assert!(!app.settings().lock_viewport_neutral);
        Ok(())
    }

    #[test]
    fn app_resolves_settings_overrides_and_falls_back_on_broken_override()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let mut settings = Settings {
            theme: "shadcn-zinc".to_owned(),
            ..Settings::default()
        };
        settings
            .theme_overrides
            .values
            .insert("nle.playhead".to_owned(), "#00ff00".to_owned());
        let tokens = resolve_theme(&registry, &settings);
        assert_eq!(tokens.nle.playhead, HexColor::new(0, 255, 0));

        let broken = Settings {
            theme: "catppuccin-latte".to_owned(),
            theme_overrides: ThemeOverrides {
                values: [("nle.unknown".to_owned(), "#ff0000".to_owned())].into(),
            },
            ..Settings::default()
        };
        let fallback = resolve_theme(&registry, &broken);
        assert_eq!(fallback.id, "catppuccin-latte");
        assert_ne!(fallback.nle.playhead, HexColor::new(255, 0, 0));
        Ok(())
    }

    #[test]
    fn timeline_program_borrows_shared_cache_and_updates_view()
    -> Result<(), Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let tokens = registry.resolve("shadcn-zinc", &ThemeOverrides::default())?;
        let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
        let snapshot = std::sync::Arc::new(kerframe_core::ProjectSnapshot::new(
            1,
            kerframe_core::Project::new(kerframe_core::CanvasSettings::default()),
        ));
        let cache = canvas::Cache::new();
        let mut program = TimelineProgram::new(
            snapshot,
            tokens,
            viewport,
            std::sync::Arc::new(|| 0),
            std::sync::Arc::new(|| false),
            &cache,
        );
        program.set_selection(Some(ClipId::from("missing")));
        Ok(())
    }
}
