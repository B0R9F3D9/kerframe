//! Regression test for single-pass MP4 moov reservation and FFmpeg option handling.

#![expect(
    unsafe_code,
    reason = "integration test intercepts the process-global FFmpeg av_log callback"
)]

use std::collections::BTreeMap;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::Mutex;

use kerframe_core::{ExportPixelFormat, Rational};
use kerframe_media::{EncodeInputFrame, MediaEncoder, VideoEncodeSpec};
use rsmpeg::avcodec::AVCodec;
use rsmpeg::ffi;

static LOGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

unsafe extern "C" fn capture_ffmpeg_log(
    avcl: *mut c_void,
    level: c_int,
    fmt: *const c_char,
    vl: ffi::va_list,
) {
    let mut line = [c_char::default(); 2048];
    let mut print_prefix: c_int = 1;
    // SAFETY: FFmpeg owns the va_list and format string for the callback duration;
    // `line` is a writable buffer of the declared length.
    let written = unsafe {
        ffi::av_log_format_line2(
            avcl,
            level,
            fmt,
            vl,
            line.as_mut_ptr(),
            c_int::try_from(line.len()).unwrap_or(c_int::MAX),
            &mut print_prefix,
        )
    };
    if written <= 0 {
        return;
    }
    let len = usize::try_from(written)
        .unwrap_or(0)
        .min(line.len().saturating_sub(1));
    // SAFETY: `av_log_format_line2` wrote `len` bytes into `line`.
    let bytes = unsafe { std::slice::from_raw_parts(line.as_ptr().cast::<u8>(), len) };
    if let Ok(mut logs) = LOGS.lock() {
        logs.push(String::from_utf8_lossy(bytes).into_owned());
    }
}

struct LogCapture {
    previous_level: c_int,
}

impl LogCapture {
    fn start() -> Self {
        // SAFETY: reads FFmpeg's process-global log level without dereferencing pointers.
        let previous_level = unsafe { ffi::av_log_get_level() };
        if let Ok(mut logs) = LOGS.lock() {
            logs.clear();
        }
        // SAFETY: this integration test binary contains only one test; the callback is
        // thread-safe through the global mutex and restores FFmpeg's logger on drop.
        unsafe {
            ffi::av_log_set_level(
                c_int::try_from(ffi::AV_LOG_VERBOSE).unwrap_or(ffi::AV_LOG_INFO as c_int),
            );
            ffi::av_log_set_callback(Some(capture_ffmpeg_log));
        }
        Self { previous_level }
    }

    fn logs() -> Vec<String> {
        LOGS.lock().map(|logs| logs.clone()).unwrap_or_default()
    }
}

impl Drop for LogCapture {
    fn drop(&mut self) {
        // SAFETY: restores FFmpeg's default process-global logger and the previous level.
        unsafe {
            ffi::av_log_set_callback(Some(ffi::av_log_default_callback));
            ffi::av_log_set_level(self.previous_level);
        }
    }
}

fn available_encoder() -> Option<&'static str> {
    ["libopenh264", "libx264", "mpeg4"]
        .into_iter()
        .find(|name| {
            std::ffi::CString::new(*name)
                .is_ok_and(|codec_name| AVCodec::find_encoder_by_name(&codec_name).is_some())
        })
}

fn top_level_boxes(bytes: &[u8]) -> Result<Vec<(&[u8], usize, usize)>, Box<dyn std::error::Error>> {
    let mut boxes = Vec::new();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let Some(header) = bytes.get(offset..offset + 8) else {
            return Err(format!("truncated box header at offset {offset}").into());
        };
        let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = &bytes[offset + 4..offset + 8];
        let (header_len, size) = match size32 {
            0 => (8_usize, bytes.len() - offset),
            1 => {
                let Some(extended) = bytes.get(offset + 8..offset + 16) else {
                    return Err(format!("truncated 64-bit box header at offset {offset}").into());
                };
                let mut raw = [0_u8; 8];
                raw.copy_from_slice(extended);
                let size = usize::try_from(u64::from_be_bytes(raw))
                    .map_err(|_| format!("box too large at offset {offset}"))?;
                (16_usize, size)
            }
            value => (
                8_usize,
                usize::try_from(value)
                    .map_err(|_| format!("invalid box size at offset {offset}"))?,
            ),
        };
        if size < header_len {
            return Err(format!("invalid box size {size} at offset {offset}").into());
        }
        let Some(end) = offset.checked_add(size) else {
            return Err(format!("box end overflows at offset {offset}").into());
        };
        if end > bytes.len() {
            return Err(format!("box at offset {offset} extends past EOF").into());
        }
        boxes.push((kind, offset, size));
        offset = end;
    }
    Ok(boxes)
}

#[test]
fn mp4_encoder_writes_front_moov_without_faststart_second_pass()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(encoder) = available_encoder() else {
        return Err("no MP4 video encoder is linked".into());
    };
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("front-moov.mp4");
    let mut options = BTreeMap::new();
    match encoder {
        "libopenh264" => {
            options.insert("b".to_owned(), "2M".to_owned());
        }
        "libx264" => {
            options.insert("preset".to_owned(), "ultrafast".to_owned());
        }
        _ => {}
    }
    let spec = VideoEncodeSpec {
        encoder: encoder.to_owned(),
        width: 64,
        height: 64,
        fps: Rational::new(30, 1),
        pixel_format: ExportPixelFormat::Yuv420p,
        expected_frames: 4,
        user_options: BTreeMap::new(),
        internal_options: options,
    };
    let capture = LogCapture::start();
    // SAFETY: emits a fixed informational line to the callback installed for this test.
    unsafe {
        ffi::av_log(
            std::ptr::null_mut(),
            c_int::try_from(ffi::AV_LOG_INFO).unwrap_or(0),
            c"kerframe log capture probe".as_ptr(),
        );
    }
    if !LogCapture::logs()
        .iter()
        .any(|line| line.contains("kerframe log capture probe"))
    {
        return Err("FFmpeg log capture callback is not active".into());
    }
    if let Ok(mut logs) = LOGS.lock() {
        logs.clear();
    }
    {
        let mut media = MediaEncoder::create(&path, &spec, None)?;
        let mut input = EncodeInputFrame::new(&spec)?;
        let zeros = vec![0_u8; 64 * 64 * 3 / 2];
        for _ in 0..4 {
            input.copy_from(&zeros)?;
            media.write_prepared_video(&mut input)?;
        }
        media.finish()?;
    }
    let logs = LogCapture::logs();
    drop(capture);

    let bytes = std::fs::read(&path)?;
    let boxes = top_level_boxes(&bytes)?;
    let moovs: Vec<_> = boxes
        .iter()
        .filter(|(kind, _, _)| *kind == b"moov")
        .collect();
    let mdats: Vec<_> = boxes
        .iter()
        .filter(|(kind, _, _)| *kind == b"mdat")
        .collect();
    assert_eq!(moovs.len(), 1, "expected one top-level moov atom");
    assert_eq!(mdats.len(), 1, "expected one top-level mdat atom");
    let (_, moov_offset, _) = moovs[0];
    let (_, mdat_offset, _) = mdats[0];
    assert!(
        moov_offset < mdat_offset,
        "moov must precede mdat (moov={moov_offset}, mdat={mdat_offset})"
    );
    assert!(
        bytes.len() >= 64 * 1024,
        "reserved front moov should allocate the 64 KiB floor, got {} bytes",
        bytes.len()
    );
    assert!(
        bytes.len() < 512 * 1024,
        "short clip must not be bloated by a 2 MiB reserve, got {} bytes",
        bytes.len()
    );
    for log in &logs {
        assert!(
            !log.contains("Starting second pass"),
            "unexpected FFmpeg faststart second pass: {log}"
        );
        assert!(
            !log.contains("reserved_moov_size is too small"),
            "MP4 moov reserve was too small: {log}"
        );
    }
    Ok(())
}
