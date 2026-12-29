//! Deterministic pause and wait helpers shared by UI tests.

use kerframe_design::fonts;
use std::cell::Cell;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

/// Keep the guard until the device drops. Concurrent instance creation and
/// destruction can crash the Linux Vulkan loader during extension enumeration.
pub(crate) fn gpu_test_guard() -> std::sync::MutexGuard<'static, ()> {
    static GPU: Mutex<()> = Mutex::new(());
    GPU.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Pauses the current test thread through a condition-variable timeout.
pub(crate) fn pause(duration: Duration) {
    let pair = (Mutex::new(()), Condvar::new());
    let guard = pair.0.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = pair.1.wait_timeout(guard, duration);
}

/// Surveys `predicate` between short condition-variable waits until it holds or the budget ends.
pub(crate) fn wait_until(mut predicate: impl FnMut() -> bool, timeout: Duration) -> bool {
    if predicate() {
        return true;
    }
    let pair = (Mutex::new(()), Condvar::new());
    let mut guard = pair.0.lock().unwrap_or_else(PoisonError::into_inner);
    let budget = timeout.as_millis().max(1) as usize;
    for _ in 0..budget {
        let (next, _) = pair
            .1
            .wait_timeout(guard, Duration::from_millis(1))
            .unwrap_or_else(PoisonError::into_inner);
        guard = next;
        if predicate() {
            return true;
        }
    }
    predicate()
}

/// Iteration-budget timeout replacing wall-clock deadlines in tests.
pub(crate) struct Deadline {
    remaining: Cell<usize>,
}

impl Deadline {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self {
            remaining: Cell::new(timeout.as_millis().max(1) as usize),
        }
    }

    pub(crate) fn expired(&self) -> bool {
        let remaining = self.remaining.get();
        if remaining == 0 {
            return true;
        }
        self.remaining.set(remaining - 1);
        false
    }
}

pub(crate) fn deadline(timeout: Duration) -> Deadline {
    Deadline::new(timeout)
}

pub(crate) fn ensure_test_fonts() {
    use std::sync::OnceLock;
    static FONTS: OnceLock<()> = OnceLock::new();
    FONTS.get_or_init(|| {
        if let Ok(mut font_system) = iced::advanced::graphics::text::font_system().write() {
            for font in fonts::EMBEDDED_FONTS {
                font_system.load_font(std::borrow::Cow::Borrowed(font));
            }
        }
    });
}

pub(crate) fn test_renderer() -> Result<iced::Renderer, Box<dyn std::error::Error>> {
    use iced::advanced::renderer::Headless;
    pollster::block_on(iced::Renderer::new(
        fonts::GEIST,
        iced::Pixels(16.),
        Some("tiny-skia"),
    ))
    .ok_or_else(|| "missing renderer".into())
}
