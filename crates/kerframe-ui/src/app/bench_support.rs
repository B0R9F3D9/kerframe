//! Repeatable explorer large-directory benchmark support.

use std::fmt;
use std::time::{Duration, Instant};

use iced::Theme;
use iced::advanced::Shell;
use iced::advanced::layout::{Layout, Limits};
use iced::advanced::renderer::Headless;
use iced::advanced::widget::Tree;
use kerframe_core::{CanvasSettings, Project};

use super::{App, EditorOptions};
use kerframe_core::AppSettings as Settings;
use kerframe_design::fonts;
use kerframe_design::theme::ThemeRegistry;

const BENCH_ENTRIES: usize = 5000;
const SCROLL_SAMPLES: usize = 101;
const STATIC_FRAMES: usize = 360;

/// Timings from one large-directory explorer benchmark run.
#[derive(Clone, Copy, Debug)]
pub struct ExplorerLargeDirectoryReport {
    pub entries: usize,
    pub listing: Duration,
    pub layout: Duration,
    pub scroll_median: Duration,
    pub scroll_p95: Duration,
    pub static_median: Duration,
    pub static_p95: Duration,
}

impl fmt::Display for ExplorerLargeDirectoryReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} entries listing {:?}, layout {:?}, scroll+redraw+draw median {:?}, p95 {:?}; static redraw+draw median {:?}, p95 {:?}",
            self.entries,
            self.listing,
            self.layout,
            self.scroll_median,
            self.scroll_p95,
            self.static_median,
            self.static_p95,
        )
    }
}

fn ensure_fonts() {
    if let Ok(mut font_system) = iced::advanced::graphics::text::font_system().write() {
        for font in fonts::EMBEDDED_FONTS {
            font_system.load_font(std::borrow::Cow::Borrowed(font));
        }
    }
}

fn benchmark_renderer() -> Result<iced::Renderer, String> {
    iced::futures::executor::block_on(iced::Renderer::new(
        fonts::GEIST,
        iced::Pixels(16.),
        Some("tiny-skia"),
    ))
    .ok_or_else(|| "missing renderer".to_owned())
}

/// Runs the explorer large-directory layout/scroll/static-frame benchmark.
pub fn run_explorer_large_directory() -> Result<ExplorerLargeDirectoryReport, String> {
    ensure_fonts();
    let mut renderer = benchmark_renderer()?;
    let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
    for index in 0..BENCH_ENTRIES {
        std::fs::write(temp.path().join(format!("OBS Recording {index}.mkv")), [])
            .map_err(|error| error.to_string())?;
    }
    let mut app = App::try_from_editor_options(
        EditorOptions {
            project: Project::new(CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("benchmark audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )
    .map_err(|error| error.to_string())?;

    let started = Instant::now();
    let snapshot = app.browser.benchmark_scan(temp.path())?;
    app.browser.benchmark_apply_scan(temp.path(), snapshot);
    let listing = started.elapsed();
    assert_eq!(app.browser.explorer_indices().len(), BENCH_ENTRIES);
    app.browser.benchmark_seed_visible_covers();

    let mut element = app.explorer(320.);
    let mut tree = Tree::new(&element);
    let limits = Limits::new(iced::Size::ZERO, iced::Size::new(320., 720.));
    let started = Instant::now();
    let node = element
        .as_widget_mut()
        .layout(&mut tree, &renderer, &limits);
    let layout = started.elapsed();
    let bounds = node.bounds();
    let style = iced::advanced::renderer::Style::default();
    let mut clipboard = iced::advanced::clipboard::Null;
    let cursor = iced::mouse::Cursor::Available(iced::Point::new(20.0, 140.0));
    let mut times = Vec::with_capacity(SCROLL_SAMPLES);
    for row in 0..SCROLL_SAMPLES {
        let started = Instant::now();
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
                delta: iced::mouse::ScrollDelta::Lines {
                    x: 0.0,
                    y: if row % 2 == 0 { -1.0 } else { 1.0 },
                },
            }),
            Layout::new(&node),
            cursor,
            &renderer,
            &mut clipboard,
            &mut shell,
            &bounds,
        );
        let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now()));
        let mut shell = Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &redraw,
            Layout::new(&node),
            cursor,
            &renderer,
            &mut clipboard,
            &mut shell,
            &bounds,
        );
        element.as_widget().draw(
            &tree,
            &mut renderer,
            &Theme::Dark,
            &style,
            Layout::new(&node),
            cursor,
            &bounds,
        );
        assert!(messages.is_empty());
        times.push(started.elapsed());
    }
    times.sort_unstable();

    let mut messages = Vec::new();
    for _ in 0..2 {
        messages.clear();
        let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(
            Instant::now() + Duration::from_secs(1),
        ));
        let mut shell = Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &redraw,
            Layout::new(&node),
            cursor,
            &renderer,
            &mut clipboard,
            &mut shell,
            &bounds,
        );
    }
    let mut static_times = Vec::with_capacity(STATIC_FRAMES);
    for _ in 0..STATIC_FRAMES {
        let started = Instant::now();
        let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now()));
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &redraw,
            Layout::new(&node),
            cursor,
            &renderer,
            &mut clipboard,
            &mut shell,
            &bounds,
        );
        element.as_widget().draw(
            &tree,
            &mut renderer,
            &Theme::Dark,
            &style,
            Layout::new(&node),
            cursor,
            &bounds,
        );
        assert!(messages.is_empty());
        static_times.push(started.elapsed());
    }
    static_times.sort_unstable();
    Ok(ExplorerLargeDirectoryReport {
        entries: BENCH_ENTRIES,
        listing,
        layout,
        scroll_median: times[50],
        scroll_p95: times[95],
        static_median: static_times[180],
        static_p95: static_times[342],
    })
}
