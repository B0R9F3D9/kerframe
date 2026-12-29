use crate::panes::browser::BrowserCardsService;
use crate::panes::browser::cards::BrowserCardsInner;
use crate::panes::browser::cards::CardSource;
use crate::panes::browser::cards::Job;
use crate::panes::browser::cards::WorkerPool;
use iced::advanced::image::{Handle, Image, Renderer};
use kerframe_core::TimeUs;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::PoisonError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

const FAST_CACHE_ENTRIES: usize = 64;
const EXACT_CACHE_ENTRIES: usize = 10;
const PREVIEW_CACHE_BUDGET_BYTES: u64 = 48 * 1024 * 1024;

pub(crate) const PREVIEW_FAST_MAX_WIDTH: u32 = 384;
pub(crate) const PREVIEW_FAST_MAX_HEIGHT: u32 = 216;
pub(crate) const TOOLTIP_PREVIEW_MAX_WIDTH: u32 = 768;
pub(crate) const TOOLTIP_PREVIEW_MAX_HEIGHT: u32 = 432;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewKey {
    pub path: PathBuf,
    pub source: u64,
    pub time: TimeUs,
    pub fast: bool,
    pub max_width: u32,
    pub max_height: u32,
}

#[derive(Clone)]
pub(crate) struct Picture {
    handle: Handle,
    width: u32,
    height: u32,
}

impl Picture {
    pub(crate) fn draw(
        &self,
        renderer: &mut iced::Renderer,
        bounds: iced::Rectangle,
        opacity: f32,
    ) {
        if bounds.width <= 0.0 || bounds.height <= 0.0 || self.width == 0 || self.height == 0 {
            return;
        }
        let scale = (bounds.width / self.width as f32).min(bounds.height / self.height as f32);
        let (width, height) = (self.width as f32 * scale, self.height as f32 * scale);
        renderer.draw_image(
            Image::new(self.handle.clone()).opacity(opacity.clamp(0.0, 1.0)),
            iced::Rectangle {
                x: bounds.center_x() - width / 2.0,
                y: bounds.center_y() - height / 2.0,
                width,
                height,
            },
            bounds,
        );
    }
}

#[derive(Default)]
pub(crate) struct Pictures(VecDeque<(PreviewKey, Picture)>);

impl Pictures {
    fn insert(&mut self, key: PreviewKey, picture: Picture) {
        self.0.retain(|(existing, _)| existing != &key);
        self.0.push_front((key, picture));
        let mut counts = [0usize; 2];
        let mut bytes = 0u64;
        self.0.retain(|(entry_key, entry_picture)| {
            let tier = usize::from(!entry_key.fast);
            counts[tier] = counts[tier].saturating_add(1);
            let limit = if entry_key.fast {
                FAST_CACHE_ENTRIES
            } else {
                EXACT_CACHE_ENTRIES
            };
            let size = 4 * u64::from(entry_picture.width) * u64::from(entry_picture.height);
            let keep = counts[tier] <= limit
                && (bytes.saturating_add(size) <= PREVIEW_CACHE_BUDGET_BYTES || bytes == 0);
            if keep {
                bytes = bytes.saturating_add(size);
            }
            keep
        });
    }

    pub(crate) fn invalidate(&mut self, paths: &[PathBuf]) {
        self.0.retain(|(key, _)| !paths.contains(&key.path));
    }

    #[cfg(test)]
    pub(crate) fn keys(&self) -> Vec<PreviewKey> {
        self.0.iter().map(|(key, _)| key.clone()).collect()
    }
}

pub(crate) struct PreviewRequest {
    cancel: Arc<AtomicBool>,
}

impl Drop for PreviewRequest {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[cfg(test)]
impl BrowserCardsService {
    pub(crate) fn seed_full_preview(&self, key: PreviewKey, picture: Picture) {
        self.inner
            .pictures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, picture);
    }
}

#[cfg(test)]
pub(crate) fn test_picture() -> Picture {
    Picture {
        handle: Handle::from_rgba(2, 2, vec![0; 16]),
        width: 2,
        height: 2,
    }
}

impl BrowserCardsService {
    pub(crate) fn full_preview_for(&self, key: &PreviewKey) -> Option<Picture> {
        let mut cache = self
            .inner
            .pictures
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let index = cache.0.iter().position(|(entry, _)| entry == key)?;
        let entry = cache.0.remove(index)?;
        let picture = entry.1.clone();
        cache.0.push_front(entry);
        Some(picture)
    }

    pub(crate) fn request_full_preview(&self, key: PreviewKey) -> PreviewRequest {
        let cancel = Arc::new(AtomicBool::new(false));
        let ticket = PreviewRequest {
            cancel: Arc::clone(&cancel),
        };
        if self.full_preview_for(&key).is_some() {
            return ticket;
        }
        let inner = Arc::clone(&self.inner);
        let job_cancel = Arc::clone(&cancel);
        let job = Job {
            cancel: Arc::clone(&cancel),
            source: CardSource::File(key.path.clone()),
            token: 0,
            owner: std::sync::Weak::new(),
            run: Box::new(move || run_full_preview(&inner, key, &job_cancel)),
        };
        WorkerPool::get().replace_preview(job);
        ticket
    }
}

fn run_full_preview(inner: &BrowserCardsInner, key: PreviewKey, cancel: &AtomicBool) {
    if cancel.load(Ordering::Acquire) {
        return;
    }
    let Some(metadata) = probe_preview_metadata(inner, &key, cancel) else {
        return;
    };
    let Some(frame) = decode_full_preview(&key, &metadata, cancel) else {
        return;
    };
    store_full_preview(inner, key, frame, cancel);
}

fn probe_preview_metadata(
    inner: &BrowserCardsInner,
    key: &PreviewKey,
    cancel: &AtomicBool,
) -> Option<Arc<kerframe_core::AssetMetadata>> {
    match inner.summary(&key.path, cancel) {
        Ok((_, metadata)) => Some(metadata),
        Err(error) => {
            if !cancel.load(Ordering::Acquire) {
                tracing::debug!(
                    path = %key.path.display(),
                    %error,
                    "browser preview metadata probe failed; keeping placeholder"
                );
            }
            None
        }
    }
}

fn decode_full_preview(
    key: &PreviewKey,
    metadata: &kerframe_core::AssetMetadata,
    cancel: &AtomicBool,
) -> Option<(u32, u32, Vec<u8>)> {
    let frame = match kerframe_media::thumbnails::preview_rgba(
        &key.path,
        metadata,
        key.time,
        key.fast,
        key.max_width,
        key.max_height,
        cancel,
    ) {
        Ok(frame) => frame,
        Err(error) => {
            if !cancel.load(Ordering::Acquire) {
                tracing::warn!(
                    path = %key.path.display(),
                    time = key.time,
                    %error,
                    "browser preview decode failed; keeping placeholder"
                );
            }
            return None;
        }
    };
    let (width, height, bytes) = frame;
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if width == 0 || height == 0 || expected != Some(bytes.len()) {
        tracing::warn!(
            path = %key.path.display(),
            width,
            height,
            bytes = bytes.len(),
            "browser preview returned invalid RGBA dimensions; keeping placeholder"
        );
        return None;
    }
    Some((width, height, bytes))
}

fn store_full_preview(
    inner: &BrowserCardsInner,
    key: PreviewKey,
    frame: (u32, u32, Vec<u8>),
    cancel: &AtomicBool,
) {
    let (width, height, bytes) = frame;
    let picture = Picture {
        handle: Handle::from_rgba(width, height, bytes),
        width,
        height,
    };
    let mut cache = inner
        .pictures
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if cancel.load(Ordering::Acquire) {
        return;
    }
    cache.insert(key, picture);
    drop(cache);
    inner.cards_version.fetch_add(1, Ordering::AcqRel);
    inner.wake();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn key(path: &str, time: TimeUs, fast: bool) -> PreviewKey {
        PreviewKey {
            path: PathBuf::from(path),
            source: 1,
            time,
            fast,
            max_width: 768,
            max_height: 432,
        }
    }

    fn picture() -> Picture {
        Picture {
            handle: Handle::from_rgba(2, 2, vec![0; 16]),
            width: 2,
            height: 2,
        }
    }

    #[test]
    fn preview_cache_is_lru_bounded_and_invalidates_paths() {
        let mut cache = Pictures::default();
        cache.insert(key("a.mp4", 0, false), picture());
        cache.insert(key("b.mp4", 0, false), picture());
        assert!(cache.keys().iter().any(|k| k.path == Path::new("a.mp4")));
        cache.insert(key("a.mp4", 0, false), picture());
        assert_eq!(cache.keys()[0].path, Path::new("a.mp4"));
        for i in 0..20 {
            cache.insert(key(&format!("v{i}.mp4"), 0, false), picture());
        }
        assert_eq!(
            cache.keys().iter().filter(|k| !k.fast).count(),
            EXACT_CACHE_ENTRIES
        );
        cache.invalidate(&[PathBuf::from("v19.mp4")]);
        assert!(cache.keys().iter().all(|k| k.path != Path::new("v19.mp4")));
    }
}
