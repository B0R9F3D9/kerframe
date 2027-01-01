//! Export configuration coverage: progressive moov, chapters, audio-only muxing and
//! native option precedence (`MEDIA_AND_RENDER.md` 2.1).

#![expect(
    unsafe_code,
    reason = "integration test inspects FFmpeg muxed streams/chapters via rsmpeg FFI"
)]

#[path = "../../../../tests/support/mp4.rs"]
mod mp4;

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::ptr;

use kerframe_core::Rational;
use kerframe_core::export::{AudioCodec, ExportPixelFormat};
use kerframe_media::{
    AudioEncodeSpec, ChapterSpec, EncodeInputFrame, MediaEncoder, MoovPlacement, VideoEncodeSpec,
};
use rsmpeg::avcodec::AVCodec;
use rsmpeg::avformat::AVFormatContextInput;
use rsmpeg::ffi;

static VULKAN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn available_encoder() -> Option<&'static str> {
    ["libx264", "libopenh264", "mpeg4"]
        .into_iter()
        .find(|name| {
            CString::new(*name)
                .is_ok_and(|codec_name| AVCodec::find_encoder_by_name(&codec_name).is_some())
        })
}

fn video_spec(encoder: &str, frames: u64) -> VideoEncodeSpec {
    let mut internal_options = BTreeMap::new();
    match encoder {
        "libopenh264" => {
            internal_options.insert("b".to_owned(), "800k".to_owned());
        }
        "libx264" => {
            internal_options.insert("preset".to_owned(), "ultrafast".to_owned());
        }
        _ => {}
    }
    VideoEncodeSpec {
        encoder: encoder.to_owned(),
        width: 64,
        height: 64,
        fps: Rational::new(30, 1),
        pixel_format: ExportPixelFormat::Yuv420p,
        export_alpha: false,
        expected_frames: frames,
        user_options: BTreeMap::new(),
        internal_options,
    }
}

fn encode_video(
    path: &std::path::Path,
    spec: &VideoEncodeSpec,
    moov: MoovPlacement,
    chapters: &[ChapterSpec],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut encoder =
        MediaEncoder::create_with_streams_and_chapters(path, Some(spec), None, moov, chapters)?;
    let mut input = EncodeInputFrame::new(spec)?;
    let pixels = spec.width as usize * spec.height as usize;
    let zeros = vec![
        0_u8;
        if spec.pixel_format == ExportPixelFormat::Yuv422p10le {
            pixels * 4
        } else if spec.pixel_format.is_10bit() {
            pixels * 3
        } else {
            pixels * 3 / 2
        }
    ];
    for _ in 0..spec.expected_frames {
        input.copy_from(&zeros)?;
        encoder.write_prepared_video(&mut input)?;
    }
    encoder.finish()?;
    Ok(())
}

fn open_input(path: &std::path::Path) -> Result<AVFormatContextInput, Box<dyn std::error::Error>> {
    let c_path = CString::new(path.to_string_lossy().as_bytes())?;
    Ok(AVFormatContextInput::open(&c_path)?)
}

fn stream_codec_types(ctx: &AVFormatContextInput) -> Vec<i32> {
    ctx.streams()
        .iter()
        .map(|stream| {
            // SAFETY: `stream` is owned by the live input context and `codecpar` is non-null.
            unsafe { (*stream.codecpar).codec_type }
        })
        .collect()
}

#[test]
fn progressive_download_toggle_controls_front_moov_reserve()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(encoder) = available_encoder() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let spec = video_spec(encoder, 4);
    let front = dir.path().join("front.mp4");
    encode_video(&front, &spec, MoovPlacement::Front, &[])?;
    let front_bytes = std::fs::read(&front)?;
    let boxes = mp4::top_level_boxes(&front_bytes)?;
    let offset = |kind: &[u8]| {
        boxes
            .iter()
            .find(|(name, _, _)| *name == kind)
            .map(|(_, offset, _)| *offset)
    };
    assert!(offset(b"moov").is_some_and(|m| m < offset(b"mdat").unwrap_or(0)));
    assert!(front_bytes.len() >= 64 * 1024);

    let end = dir.path().join("end.mp4");
    encode_video(&end, &spec, MoovPlacement::End, &[])?;
    let end_bytes = std::fs::read(&end)?;
    let boxes = mp4::top_level_boxes(&end_bytes)?;
    let offset = |kind: &[u8]| {
        boxes
            .iter()
            .find(|(name, _, _)| *name == kind)
            .map(|(_, offset, _)| *offset)
    };
    assert!(offset(b"mdat").is_some_and(|m| m < offset(b"moov").unwrap_or(0)));
    assert!(
        end_bytes.len() < 64 * 1024,
        "no moov reserve should be emitted"
    );
    Ok(())
}

#[test]
fn chapters_are_embedded_with_relative_timing() -> Result<(), Box<dyn std::error::Error>> {
    let Some(encoder) = available_encoder() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chapters.mp4");
    let spec = video_spec(encoder, 2);
    let chapters = [
        ChapterSpec {
            title: "Intro".to_owned(),
            start_us: 0,
            end_us: 500_000,
        },
        ChapterSpec {
            title: "Outro".to_owned(),
            start_us: 500_000,
            end_us: 1_000_000,
        },
    ];
    encode_video(&path, &spec, MoovPlacement::Front, &chapters)?;
    let ctx = open_input(&path)?;
    // SAFETY: context is live for the whole inspection and FFmpeg owns the chapters array.
    let raw = unsafe { &*ctx.as_ptr() };
    let count = raw.nb_chapters;
    let raw_chapters = raw.chapters;
    assert_eq!(count, 2, "expected two chapters");
    for (index, expected) in chapters.iter().enumerate() {
        // SAFETY: `index < nb_chapters` and `raw_chapters` has that many slots.
        let slot = unsafe { raw_chapters.add(index) };
        // SAFETY: entries in the chapters array are valid AVChapter pointers.
        let chapter_ptr = unsafe { *slot };
        assert!(!chapter_ptr.is_null());
        // SAFETY: `chapter_ptr` points to an initialized AVChapter owned by the input context.
        let chapter = unsafe { &*chapter_ptr };
        let (start, end, time_base, metadata) = (
            chapter.start,
            chapter.end,
            chapter.time_base,
            chapter.metadata,
        );
        assert!(time_base.num > 0 && time_base.den > 0);
        let start_us = start * 1_000_000 * i64::from(time_base.num) / i64::from(time_base.den);
        let end_us = end * 1_000_000 * i64::from(time_base.num) / i64::from(time_base.den);
        assert_eq!(start_us, expected.start_us);
        assert_eq!(end_us, expected.end_us);
        // SAFETY: metadata pointer comes from the chapter dictionary and the key is static.
        let entry = unsafe { ffi::av_dict_get(metadata, c"title".as_ptr(), ptr::null(), 0) };
        assert!(!entry.is_null());
        // SAFETY: `entry` is a valid dictionary entry returned above.
        let value_ptr = unsafe { (*entry).value };
        // SAFETY: av_dict_get returns a NUL-terminated value string valid with the context.
        let title = unsafe { CStr::from_ptr(value_ptr) }.to_str()?.to_owned();
        assert_eq!(title, expected.title);
    }
    Ok(())
}

#[test]
fn audio_only_streams_mux_without_video() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    for (codec, extension, encoder_name) in [
        (AudioCodec::Aac, "mp4", c"aac"),
        (AudioCodec::Aac, "mov", c"aac"),
        (AudioCodec::Opus, "mkv", c"libopus"),
        (AudioCodec::Opus, "webm", c"libopus"),
    ] {
        if AVCodec::find_encoder_by_name(encoder_name).is_none() {
            continue;
        }
        let path = dir.path().join(format!("audio-only.{extension}"));
        let audio = AudioEncodeSpec {
            codec,
            bitrate_kbps: 96,
            sample_rate: 48_000,
            channels: 2,
            expected_frames: 4_800,
        };
        let mut encoder = MediaEncoder::create_with_streams_and_chapters(
            &path,
            None,
            Some(audio),
            MoovPlacement::Front,
            &[],
        )?;
        let block = encoder.audio_block_frames().ok_or("audio block size")?;
        let mut written = 0u64;
        while written < 4_800 {
            let count = usize::try_from((4_800 - written).min(block as u64))?;
            encoder.write_audio(&vec![0.0; count * 2])?;
            written += count as u64;
        }
        encoder.finish()?;
        let ctx = open_input(&path)?;
        let types = stream_codec_types(&ctx);
        assert_eq!(types, vec![ffi::AVMEDIA_TYPE_AUDIO], "{extension}");
    }
    Ok(())
}

#[test]
fn native_encoder_accepts_generated_rate_control_and_user_override()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(encoder) = available_encoder() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let mut spec = video_spec(encoder, 4);
    // Generated defaults and a typed option are overridden by the user dictionary last.
    spec.internal_options
        .insert("g".to_owned(), "30".to_owned());
    spec.user_options.insert("g".to_owned(), "15".to_owned());
    if encoder == "libx264" {
        spec.user_options
            .insert("x264-params".to_owned(), "ref=1".to_owned());
    }
    let path = dir.path().join("override.mp4");
    encode_video(&path, &spec, MoovPlacement::Front, &[])?;
    assert!(std::fs::metadata(&path)?.len() > 0);

    if AVCodec::find_encoder_by_name(c"libsvtav1").is_some() {
        for (label, rate_options) in [
            ("crf", vec![("crf", "35"), ("preset", "8")]),
            (
                "cbr",
                vec![("b", "1000k"), ("svtav1-params", "rc=2:pred-struct=1")],
            ),
            ("vbr", vec![("b", "1000k")]),
            ("cqp", vec![("qp", "28")]),
        ] {
            let mut spec = VideoEncodeSpec {
                encoder: "libsvtav1".to_owned(),
                width: 64,
                height: 64,
                fps: Rational::new(30, 1),
                pixel_format: ExportPixelFormat::Yuv420p10le,
                export_alpha: false,
                expected_frames: 2,
                user_options: BTreeMap::new(),
                internal_options: BTreeMap::new(),
            };
            for (key, value) in rate_options {
                spec.internal_options
                    .insert(key.to_owned(), value.to_owned());
            }
            let path = dir.path().join(format!("svt-{label}.mp4"));
            encode_video(&path, &spec, MoovPlacement::Front, &[])?;
            assert!(std::fs::metadata(&path)?.len() > 0, "{label}");
        }
    }
    Ok(())
}

#[test]
fn invalid_second_chapter_title_aborts_before_publication() -> Result<(), Box<dyn std::error::Error>>
{
    let Some(encoder) = available_encoder() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("bad-chapter.mp4");
    let chapters = [
        ChapterSpec {
            title: "Intro".into(),
            start_us: 0,
            end_us: 30_000,
        },
        ChapterSpec {
            title: "Invalid\0title".into(),
            start_us: 30_000,
            end_us: 60_000,
        },
    ];

    let result = encode_video(
        &path,
        &video_spec(encoder, 2),
        MoovPlacement::Front,
        &chapters,
    );
    let error = result.expect_err("NUL in title must be rejected");
    assert!(error.to_string().contains("chapter title"), "{error}");
    assert!(!path.exists());
    Ok(())
}

#[test]
fn vulkan_drop_without_finish_releases_queued_packets_safely()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = VULKAN_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir()?;
    for (id, _codec) in [("hevc_vulkan", "hevc"), ("h264_vulkan", "h264")] {
        if !kerframe_media::detect_encoder_candidate(id).is_some_and(|info| info.available) {
            continue;
        }
        for mode in 0..3 {
            let mut spec = video_spec(id, 30);
            spec.width = 320;
            spec.height = 180;
            spec.pixel_format = ExportPixelFormat::Nv12;
            spec.internal_options.insert("b".into(), "2000k".into());
            let path = dir.path().join(format!("cancel-{id}-{mode}.mp4"));
            let mut encoder = MediaEncoder::create(&path, &spec, None)?;
            if mode >= 1 {
                encoder.defer_video_packets();
            }
            let mut input = EncodeInputFrame::new(&spec)?;
            let pixels = vec![0_u8; 320 * 180 * 3 / 2];
            for _ in 0..30 {
                input.copy_from(&pixels)?;
                encoder.write_prepared_video(&mut input)?;
            }
            if mode == 2 {
                encoder.begin_muxing_audio()?;
            }
            drop(encoder);
            assert!(
                !path.exists(),
                "{id} mode {mode} published a cancelled export"
            );
        }
    }
    Ok(())
}

#[test]
fn vulkan_packets_survive_delayed_audio_flush() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = VULKAN_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir()?;
    for (id, codec) in [("hevc_vulkan", "hevc"), ("h264_vulkan", "h264")] {
        if !kerframe_media::detect_encoder_candidate(id).is_some_and(|info| info.available) {
            continue;
        }

        let mut spec = video_spec(id, 60);
        spec.width = 320;
        spec.height = 180;
        spec.pixel_format = ExportPixelFormat::Nv12;
        spec.internal_options.insert("b".into(), "2000k".into());
        let audio = AudioEncodeSpec {
            codec: AudioCodec::Aac,
            bitrate_kbps: 128,
            sample_rate: 48_000,
            channels: 2,
            expected_frames: 94_592,
        };
        let path = dir.path().join(format!("{id}.mp4"));
        let mut encoder = MediaEncoder::create(&path, &spec, Some(audio))?;
        let mut input = EncodeInputFrame::new(&spec)?;
        let pixels = vec![128; 320 * 180 * 3 / 2];
        let silence = vec![0.; 2048];

        for _ in 0..60 {
            input.copy_from(&pixels)?;
            encoder.write_prepared_video(&mut input)?;
            encoder.write_audio(&silence)?;
        }
        for _ in 60..92 {
            encoder.write_audio(&silence)?;
        }
        encoder.write_audio(&silence[..768])?;
        encoder.finish()?;

        let metadata = kerframe_media::probe_file(&path)?.metadata;
        assert_eq!(metadata.video_codec.as_deref(), Some(codec));
        assert_eq!((metadata.width, metadata.height), (320, 180));
        assert!((metadata.duration_us - 2_000_000).abs() < 60_000);
    }
    Ok(())
}

#[test]
fn gpl_encoders_mux_reordered_crf_frames_at_requested_depth()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    for (id, format, expected) in [
        (
            "libx264",
            ExportPixelFormat::Yuv420p,
            ffi::AV_PIX_FMT_YUV420P,
        ),
        (
            "libx264",
            ExportPixelFormat::Yuv420p10le,
            ffi::AV_PIX_FMT_YUV420P10LE,
        ),
        (
            "libx265",
            ExportPixelFormat::Yuv420p10le,
            ffi::AV_PIX_FMT_YUV420P10LE,
        ),
        (
            "libx264",
            ExportPixelFormat::Yuv422p10le,
            ffi::AV_PIX_FMT_YUV422P10LE,
        ),
        (
            "libx265",
            ExportPixelFormat::Yuv422p10le,
            ffi::AV_PIX_FMT_YUV422P10LE,
        ),
    ] {
        let path = dir.path().join(format!("{id}-{format:?}.mp4"));
        let mut spec = video_spec(id, 12);
        spec.pixel_format = format;
        for (key, value) in [
            ("preset", "veryfast"),
            ("crf", "20"),
            ("bf", "2"),
            ("g", "30"),
        ] {
            spec.internal_options.insert(key.into(), value.into());
        }
        let (key, params) = if id == "libx264" {
            (
                "x264-params",
                "b-adapt=0:rc-lookahead=8:aq-mode=1:aq-strength=1",
            )
        } else {
            (
                "x265-params",
                "b-adapt=0:rc-lookahead=8:aq-mode=1:aq-strength=1:pools=none:frame-threads=1:log-level=error",
            )
        };
        spec.internal_options.insert(key.into(), params.into());

        encode_video(&path, &spec, MoovPlacement::Front, &[])?;
        let ctx = open_input(&path)?;

        let streams = ctx.streams();
        let stream = streams.first().ok_or("missing video stream")?;
        // SAFETY: the live format context owns the stream and its codec parameters.
        let params = unsafe { &*stream.codecpar };
        assert_eq!(params.format, expected, "{id} {format:?}");
        assert!(
            params.video_delay > 0,
            "{id} {format:?} had no reordered frames"
        );
        assert_eq!(stream.nb_frames, 12);
    }
    Ok(())
}

#[test]
fn short_hevc_clips_mux_without_reordering() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    for frames in [1, 2] {
        let path = dir.path().join(format!("short-{frames}.mp4"));
        let mut spec = video_spec("libx265", frames);
        spec.pixel_format = ExportPixelFormat::Yuv420p10le;
        spec.internal_options.insert("bf".into(), "3".into());
        spec.user_options.insert(
            "x265-params".into(),
            "log-level=error:bframes=3:pools=none".into(),
        );

        encode_video(&path, &spec, MoovPlacement::Front, &[])?;
        let ctx = open_input(&path)?;

        let streams = ctx.streams();
        let stream = streams.first().ok_or("missing video stream")?;
        assert_eq!(stream.nb_frames, i64::try_from(frames)?);
        // SAFETY: the live format context owns the stream and its codec parameters.
        assert_eq!(unsafe { (*stream.codecpar).video_delay }, 0);
    }
    Ok(())
}
