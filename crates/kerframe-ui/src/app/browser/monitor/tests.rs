//! Tests for the parent module.

use super::*;
use kerframe_core::{Asset, CanvasSettings};

fn preview_key(path: &str, time: TimeUs, fast: bool) -> cards::PreviewKey {
    cards::PreviewKey {
        path: PathBuf::from(path),
        source: 1,
        time,
        fast,
        max_width: cards::PREVIEW_FAST_MAX_WIDTH,
        max_height: cards::PREVIEW_FAST_MAX_HEIGHT,
    }
}

#[test]
fn moving_inside_scrubber_preserves_open_preview() {
    let now = Instant::now();
    let first = ScrubHover::moved(None, 1, Point::ORIGIN, 0, now);
    assert_eq!(first.prefetch_due, now + HOVER_PREFETCH_DELAY);
    let later = now + HOVER_OPEN_DELAY + Duration::from_millis(5);
    let moved = ScrubHover::moved(Some(first), 1, Point::new(30.0, 4.0), 500_000, later);
    assert!(moved.visible(1, later));
    assert!(moved.decode_due > later);
    assert!(!moved.visible(2, later));
    assert_eq!(moved.time, 500_000);
}

#[test]
fn scrub_pacer_throttles_fast_requests_and_debounces_exact_frame() {
    let start = Instant::now();
    let mut pacer = ScrubPacer::default();
    let exact = preview_key("clip.mp4", 400_000, false);
    let fast = preview_key("clip.mp4", 400_000, true);
    let decode_due = start + HOVER_DEBOUNCE;

    assert!(matches!(
        pacer.step(exact.clone(), fast.clone(), false, false, false, start),
        Pace::Send(key, true) if key == fast
    ));
    assert!(matches!(
        pacer.step(
            exact.clone(),
            fast.clone(),
            false,
            false,
            false,
            start + Duration::from_millis(10)
        ),
        Pace::Pending
    ));
    pacer.mark_done();
    assert!(matches!(
        pacer.step(
            exact.clone(),
            fast.clone(),
            false,
            false,
            false,
            start + Duration::from_millis(12)
        ),
        Pace::Wait(_)
    ));
    assert!(matches!(
        pacer.step(exact.clone(), fast, true, false, false, decode_due),
        Pace::Send(key, false) if key == exact
    ));
}

#[test]
fn scrub_pacer_keeps_fast_in_flight_on_moves_but_cancels_exact() {
    let start = Instant::now();
    let mut pacer = ScrubPacer::default();
    let exact_one = preview_key("clip.mp4", 400_000, false);
    let fast_one = preview_key("clip.mp4", 400_000, true);
    assert!(matches!(
        pacer.step(
            exact_one,
            fast_one.clone(),
            false,
            false,
            false,
            start
        ),
        Pace::Send(key, true) if key == fast_one
    ));

    let moved = start + Duration::from_millis(5);
    let exact_two = preview_key("clip.mp4", 900_000, false);
    let fast_two = preview_key("clip.mp4", 900_000, true);
    assert!(
        !pacer.should_cancel(&exact_two, &fast_two, false, moved),
        "fast decode for the same file must finish instead of being canceled"
    );
    assert_eq!(pacer.in_flight_key(), Some(&fast_one));
    assert!(matches!(
        pacer.step(
            exact_two.clone(),
            fast_two.clone(),
            false,
            false,
            false,
            moved
        ),
        Pace::Pending
    ));
    pacer.mark_done();
    assert!(matches!(
        pacer.step(
            exact_two.clone(),
            fast_two.clone(),
            false,
            false,
            false,
            moved + Duration::from_millis(1)
        ),
        Pace::Wait(_)
    ));
    let after_throttle = start + FAST_THROTTLE + Duration::from_millis(1);
    assert!(matches!(
        pacer.step(
            exact_two.clone(),
            fast_two.clone(),
            false,
            false,
            false,
            after_throttle
        ),
        Pace::Send(key, true) if key == fast_two
    ));
    assert!(
        pacer.should_cancel(&exact_two, &fast_two, true, after_throttle),
        "settling cancels the in-flight fast decode"
    );
    assert!(pacer.in_flight_is_empty());
    assert!(matches!(
        pacer.step(
            exact_two.clone(),
            fast_two.clone(),
            true,
            false,
            true,
            after_throttle
        ),
        Pace::Send(key, false) if key == exact_two
    ));

    let moved_again = after_throttle + Duration::from_millis(5);
    let exact_three = preview_key("clip.mp4", 1_200_000, false);
    let fast_three = preview_key("clip.mp4", 1_200_000, true);
    assert!(
        pacer.should_cancel(&exact_three, &fast_three, false, moved_again),
        "resuming movement cancels the in-flight exact decode"
    );
    assert!(pacer.in_flight_is_empty());

    let other_exact = preview_key("other.mp4", 1_200_000, false);
    let other_fast = preview_key("other.mp4", 1_200_000, true);
    pacer.next_fast = None;
    let _ = pacer.step(
        exact_three.clone(),
        fast_three.clone(),
        false,
        false,
        false,
        moved_again,
    );
    assert!(
        pacer.should_cancel(&other_exact, &other_fast, false, moved_again),
        "changing files cancels an in-flight fast decode immediately"
    );
}

#[test]
fn source_change_clears_preview_state() {
    let now = Instant::now();
    let mut state = ScrubState {
        source: 7,
        displayed_picture: Some((
            cards::CardSource::File(PathBuf::from("clip.mp4")),
            cards::test_picture(),
        )),
        hover: Some(ScrubHover::moved(None, 7, Point::ORIGIN, 0, now)),
        ..Default::default()
    };
    state.pacer.next_fast = Some(now);
    assert!(!state.sync_source(7));
    assert!(state.sync_source(8));
    assert!(state.displayed_picture.is_none());
    assert!(state.hover.is_none());
    assert!(state.pacer.next_fast.is_none());
}

#[test]
fn unimported_sources_with_same_asset_id_use_distinct_preview_keys()
-> Result<(), Box<dyn std::error::Error>> {
    let metadata = kerframe_core::AssetMetadata {
        duration_us: 2_000_000,
        width: 640,
        height: 360,
        ..Default::default()
    };
    let first = Source::new(
        Asset::new(
            "browser".into(),
            AssetKind::Video,
            "first.mp4",
            "/tmp/first.mp4",
            metadata.clone(),
        ),
        CanvasSettings::default(),
    )?;
    let second = Source::new(
        Asset::new(
            "browser".into(),
            AssetKind::Video,
            "second.mp4",
            "/tmp/second.mp4",
            metadata,
        ),
        CanvasSettings::default(),
    )?;
    let (exact_a, fast_a) = source_preview_keys(&first, None, 1_250_000);
    let (exact_b, fast_b) = source_preview_keys(&second, None, 1_250_000);
    assert_ne!(exact_a.source, exact_b.source);
    assert_ne!(exact_a.path, exact_b.path);
    assert_ne!(fast_a, fast_b);
    assert_ne!(exact_a, exact_b);
    assert_eq!(fast_a.time, 1_200_000);
    Ok(())
}
