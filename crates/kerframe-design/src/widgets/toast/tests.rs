use super::*;
use iced::Color;
use std::sync::OnceLock;

fn test_redraw_instant() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

#[test]
fn countdown_excludes_hover_and_persistent_has_no_deadline() {
    let now = test_redraw_instant();
    let at = |n| now + Duration::from_secs(n);
    let mut timer = ToastLifetime::timed(now, Duration::from_secs(5));
    timer.hover(true, at(2));
    assert_eq!(timer.progress(at(30)), Some(0.6));
    timer.hover(false, at(30));
    assert_eq!(timer.progress(at(32)), Some(0.2));
    assert_eq!(timer.progress(at(33)), Some(0.));
    assert_eq!(ToastLifetime::Persistent.progress(at(300)), None);
}

#[test]
fn ring_requests_frames_only_while_running_and_expires_once() {
    use iced::widget::shader::Program;
    let start = test_redraw_instant();
    let mut ring = ring::Ring {
        id: 7,
        lifetime: ToastLifetime::timed(start, Duration::from_secs(5)),
        color: Color::default(),
        track: Color::default(),
        on_dismiss: 7u64,
    };
    let mut sent = ring::RingState::default();
    let frame = |ring: &ring::Ring<u64>, sent: &mut ring::RingState, seconds| {
        ring.update(
            sent,
            &iced::Event::Window(iced::window::Event::RedrawRequested(
                start + Duration::from_secs(seconds),
            )),
            iced::Rectangle::default(),
            iced::mouse::Cursor::Unavailable,
        )
        .map(iced::widget::Action::into_inner)
    };
    assert!(matches!(
        frame(&ring, &mut sent, 1),
        Some((None, iced::window::RedrawRequest::At(at), _)) if at==start+Duration::from_secs(1)+ring::RING_FRAME_STEP
    ));
    let deadline = start + Duration::from_secs(5);
    let at = deadline - Duration::from_millis(6);
    let last = ring
        .update(
            &mut sent,
            &iced::Event::Window(iced::window::Event::RedrawRequested(at)),
            iced::Rectangle::default(),
            iced::mouse::Cursor::Unavailable,
        )
        .map(iced::widget::Action::into_inner);
    assert!(matches!(last,Some((None,iced::window::RedrawRequest::At(t),_)) if t==deadline));
    ring.lifetime.hover(true, start + Duration::from_secs(2));
    assert!(frame(&ring, &mut sent, 10).is_none());
    ring.lifetime.hover(false, start + Duration::from_secs(11));
    assert!(matches!(frame(&ring, &mut sent, 14), Some((Some(7), _, _))));
    assert!(frame(&ring, &mut sent, 15).is_none());
}

#[test]
fn toast_shader_validates_without_device() -> Result<(), Box<dyn std::error::Error>> {
    use wgpu::naga::{
        front::wgsl,
        valid::{Capabilities, ValidationFlags, Validator},
    };
    let module = wgsl::parse_str(ring::TOAST_RING_WGSL)?;
    Validator::new(ValidationFlags::all(), Capabilities::empty()).validate(&module)?;
    Ok(())
}
