//! Embedded Geist / Geist Mono fonts with Inter / JetBrains Mono fallbacks.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};

use iced::Font;

pub const GEIST_BYTES: &[u8] = include_bytes!("../../../assets/fonts/Geist-Regular.ttf");
pub const GEIST_MONO_BYTES: &[u8] = include_bytes!("../../../assets/fonts/GeistMono-Regular.ttf");
pub const INTER_BYTES: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
pub const JETBRAINS_MONO_BYTES: &[u8] =
    include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

pub const GEIST: Font = Font::with_name("Geist");
pub const GEIST_MONO: Font = Font::with_name("Geist Mono");
pub const FALLBACK_SANS: Font = Font::with_name("Inter");
pub const FALLBACK_MONO: Font = Font::with_name("JetBrains Mono");

/// Font bytes loaded by `iced::application(...).font(...)` at startup.
pub const EMBEDDED_FONTS: [&[u8]; 4] = [
    GEIST_BYTES,
    GEIST_MONO_BYTES,
    INTER_BYTES,
    JETBRAINS_MONO_BYTES,
];

/// Loads all embedded fonts through the Iced runtime.
pub fn load_tasks() -> Vec<iced::Task<Result<(), iced::font::Error>>> {
    EMBEDDED_FONTS.into_iter().map(iced::font::load).collect()
}

type SystemFontScan = Arc<dyn Fn() + Send + Sync>;
type SystemFontsLoaded = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Default)]
struct NotifyState {
    done: bool,
    waker: Option<Waker>,
}

/// Minimal completion notification for the system-font subscription.
#[derive(Default)]
pub struct FontNotify {
    state: std::sync::Mutex<NotifyState>,
}

impl FontNotify {
    #[must_use]
    pub fn notified(&self) -> FontNotified<'_> {
        FontNotified { notify: self }
    }

    fn complete(&self) {
        let waker = match self.state.lock() {
            Ok(mut state) => {
                state.done = true;
                state.waker.take()
            }
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                state.done = true;
                state.waker.take()
            }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

pub struct FontNotified<'a> {
    notify: &'a FontNotify,
}

impl Future for FontNotified<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = match self.notify.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.done {
            state.done = false;
            return Poll::Ready(());
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Starts the background system-font scan once per app and notifies the UI when the
/// process-wide `cosmic_text::FontSystem` has published the system font database.
pub struct SystemFontLoader {
    started: AtomicBool,
    done: AtomicBool,
    notify: Arc<FontNotify>,
    scan: SystemFontScan,
    loaded: SystemFontsLoaded,
}

impl Default for SystemFontLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemFontLoader {
    pub fn new() -> Self {
        Self::with_scan_and_loaded(
            iced_wgpu::graphics::text::load_system_fonts,
            iced_wgpu::graphics::text::system_fonts_loaded,
        )
    }

    fn with_scan_and_loaded(
        scan: impl Fn() + Send + Sync + 'static,
        loaded: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            started: AtomicBool::new(false),
            done: AtomicBool::new(false),
            notify: Arc::new(FontNotify::default()),
            scan: Arc::new(scan),
            loaded: Arc::new(loaded),
        }
    }

    /// Spawns the system-font scan thread once; repeated calls are no-ops.
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        if (self.loaded)() {
            self.complete();
            return;
        }
        let loader = Arc::clone(self);
        let scan = Arc::clone(&self.scan);
        let spawned = std::thread::Builder::new()
            .name("kerframe-system-fonts".to_owned())
            .spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (scan)()));
                loader.complete();
            });
        if spawned.is_err() {
            self.complete();
        }
    }

    fn complete(&self) {
        self.done.store(true, Ordering::Release);
        self.notify.complete();
    }

    /// Consumes the completion flag once so the subscription emits a single wake.
    pub fn take_done(&self) -> bool {
        self.done.swap(false, Ordering::AcqRel)
    }

    pub fn subscribe_notify(&self) -> Arc<FontNotify> {
        Arc::clone(&self.notify)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::{
        EMBEDDED_FONTS, FALLBACK_MONO, FALLBACK_SANS, GEIST, GEIST_MONO, SystemFontLoader,
    };

    #[test]
    fn embedded_fonts_are_present_and_named() {
        for bytes in EMBEDDED_FONTS {
            assert!(bytes.len() > 1_000);
        }
        assert_ne!(GEIST, GEIST_MONO);
        assert_ne!(FALLBACK_SANS, FALLBACK_MONO);
    }

    #[test]
    fn embedded_fonts_shape_basic_cyrillic() {
        use cosmic_text::fontdb::{Family, Query, Stretch, Style, Weight};
        use iced_wgpu::graphics::text::cosmic_text;

        let mut db = cosmic_text::fontdb::Database::new();
        for bytes in EMBEDDED_FONTS {
            let _ = db.load_font_source(cosmic_text::fontdb::Source::Binary(Arc::new(bytes)));
        }
        db.set_sans_serif_family("Geist");
        db.set_monospace_family("Geist Mono");
        db.set_serif_family("Inter");

        let query = |family| {
            db.query(&Query {
                families: std::slice::from_ref(&family),
                weight: Weight::NORMAL,
                stretch: Stretch::Normal,
                style: Style::Normal,
            })
        };
        let geist = query(Family::Name("Geist")).expect("Geist face");
        let sans = query(Family::SansSerif).expect("sans-serif maps to Geist");
        let mono = query(Family::Name("Geist Mono")).expect("Geist Mono face");
        let monospace = query(Family::Monospace).expect("monospace maps to Geist Mono");
        let serif = query(Family::Serif).expect("serif maps to Inter");
        assert_eq!(geist, sans, "Family::SansSerif must map to Geist");
        assert_eq!(mono, monospace, "Family::Monospace must map to Geist Mono");
        assert_eq!(
            db.face(geist)
                .expect("Geist face exists")
                .families
                .iter()
                .filter(|(name, _)| name == "Geist")
                .count(),
            1
        );
        assert!(
            db.face(mono)
                .expect("Geist Mono face exists")
                .families
                .iter()
                .any(|(name, _)| name == "Geist Mono")
        );
        assert!(
            db.face(serif)
                .expect("Inter face exists")
                .families
                .iter()
                .any(|(name, _)| name == "Inter")
        );

        let mut font_system =
            cosmic_text::FontSystem::new_with_locale_and_db(String::from("en-US"), db);
        // Basic shaping has no fallback: every glyph must come from the requested face.
        for (family, expected_id) in [
            (Family::Name("Geist"), geist),
            (Family::Name("Geist Mono"), mono),
            (Family::SansSerif, sans),
            (Family::Monospace, monospace),
        ] {
            let mut buffer =
                cosmic_text::Buffer::new(&mut font_system, cosmic_text::Metrics::new(16.0, 20.0));
            buffer.set_size(&mut font_system, Some(400.0), Some(100.0));
            buffer.set_text(
                &mut font_system,
                "Привет, ёж",
                &cosmic_text::Attrs::new().family(family),
                cosmic_text::Shaping::Basic,
                None,
            );
            let glyphs: Vec<(u16, cosmic_text::fontdb::ID)> = buffer
                .layout_runs()
                .flat_map(|run| {
                    run.glyphs
                        .iter()
                        .map(|glyph| (glyph.glyph_id, glyph.font_id))
                })
                .collect();
            assert!(!glyphs.is_empty(), "{family:?} produced no glyphs");
            assert!(
                glyphs.iter().all(|&(glyph_id, _)| glyph_id != 0),
                "basic Cyrillic must have real glyphs for {family:?}"
            );
            assert!(
                glyphs.iter().all(|&(_, font_id)| font_id == expected_id),
                "{family:?} must not silently use a fallback font"
            );
        }
    }

    #[test]
    fn system_font_loader_spawns_once_and_signals_only_after_completion() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
        let runs = Arc::new(AtomicUsize::new(0));
        let runs_in_scan = Arc::clone(&runs);
        let loader = Arc::new(SystemFontLoader::with_scan_and_loaded(
            move || {
                runs_in_scan.fetch_add(1, Ordering::AcqRel);
                let _ = started_tx.send(());
                if let Ok(receiver) = release_rx.lock() {
                    let _ = receiver.recv_timeout(Duration::from_secs(2));
                }
            },
            || false,
        ));

        loader.start();
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("controlled scan starts");
        assert!(!loader.take_done(), "completion must wait for publication");
        loader.start();
        assert!(
            started_rx.recv_timeout(Duration::from_millis(40)).is_err(),
            "repeated start must not spawn a second worker"
        );
        release_tx.send(()).expect("release controlled scan");
        let deadline = crate::test_support::deadline(Duration::from_secs(2));
        loop {
            if loader.take_done() {
                break;
            }
            assert!(!deadline.expired(), "controlled scan did not complete");
            crate::test_support::pause(Duration::from_millis(1));
        }
        assert_eq!(runs.load(Ordering::Acquire), 1);
    }

    #[test]
    fn system_font_loader_signals_immediately_when_fonts_already_loaded() {
        let runs = Arc::new(AtomicUsize::new(0));
        let runs_in_scan = Arc::clone(&runs);
        let loader = Arc::new(SystemFontLoader::with_scan_and_loaded(
            move || {
                runs_in_scan.fetch_add(1, Ordering::AcqRel);
            },
            || true,
        ));

        loader.start();
        assert!(
            loader.take_done(),
            "completed fonts must signal done immediately"
        );
        assert!(!loader.take_done());
        loader.start();
        assert_eq!(runs.load(Ordering::Acquire), 0);
    }
}
